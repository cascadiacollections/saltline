#!/usr/bin/env python3
"""Build a signed iOS archive; optionally upload for TestFlight testing.

The release export's custom template is resolved first
(tools/godot_template.py prepare-ios --require). A missing or mismatched
pinned ios.zip fails the upload. The official Godot template is not a
fallback here. The iOS Rust library is built with debug info, then dsymutil
writes a dSYM and the shipped binary is stripped. The dSYM is copied into
the archive so uploadSymbols sends it to App Store Connect.

On a Mac signed into Xcode, leave ASC_API_KEY_PATH, ASC_API_KEY_ID, and
ASC_API_KEY_ISSUER_ID unset. The archive is signed as Apple Development
and -allowProvisioningUpdates uses that account. `just testflight --upload`
then sends the archive with xcodebuild destination=upload.

GitHub Actions sets all three (docs/testflight.md). Xcode 26 rejects
CODE_SIGN_STYLE=Automatic together with CODE_SIGN_IDENTITY=Apple
Distribution: automatic signing is development-only. A manually created
App Store profile is archived with CODE_SIGN_STYLE=Manual. An
Xcode-managed profile (IsXcodeManaged) cannot be used that way, so the
archive leaves the identity unset and uses automatic signing with
-allowProvisioningUpdates. The script downloads an App Store profile for
the bundle id that contains the Apple Distribution certificate already
in the keychain, creating one only when none is active. Creating that
profile needs an Admin team key.
An upload exports an IPA (destination=export) and sends it with xcrun
altool. destination=upload ignores -authenticationKeyPath on a CI runner
and asks for a signed-in Apple ID, which the runner does not have.
After a successful upload with the API key, the script waits for the
build in App Store Connect and sets TestFlight What to Test from
ios/WhatToTest.en-US.txt.
"""
import argparse
import base64
import binascii
import datetime
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

import godot_template

ROOT = Path(__file__).resolve().parent.parent
APP = "SaltLine"
CRATE = "salt-line-godot"
LIB = "libsalt_line_godot"
BUNDLE = "com.cascadiacollections.saltline"
# The iOS preset's application/min_ios_version (Justfile ios_min). The Rust
# binary is linked at this floor.
IOS_MIN = "16.0"
# TestFlight "What to Test" for locale en-US. Apple's limit is 4000 characters.
WHAT_TO_TEST = ROOT / "ios" / "WhatToTest.en-US.txt"
WHAT_TO_TEST_LOCALE = "en-US"
WHAT_TO_TEST_MAX = 4000
# Bounded wait for the uploaded build to appear in App Store Connect.
BUILD_POLL_TIMEOUT = 20 * 60
BUILD_POLL_INTERVAL = 20
# Refresh the 10-minute JWT before it expires while polling.
_ASC_TOKEN_REFRESH = 480

def run(*args, **kwargs):
    subprocess.run([str(arg) for arg in args], cwd=ROOT, check=True, **kwargs)

def default_build_number():
    now = datetime.datetime.now(datetime.timezone.utc)
    days = (now.date() - datetime.date(2020, 1, 1)).days
    return f"{days}.{now.hour}.{now.minute}"

def prepare_ios_args(dry_run):
    """Arguments for prepare-ios. --require refuses the official-template fallback."""
    args = ["python3", "tools/godot_template.py", "prepare-ios", "--require"]
    if dry_run:
        args.append("--dry-run")
    return args

def prepare_ios_template(dry_run):
    run(*prepare_ios_args(dry_run))

def ios_release_env(base):
    """Release build that still has debug info, so dsymutil can read it.

    The shipped framework binary is stripped afterwards. Cargo's default
    release profile has debug = "none", which would leave nothing to
    symbolicate.
    """
    env = dict(base)
    env["CARGO_PROFILE_RELEASE_DEBUG"] = "true"
    env["CARGO_PROFILE_RELEASE_STRIP"] = "none"
    return env

# Mach-O 64-bit, little endian. LC_UUID is what dsymutil and Apple match.
_MH_MAGIC_64 = 0xFEEDFACF
_LC_UUID = 0x1B

def macho_uuids(data):
    """UUIDs (lowercase hex) from a thin little-endian 64-bit Mach-O.

    An empty list means the file is not that kind of Mach-O or has no
    LC_UUID. strip does not change the UUID, so the stripped binary and
    the dSYM's DWARF file must agree.
    """
    if len(data) < 32 or int.from_bytes(data[:4], "little") != _MH_MAGIC_64:
        return []
    ncmds = int.from_bytes(data[16:20], "little")
    sizeofcmds = int.from_bytes(data[20:24], "little")
    offset = 32
    end = min(len(data), 32 + sizeofcmds)
    found = []
    for _ in range(ncmds):
        if offset + 8 > end:
            break
        cmd = int.from_bytes(data[offset:offset + 4], "little")
        cmdsize = int.from_bytes(data[offset + 4:offset + 8], "little")
        if cmdsize < 8 or offset + cmdsize > len(data):
            break
        if cmd == _LC_UUID and cmdsize >= 24:
            found.append(data[offset + 8:offset + 24].hex())
        offset += cmdsize
    return found

def format_uuid(hex32):
    text = hex32.upper()
    return f"{text[0:8]}-{text[8:12]}-{text[12:16]}-{text[16:20]}-{text[20:32]}"

def dsym_dwarf(dsym, binary_name):
    return dsym / "Contents" / "Resources" / "DWARF" / binary_name

def matching_uuids(binary, dsym):
    """Fail unless the stripped binary and the dSYM name the same UUIDs."""
    dwarf = dsym_dwarf(dsym, binary.name)
    if not dwarf.is_file():
        raise RuntimeError(f"{dsym} has no DWARF file {binary.name}")
    binary_ids = macho_uuids(binary.read_bytes())
    dwarf_ids = macho_uuids(dwarf.read_bytes())
    if not binary_ids or binary_ids != dwarf_ids:
        raise RuntimeError(
            f"dSYM UUIDs {dwarf_ids or ['missing']} do not match "
            f"{binary.name} UUIDs {binary_ids or ['missing']}"
        )
    return binary_ids

def install_dsyms(archive, dsyms):
    dest_root = archive / "dSYMs"
    dest_root.mkdir(parents=True, exist_ok=True)
    for dsym in dsyms:
        dest = dest_root / dsym.name
        if dest.exists():
            shutil.rmtree(dest)
        shutil.copytree(dsym, dest)
        print(f"Archive dSYM: {dest.relative_to(archive)}", flush=True)

def capture_rust_dsym(framework):
    """Write a dSYM for the gdext framework, then strip debug info from it.

    dsymutil must run before strip. The UUID check is the proof the dSYM
    still names the binary that will ship.
    """
    binary = framework / LIB
    if not binary.is_file():
        raise RuntimeError(f"{framework} has no {LIB}")
    dsym = framework.with_name(framework.name + ".dSYM")
    if dsym.exists():
        shutil.rmtree(dsym)
    run("dsymutil", binary, "-o", dsym)
    # -S drops debug info; -x drops local symbols. Exports stay, so the
    # dynamic linker can still find the gdext entry point.
    run("strip", "-x", "-S", binary)
    uuids = matching_uuids(binary, dsym)
    print(
        f"{dsym.name}: UUID {format_uuid(uuids[0])} matches the stripped binary",
        flush=True,
    )
    return dsym

def align_framework_minimum_os(project):
    # Godot (4.7.2 and 4.8) wraps the dylib with MinimumOSVersion 15.0, its platform
    # floor, and ignores the preset. The binary is linked at IOS_MIN. App
    # Store Connect rejects a plist floor below the binary's minimum.
    frameworks = list(project.rglob(f"{LIB}.framework"))
    if not frameworks:
        raise RuntimeError("Export is missing the iOS GDExtension framework")
    for framework in frameworks:
        info = framework / "Info.plist"
        if not info.is_file():
            raise RuntimeError(f"{framework} has no Info.plist")
        with info.open("rb") as f:
            metadata = plistlib.load(f)
        previous = metadata.get("MinimumOSVersion")
        metadata["MinimumOSVersion"] = IOS_MIN
        with info.open("wb") as f:
            plistlib.dump(metadata, f)
        print(f"{info.relative_to(project)}: MinimumOSVersion {previous} -> {IOS_MIN}", flush=True)

# Local archives use the Xcode account's development identity. The Actions
# workflow has only an Apple Distribution certificate in its keychain.
_CODE_SIGN_IDENTITIES = ("Apple Development", "Apple Distribution")
_ASC_KEY_ID = re.compile(r"[A-Z0-9]{10}\Z")
_ASC_ISSUER = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\Z"
)
_PEM_BEGIN = ("-----BEGIN PRIVATE KEY-----", "-----BEGIN EC PRIVATE KEY-----")

def normalize_asc_api_key(raw):
    """PEM text from APP_STORE_CONNECT_API_KEY_P8.

    The organization secret is either the AuthKey .p8, including its BEGIN
    and END lines, or base64 of that file (wrapped base64 is fine).
    """
    if not isinstance(raw, str) or not raw.strip():
        raise ValueError(
            "APP_STORE_CONNECT_API_KEY_P8 is neither a PEM private key nor base64 of one."
        )
    text = raw.replace("\r", "").strip()
    if "PRIVATE KEY" in text:
        pem = text
    else:
        compact = "".join(text.split())
        try:
            decoded = base64.b64decode(compact, validate=True)
            pem = decoded.decode("utf-8")
        except (binascii.Error, UnicodeDecodeError) as exc:
            raise ValueError(
                "APP_STORE_CONNECT_API_KEY_P8 is neither a PEM private key nor base64 of one."
            ) from exc
        pem = pem.replace("\r", "").strip()
    if not pem.endswith("\n"):
        pem += "\n"
    lines = [line.strip() for line in pem.splitlines() if line.strip()]
    if not lines or lines[0] not in _PEM_BEGIN:
        raise ValueError(
            "APP_STORE_CONNECT_API_KEY_P8 is not a PEM private key. "
            "Paste the AuthKey .p8, including the BEGIN and END lines, or base64 of that file."
        )
    return pem

def write_api_key_file(raw, dest):
    """Write normalize_asc_api_key(raw) to dest, mode 0600. The key is not printed."""
    try:
        pem = normalize_asc_api_key(raw)
    except ValueError as exc:
        print(f"::error::{exc}", flush=True)
        raise SystemExit(1) from exc
    path = Path(dest)
    path.write_text(pem, encoding="utf-8")
    path.chmod(0o600)

def asc_auth_args(env):
    """xcodebuild flags for an App Store Connect API key, or none.

    The testflight workflow sets all three variables together. All three
    unset is the Mac path, which uses the Xcode account.
    """
    path = env.get("ASC_API_KEY_PATH", "")
    key_id = env.get("ASC_API_KEY_ID", "")
    issuer = env.get("ASC_API_KEY_ISSUER_ID", "")
    if not path and not key_id and not issuer:
        return []
    missing = [name for name, value in (
        ("ASC_API_KEY_PATH", path),
        ("ASC_API_KEY_ID", key_id),
        ("ASC_API_KEY_ISSUER_ID", issuer),
    ) if not value]
    if missing:
        raise ValueError(
            "Set ASC_API_KEY_PATH, ASC_API_KEY_ID, and ASC_API_KEY_ISSUER_ID together; "
            f"missing {', '.join(missing)}"
        )
    key = Path(path).expanduser()
    try:
        key = key.resolve()
    except OSError as exc:
        raise ValueError(f"ASC_API_KEY_PATH cannot be resolved ({path})") from exc
    if not key.is_file():
        raise ValueError(f"ASC_API_KEY_PATH is not a file ({key})")
    try:
        text = key.read_text(encoding="utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(
            "ASC_API_KEY_PATH is not a PEM private key. Point it at the AuthKey .p8, not the .p12."
        ) from exc
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if not lines or lines[0] not in _PEM_BEGIN:
        raise ValueError(
            "ASC_API_KEY_PATH is not an App Store Connect API private key. "
            "The file should be the AuthKey .p8."
        )
    if _ASC_KEY_ID.fullmatch(key_id) is None:
        raise ValueError("ASC_API_KEY_ID must be 10 uppercase letters or digits")
    if _ASC_ISSUER.fullmatch(issuer) is None:
        raise ValueError("ASC_API_KEY_ISSUER_ID must be a UUID")
    return [
        "-authenticationKeyPath", str(key),
        "-authenticationKeyID", key_id,
        "-authenticationKeyIssuerID", issuer,
    ]

def code_sign_identity(env):
    """Apple Development on a Mac; Apple Distribution when an API key is set.

    IOS_CODE_SIGN_IDENTITY overrides either default. Any other value is
    refused so it cannot rewrite the codesign invocation.
    """
    chosen = env.get("IOS_CODE_SIGN_IDENTITY", "")
    if chosen:
        if chosen not in _CODE_SIGN_IDENTITIES:
            raise ValueError(
                "IOS_CODE_SIGN_IDENTITY must be 'Apple Development' or 'Apple Distribution'"
            )
        return chosen
    if env.get("ASC_API_KEY_PATH") or env.get("ASC_API_KEY_ID") or env.get("ASC_API_KEY_ISSUER_ID"):
        return "Apple Distribution"
    return "Apple Development"

# Profile names go on the xcodebuild command line as one argument. Spaces
# are fine. Quotes, newlines, and equals signs are not.
# Xcode's own App Store profile is named
# "iOS Team Store Provisioning Profile: <bundle id>", so the colon stays.
_PROFILE_NAME = re.compile(r"[A-Za-z0-9 ._()+:\-]{1,100}\Z")
_ASC_RESOURCE_ID = re.compile(r"[A-Za-z0-9-]{1,64}\Z")
_PROFILE_UUID = re.compile(r"[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}\Z")
_ASC_API = "https://api.appstoreconnect.apple.com"

def archive_command(project, archive, team, identity, auth, profile_name=None, xcode_managed=False):
    """xcodebuild archive.

    Apple Development keeps automatic signing and an empty profile
    specifier: that is the signed-in Xcode account (`just testflight`).
    A manually created App Store profile is manual. Xcode 26 treats
    automatic signing as development, so Automatic plus an explicit
    Apple Distribution identity fails before it signs. An Xcode-managed
    profile is the other way around: Manual rejects it, so the identity
    is left unset and -allowProvisioningUpdates stays on.
    """
    if identity not in _CODE_SIGN_IDENTITIES:
        raise ValueError("refusing to pass this code sign identity to xcodebuild")
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        raise ValueError("team id must be 10 letters or digits")
    shared = [
        "xcodebuild", "-project", project / f"{APP}.xcodeproj", "-scheme", APP,
        "-configuration", "Release", "-destination", "generic/platform=iOS",
        "-archivePath", archive,
    ]
    settings = [
        f"DEVELOPMENT_TEAM={team}",
        f"PRODUCT_BUNDLE_IDENTIFIER={BUNDLE}",
        f"CODE_SIGN_IDENTITY={identity}",
    ]
    if identity == "Apple Development" or xcode_managed:
        if identity == "Apple Development" and profile_name:
            raise ValueError("Apple Development archive does not take a provisioning profile name")
        # Empty identity: Xcode picks the distribution cert in the keychain.
        # Naming Apple Distribution here is the conflict Xcode 26 rejects.
        sign_as = "" if xcode_managed else identity
        return [
            *shared,
            "-allowProvisioningUpdates",
            *auth,
            f"DEVELOPMENT_TEAM={team}",
            f"PRODUCT_BUNDLE_IDENTIFIER={BUNDLE}",
            "CODE_SIGN_STYLE=Automatic",
            f"CODE_SIGN_IDENTITY={sign_as}",
            "PROVISIONING_PROFILE_SPECIFIER=",
            "archive",
        ]
    if not profile_name or _PROFILE_NAME.fullmatch(profile_name) is None:
        raise ValueError(
            "Apple Distribution archive needs the App Store provisioning profile name"
        )
    # No -allowProvisioningUpdates: the profile is already on disk, and
    # asking Xcode to manage signing here puts Automatic back.
    return [
        *shared,
        *settings,
        "CODE_SIGN_STYLE=Manual",
        f"PROVISIONING_PROFILE_SPECIFIER={profile_name}",
        "archive",
    ]

def normalize_serial(value):
    """Hex serial, no separators, no leading zeros. Empty stays empty."""
    text = str(value).strip().lower().replace(":", "").replace(" ", "")
    if text.startswith("serial="):
        text = text.split("=", 1)[1]
    text = text.lstrip("0")
    return text or "0"

def der_ecdsa_to_raw(der, size=32):
    """P-256 DER ECDSA signature to the raw R||S JWT form.

    openssl dgst -sign writes DER. ES256 wants 32-byte integers concatenated.
    """
    if len(der) < 8 or der[0] != 0x30:
        raise ValueError("ECDSA signature is not a DER sequence")

    def read_len(buf, index):
        first = buf[index]
        index += 1
        if first < 0x80:
            return first, index
        count = first & 0x7F
        if count == 0 or count > 2 or index + count > len(buf):
            raise ValueError("ECDSA signature length is not usable")
        return int.from_bytes(buf[index:index + count], "big"), index + count

    seq_len, index = read_len(der, 1)
    end = index + seq_len
    if end > len(der):
        raise ValueError("ECDSA signature is truncated")

    def read_int(buf, index):
        if index >= len(buf) or buf[index] != 0x02:
            raise ValueError("ECDSA signature is missing an integer")
        length, index = read_len(buf, index + 1)
        raw = buf[index:index + length]
        if len(raw) != length:
            raise ValueError("ECDSA signature integer is truncated")
        index += length
        raw = raw.lstrip(b"\x00") or b"\x00"
        if len(raw) > size:
            raise ValueError("ECDSA signature integer is too wide for P-256")
        return raw.rjust(size, b"\x00"), index

    r, index = read_int(der, index)
    s, index = read_int(der, index)
    return r + s

def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=")

def asc_token(key_id, issuer, sign, now):
    """ES256 JWT for the App Store Connect API. sign(bytes) -> raw R||S.

    The token is a bearer credential. Callers must not print it.
    """
    if _ASC_KEY_ID.fullmatch(key_id) is None:
        raise ValueError("ASC_API_KEY_ID must be 10 uppercase letters or digits")
    if _ASC_ISSUER.fullmatch(issuer) is None:
        raise ValueError("ASC_API_KEY_ISSUER_ID must be a UUID")
    header = b64url(json.dumps(
        {"alg": "ES256", "kid": key_id, "typ": "JWT"},
        separators=(",", ":"),
    ).encode())
    payload = b64url(json.dumps(
        {"iss": issuer, "iat": now, "exp": now + 600, "aud": "appstoreconnect-v1"},
        separators=(",", ":"),
    ).encode())
    signing_input = header + b"." + payload
    signature = sign(signing_input)
    if len(signature) != 64:
        raise ValueError("App Store Connect token signature must be 64 bytes")
    return (signing_input + b"." + b64url(signature)).decode("ascii")

def openssl_es256_sign(key_path, data):
    """Sign with the .p8 via openssl. The key and the signature are not printed."""
    proc = subprocess.run(
        ["openssl", "dgst", "-sha256", "-sign", str(key_path)],
        input=data,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError("Could not sign the App Store Connect request.")
    return der_ecdsa_to_raw(proc.stdout)

def asc_json(method, path, token, payload=None, urlopen=None):
    """One App Store Connect JSON call. path is the URL path, or an absolute next link.

    Failures name the status and Apple's error title. The token is not included.
    """
    if path.startswith("https://"):
        if not path.startswith(_ASC_API + "/"):
            raise RuntimeError("App Store Connect returned a link outside its API host.")
        url = path
    elif path.startswith("/"):
        url = _ASC_API + path
    else:
        raise RuntimeError("App Store Connect path is not a URL path.")
    data = None if payload is None else json.dumps(payload).encode()
    request = urllib.request.Request(url, data=data, method=method)
    request.add_header("Authorization", f"Bearer {token}")
    request.add_header("Accept", "application/json")
    if data is not None:
        request.add_header("Content-Type", "application/json")
    opener = urlopen or urllib.request.urlopen
    try:
        with opener(request, timeout=60) as response:
            body = response.read()
    except urllib.error.HTTPError as exc:
        detail = ""
        try:
            parsed = json.loads(exc.read().decode("utf-8", "replace"))
            detail = asc_error_text(parsed)
        except (json.JSONDecodeError, AttributeError, UnicodeError):
            detail = ""
        raise RuntimeError(
            f"App Store Connect {method} failed ({exc.code})"
            + (f": {detail}" if detail else "")
        ) from exc
    if not body:
        return {}
    return json.loads(body)

def asc_collect(path, get):
    """Follow links.next. get(path) returns one decoded page."""
    items = []
    seen = set()
    while path:
        if path in seen:
            raise RuntimeError("App Store Connect list repeated a page.")
        seen.add(path)
        page = get(path)
        items.extend(page.get("data") or [])
        nxt = (page.get("links") or {}).get("next") or ""
        if not nxt:
            break
        if nxt.startswith(_ASC_API):
            path = nxt[len(_ASC_API):]
        else:
            raise RuntimeError("App Store Connect returned an unexpected next link.")
    return items

def asc_error_text(payload):
    """Apple's title and detail, with the detail kept when it says more.

    The title is often only "This request is forbidden for security reasons".
    The detail is the part that names the role or the agreement.
    """
    errors = payload.get("errors") if isinstance(payload, dict) else None
    if not errors or not isinstance(errors[0], dict):
        return ""
    first = errors[0]
    title = str(first.get("title") or "").replace("\n", " ").strip()
    detail = str(first.get("detail") or "").replace("\n", " ").strip()
    if title and detail and detail not in title:
        text = f"{title}: {detail}"
    else:
        text = title or detail
    return text[:240]

def match_certificate(certificates, serial):
    """The one DISTRIBUTION certificate whose serial matches the keychain."""
    want = normalize_serial(serial)
    found = []
    for cert in certificates:
        attrs = cert.get("attributes") or {}
        if attrs.get("certificateType") not in (None, "DISTRIBUTION"):
            continue
        if normalize_serial(attrs.get("serialNumber") or "") == want:
            found.append(cert)
    if len(found) != 1:
        return None
    return found[0]

def match_bundle_id(bundle_ids, identifier):
    found = [
        item for item in bundle_ids
        if (item.get("attributes") or {}).get("identifier") == identifier
    ]
    if len(found) != 1:
        return None
    return found[0]

def profile_bundle_resource(profile):
    """Bundle id resource linked from a profile, or None when the link is absent."""
    data = ((profile.get("relationships") or {}).get("bundleId") or {}).get("data")
    if isinstance(data, dict):
        ident = data.get("id")
        return ident if isinstance(ident, str) else None
    return None

def profile_certificate_ids(profile):
    """Certificate resource ids linked from a profile.

    None means the payload had no certificates link. An empty list means
    the profile named no certificates.
    """
    rel = (profile.get("relationships") or {}).get("certificates")
    if not isinstance(rel, dict) or "data" not in rel:
        return None
    data = rel.get("data") or []
    if isinstance(data, dict):
        data = [data]
    if not isinstance(data, list):
        return None
    found = []
    for item in data:
        if isinstance(item, dict) and isinstance(item.get("id"), str):
            found.append(item["id"])
    return found

def choose_profile(profiles, bundle_resource_id, certificate_id):
    """Newest ACTIVE App Store profile that includes this certificate.

    The profile may list other certificates beside this one. A profile
    that does not include it, such as an older Xcode profile that only
    has a previous distribution certificate, is not a match.
    """
    matches = []
    for profile in profiles:
        attrs = profile.get("attributes") or {}
        if attrs.get("profileType") != "IOS_APP_STORE":
            continue
        if attrs.get("profileState") not in (None, "ACTIVE"):
            continue
        if profile_bundle_resource(profile) != bundle_resource_id:
            continue
        certs = profile_certificate_ids(profile) or []
        if certificate_id not in certs:
            continue
        matches.append(profile)
    if not matches:
        return None
    matches.sort(
        key=lambda profile: (profile.get("attributes") or {}).get("expirationDate") or "",
        reverse=True,
    )
    return matches[0]

def profile_create_body(name, bundle_resource_id, certificate_id):
    if _PROFILE_NAME.fullmatch(name) is None:
        raise ValueError("refusing to create a profile with this name")
    return {
        "data": {
            "type": "profiles",
            "attributes": {"name": name, "profileType": "IOS_APP_STORE"},
            "relationships": {
                "bundleId": {"data": {"type": "bundleIds", "id": bundle_resource_id}},
                "certificates": {"data": [{"type": "certificates", "id": certificate_id}]},
            },
        }
    }

def require_resource_id(value, label):
    if not isinstance(value, str) or _ASC_RESOURCE_ID.fullmatch(value) is None:
        raise RuntimeError(f"App Store Connect {label} is not usable.")
    return value

def der_certificate_serial(der, read_serial=None):
    """Serial of one DER certificate. Empty when it cannot be read.

    read_serial replaces openssl in tests. The certificate is not printed.
    """
    if read_serial is not None:
        return normalize_serial(read_serial(der))
    proc = subprocess.run(
        ["openssl", "x509", "-inform", "DER", "-noout", "-serial"],
        input=der,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0:
        return ""
    return normalize_serial(proc.stdout.decode("utf-8", "replace"))

def profile_covers(plist_bytes, bundle_id, serial, read_serial=None):
    """True when any embedded certificate is the keychain certificate.

    Xcode's App Store profile embeds the current distribution certificate
    and an older one. The extra certificate does not reject the profile.
    application-identifier is TEAMID.bundle. The team id is ten letters or
    digits, so a longer bundle id cannot pass by being a suffix.
    """
    data = plistlib.loads(plist_bytes)
    app_id = (data.get("Entitlements") or {}).get("application-identifier")
    suffix = "." + bundle_id
    if not isinstance(app_id, str) or not app_id.endswith(suffix):
        return False
    team = app_id[:-len(suffix)]
    if re.fullmatch(r"[A-Z0-9]{10}", team) is None:
        return False
    want = normalize_serial(serial)
    certs = data.get("DeveloperCertificates") or []
    if not isinstance(certs, list):
        return False
    for der in certs:
        if isinstance(der, bytes) and der_certificate_serial(der, read_serial) == want:
            return True
    return False

def profiles_for_bundle(profiles, bundle_resource_id):
    """ACTIVE App Store profiles that may belong to this bundle id.

    A missing bundle link stays: the collection include can drop it, and
    the profile bytes still name the app. A link to a different bundle goes.
    At most fifteen, newest expiration first.
    """
    found = []
    for profile in profiles:
        attrs = profile.get("attributes") or {}
        if attrs.get("profileType") != "IOS_APP_STORE":
            continue
        if attrs.get("profileState") not in (None, "ACTIVE"):
            continue
        linked = profile_bundle_resource(profile)
        if linked not in (None, bundle_resource_id):
            continue
        found.append(profile)
    found.sort(
        key=lambda profile: (profile.get("attributes") or {}).get("expirationDate") or "",
        reverse=True,
    )
    return found[:15]

class InstalledProfile:
    """The profile name Xcode matches, and whether Xcode created it."""

    __slots__ = ("name", "xcode_managed")

    def __init__(self, name, xcode_managed):
        self.name = name
        self.xcode_managed = xcode_managed

def profile_is_xcode_managed(plist_bytes):
    """True when the profile was created by Xcode automatic signing.

    Manual signing rejects that profile. The key is absent on a profile
    created in Certificates, Identifiers & Profiles.
    """
    return plistlib.loads(plist_bytes).get("IsXcodeManaged") is True

def read_profile_metadata(plist_bytes):
    data = plistlib.loads(plist_bytes)
    name = data.get("Name")
    uuid = data.get("UUID")
    if not isinstance(name, str) or _PROFILE_NAME.fullmatch(name) is None:
        raise RuntimeError("Provisioning profile name cannot be passed to xcodebuild.")
    if not isinstance(uuid, str) or _PROFILE_UUID.fullmatch(uuid) is None:
        raise RuntimeError("Provisioning profile UUID is not a UUID.")
    return name, uuid

def install_provisioning_profile(profile_bytes, plist_bytes, dest_dir):
    """Write the profile where Xcode looks. Returns its Name."""
    name, uuid = read_profile_metadata(plist_bytes)
    dest_dir = Path(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest = dest_dir / f"{uuid}.mobileprovision"
    dest.write_bytes(profile_bytes)
    dest.chmod(0o600)
    return name

def decode_cms_profile(profile_bytes, decoder=None):
    """Provisioning profile bytes to the embedded plist.

    decoder replaces `security cms -D` in tests. The profile is not printed.
    """
    if decoder is not None:
        return decoder(profile_bytes)
    proc = subprocess.run(
        ["security", "cms", "-D"],
        input=profile_bytes,
        capture_output=True,
        check=False,
    )
    if proc.returncode != 0 or not proc.stdout:
        raise RuntimeError("Could not decode the provisioning profile.")
    return proc.stdout

def keychain_distribution_serial(find=None, read_serial=None):
    """Serial of the Apple Distribution certificate in the keychain.

    find and read_serial replace the security and openssl calls in tests.
    The certificate PEM is not printed.
    """
    if find is None:
        proc = subprocess.run(
            ["security", "find-certificate", "-c", "Apple Distribution", "-p"],
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0 or b"BEGIN CERTIFICATE" not in proc.stdout:
            raise RuntimeError(
                "The keychain has no Apple Distribution certificate. "
                "Import the distribution .p12 before archiving with the API key."
            )
        pem = proc.stdout
    else:
        pem = find()
    if read_serial is None:
        proc = subprocess.run(
            ["openssl", "x509", "-noout", "-serial"],
            input=pem,
            capture_output=True,
            check=False,
        )
        if proc.returncode != 0:
            raise RuntimeError("Could not read the Apple Distribution certificate serial.")
        text = proc.stdout.decode("utf-8", "replace")
    else:
        text = read_serial(pem)
    serial = normalize_serial(text)
    if serial == "0" and "serial=" not in text.lower() and not text.strip("0"):
        raise RuntimeError("Could not read the Apple Distribution certificate serial.")
    return serial

def force_manual_signing(project_dir):
    """Godot writes ProvisioningStyle = Automatic. Xcode 26 then refuses a
    distribution identity. The command line also sets Manual; this makes
    the project file agree.
    """
    pbx = Path(project_dir) / f"{APP}.xcodeproj" / "project.pbxproj"
    if not pbx.is_file():
        raise RuntimeError(f"{pbx} is missing")
    text = pbx.read_text(encoding="utf-8")
    updated = text.replace("ProvisioningStyle = Automatic;", "ProvisioningStyle = Manual;")
    if updated != text:
        pbx.write_text(updated, encoding="utf-8")
    return updated != text

def list_app_store_profiles(bundle_resource_id, get):
    """Profiles for this bundle id. get(path) returns one decoded page.

    The bundle route cannot mix in another app. A 400, 403, or 404 falls
    back to the team list, which is what a key that can read profiles
    already answered. include= stays off the collection: Apple drops the
    certificate link when the included resources are truncated, and a
    real profile then looks unmatched.
    """
    direct = f"/v1/bundleIds/{bundle_resource_id}/profiles?limit=200"
    try:
        return asc_collect(direct, get)
    except RuntimeError as exc:
        text = str(exc)
        if not any(code in text for code in (" (400)", " (403)", " (404)")):
            raise
    return asc_collect(
        "/v1/profiles?filter[profileType]=IOS_APP_STORE&limit=200",
        get,
    )

def decode_profile_content(content):
    """Base64 profile bytes, or None when the attribute is absent."""
    if not isinstance(content, str) or content == "":
        return None
    try:
        raw = base64.b64decode(content, validate=True)
    except binascii.Error as exc:
        raise RuntimeError("App Store Connect profile content is not base64.") from exc
    if not raw:
        return None
    return raw

def fetch_profile_parts(profile_id, get, decoder):
    """Profile bytes and the embedded plist. get(path) returns decoded JSON."""
    require_resource_id(profile_id, "profile id")
    detail = get(f"/v1/profiles/{profile_id}")
    raw = decode_profile_content(
        ((detail.get("data") or {}).get("attributes") or {}).get("profileContent")
    )
    if raw is None:
        raise RuntimeError("App Store Connect did not return the provisioning profile.")
    return raw, decode_cms_profile(raw, decoder)

def listed_profile_parts(profile, get, decoder):
    """Bytes from the list, or from GET /v1/profiles/{id}.

    Xcode's App Store profile is returned by the bundle-id list with
    profileContent already set. GET /v1/profiles/{id} answers 404 for that
    id, so the list content is the file. A 404 with no list content skips
    the profile. Any other GET error still fails.
    """
    raw = decode_profile_content((profile.get("attributes") or {}).get("profileContent"))
    if raw is not None:
        return raw, decode_cms_profile(raw, decoder)
    profile_id = profile.get("id")
    if not isinstance(profile_id, str) or _ASC_RESOURCE_ID.fullmatch(profile_id) is None:
        return None
    try:
        return fetch_profile_parts(profile_id, get, decoder)
    except RuntimeError as exc:
        if " (404)" in str(exc):
            return None
        raise

def matching_profile_contents(
    profiles, bundle_resource_id, bundle_id, serial, get, decoder, read_serial,
):
    """Read candidates choose_profile did not select.

    A list can omit the certificate link, and that link's id can disagree
    with the certificate resource id. The embedded serial is the check
    Xcode uses. Returns (raw, plist) or None.
    """
    for profile in profiles_for_bundle(profiles, bundle_resource_id):
        parts = listed_profile_parts(profile, get, decoder)
        if parts is None:
            continue
        raw, plist_bytes = parts
        if profile_covers(plist_bytes, bundle_id, serial, read_serial):
            return raw, plist_bytes
    return None

_PROFILE_CREATE_FORBIDDEN = (
    "App Store Connect refused to create a distribution provisioning profile. "
    "Reading profiles succeeded. Creating an App Store profile needs an Admin "
    "team key. Create the profile once in Certificates, Identifiers & Profiles "
    "for this bundle id and the Apple Distribution certificate, or replace the "
    "key with an Admin team key."
)

def create_distribution_profile(post, token, bundle_id, bundle_resource_id, certificate_id):
    """POST the App Store profile. post(path, token, body) returns decoded JSON.

    A 403 stays a failure. The message names the Admin key. The token is
    not included.
    """
    try:
        created = post(
            "/v1/profiles",
            token,
            profile_create_body(
                f"{bundle_id} App Store", bundle_resource_id, certificate_id,
            ),
        )
    except RuntimeError as exc:
        text = str(exc)
        if " (403)" in text:
            raise RuntimeError(f"{_PROFILE_CREATE_FORBIDDEN} {text}") from exc
        raise
    chosen = created.get("data") or {}
    if not isinstance(chosen, dict) or not chosen.get("id"):
        raise RuntimeError("App Store Connect did not return the new provisioning profile.")
    return chosen["id"]

def prepare_distribution_profile(
    env, bundle_id, profiles_dir, now, get, post, serial, decoder, sign=None,
    read_serial=None,
):
    """Download or create the App Store profile and install it.

    Returns the installed profile. name is for PROVISIONING_PROFILE_SPECIFIER
    when the profile is not Xcode-managed.
    get(path, token) and post(path, token, body) return decoded JSON.
    sign(data) returns a raw 64-byte ES256 signature. Production uses openssl.
    read_serial replaces openssl when a profile's certificate link is missing.
    The token and the profile bytes are not printed.
    """
    key_id = env.get("ASC_API_KEY_ID", "")
    issuer = env.get("ASC_API_KEY_ISSUER_ID", "")
    if sign is None:
        key_path = env.get("ASC_API_KEY_PATH", "")
        sign = lambda data, path=key_path: openssl_es256_sign(path, data)
    if not re.fullmatch(r"[A-Za-z0-9.-]{1,200}", bundle_id):
        raise ValueError("bundle id is not usable")
    token = asc_token(key_id, issuer, sign, now)
    certificates = asc_collect(
        "/v1/certificates?filter[certificateType]=DISTRIBUTION&limit=200",
        lambda path: get(path, token),
    )
    cert = match_certificate(certificates, serial)
    if cert is None:
        raise RuntimeError(
            "No App Store Connect distribution certificate matches the "
            "Apple Distribution certificate in the keychain."
        )
    bundles = asc_collect(
        f"/v1/bundleIds?filter[identifier]={bundle_id}&limit=10",
        lambda path: get(path, token),
    )
    bundle = match_bundle_id(bundles, bundle_id)
    if bundle is None:
        raise RuntimeError(f"App Store Connect has no bundle id {bundle_id}.")
    bundle_resource_id = require_resource_id(bundle["id"], "bundle id")
    certificate_id = require_resource_id(cert["id"], "certificate id")
    profiles = list_app_store_profiles(
        bundle_resource_id, lambda path: get(path, token),
    )
    candidates = profiles_for_bundle(profiles, bundle_resource_id)
    print(f"App Store profiles for this bundle: {len(candidates)}", flush=True)
    def read(path):
        return get(path, token)

    chosen = choose_profile(profiles, bundle_resource_id, certificate_id)
    matched = listed_profile_parts(chosen, read, decoder) if chosen is not None else None
    if matched is None:
        matched = matching_profile_contents(
            profiles, bundle_resource_id, bundle_id, serial,
            read, decoder, read_serial,
        )
    if matched is None:
        profile_id = create_distribution_profile(
            post, token, bundle_id, bundle_resource_id, certificate_id,
        )
        raw, plist_bytes = fetch_profile_parts(profile_id, read, decoder)
    else:
        raw, plist_bytes = matched
    return InstalledProfile(
        install_provisioning_profile(raw, plist_bytes, profiles_dir),
        profile_is_xcode_managed(plist_bytes),
    )

def upload_destination(has_api_key):
    """export when an API key is set; upload for a signed-in Xcode account.

    xcodebuild -exportArchive with destination=upload ignores
    -authenticationKeyPath on CI runners and asks for an Apple ID. The API-key
    path exports an IPA and xcrun altool uploads it. `just testflight --upload`
    leaves the three ASC_API_KEY_* variables unset and keeps destination=upload.
    """
    return "export" if has_api_key else "upload"

def export_options(team, external, destination="upload", profile_name=None):
    if destination not in ("upload", "export"):
        raise ValueError("destination must be 'upload' or 'export'")
    options = dict(
        method="app-store-connect",
        destination=destination,
        teamID=team,
        testFlightInternalTestingOnly=not external,
        manageAppVersionAndBuildNumber=False,
        uploadSymbols=True,
    )
    if profile_name:
        if _PROFILE_NAME.fullmatch(profile_name) is None:
            raise ValueError("refusing to export with this provisioning profile name")
        options["signingStyle"] = "manual"
        options["signingCertificate"] = "Apple Distribution"
        options["provisioningProfiles"] = {BUNDLE: profile_name}
    else:
        options["signingStyle"] = "automatic"
    return options

def exported_ipa(export_dir):
    found = sorted(path for path in Path(export_dir).glob("*.ipa") if path.is_file())
    if len(found) != 1:
        raise RuntimeError(f"Expected one IPA in {export_dir}, found {len(found)}")
    return found[0]

def altool_upload_command(ipa, key_id, issuer):
    """xcrun altool --upload-app. altool reads AuthKey_<id>.p8 from its search path."""
    if _ASC_KEY_ID.fullmatch(key_id) is None:
        raise ValueError("ASC_API_KEY_ID must be 10 uppercase letters or digits")
    if _ASC_ISSUER.fullmatch(issuer) is None:
        raise ValueError("ASC_API_KEY_ISSUER_ID must be a UUID")
    return [
        "xcrun", "altool", "--upload-app", "--type", "ios",
        "--file", str(ipa),
        "--apiKey", key_id,
        "--apiIssuer", issuer,
    ]

def _install_key(source, dest):
    """Copy the .p8 to dest. Return True when this call created dest.

    An existing different key is left in place and refused. A symlink is
    refused so the copy cannot write through to somewhere else.
    """
    if dest.is_symlink():
        raise RuntimeError(f"Refusing to follow a symlink at {dest}")
    data = source.read_bytes()
    if dest.exists():
        if dest.read_bytes() != data:
            raise RuntimeError(
                f"Refusing to overwrite {dest}. Move that API key aside first."
            )
        dest.chmod(0o600)
        return False
    dest.write_bytes(data)
    dest.chmod(0o600)
    return True

def place_altool_key(source, key_id, work, home=None):
    """Put AuthKey_<id>.p8 where altool looks, and list files this call created.

    altool searches ./private_keys relative to its cwd and
    ~/.appstoreconnect/private_keys. work is that cwd. Copies that were
    already there (a Mac that keeps its AuthKey in the home directory) are
    not returned, so the caller does not delete them after the upload.
    """
    if _ASC_KEY_ID.fullmatch(key_id) is None:
        raise ValueError("ASC_API_KEY_ID must be 10 uppercase letters or digits")
    source = Path(source)
    if not source.is_file():
        raise ValueError(f"ASC_API_KEY_PATH is not a file ({source})")
    name = f"AuthKey_{key_id}.p8"
    created = []
    local_dir = Path(work) / "private_keys"
    local_dir.mkdir(parents=True, exist_ok=True)
    local_dir.chmod(0o700)
    if _install_key(source, local_dir / name):
        created.append(local_dir / name)
    home_root = Path.home() if home is None else Path(home)
    home_dir = home_root / ".appstoreconnect" / "private_keys"
    home_dir.mkdir(parents=True, exist_ok=True)
    home_dir.chmod(0o700)
    home_key = home_dir / name
    if _install_key(source, home_key):
        created.append(home_key)
    return Path(work), created

def upload_with_altool(ipa, source, key_id, issuer, work, home=None, runner=None):
    """Export is already done. altool uploads the IPA, then created key copies go away.

    runner replaces the process spawn in tests. Production leaves it unset and
    uses subprocess.run.
    """
    cwd, created = place_altool_key(source, key_id, work, home=home)
    command = [str(part) for part in altool_upload_command(ipa, key_id, issuer)]
    print(f"Uploading {Path(ipa).name} with xcrun altool", flush=True)
    try:
        if runner is None:
            subprocess.run(command, cwd=cwd, check=True)
        else:
            runner(command, cwd=cwd, check=True)
    finally:
        for path in created:
            path.unlink(missing_ok=True)

def read_what_to_test(path=None):
    """Tester notes from ios/WhatToTest.en-US.txt.

    The file must exist, be non-empty after stripping, and stay within
    Apple's 4000-character What to Test limit. Surrounding whitespace is
    dropped; the returned text is what App Store Connect stores.
    """
    notes_path = WHAT_TO_TEST if path is None else Path(path)
    if not notes_path.is_file():
        raise ValueError(f"Missing TestFlight What to Test notes: {notes_path}")
    try:
        text = notes_path.read_text(encoding="utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError(f"{notes_path} is not UTF-8 text.") from exc
    notes = text.strip()
    if not notes:
        raise ValueError(f"{notes_path} is empty.")
    if len(notes) > WHAT_TO_TEST_MAX:
        raise ValueError(
            f"{notes_path} is {len(notes)} characters; "
            f"TestFlight What to Test allows {WHAT_TO_TEST_MAX}."
        )
    return notes

def copy_what_to_test(dest_dir, notes=None):
    """Write the validated notes next to the archive output."""
    dest_dir = Path(dest_dir)
    dest_dir.mkdir(parents=True, exist_ok=True)
    dest = dest_dir / WHAT_TO_TEST.name
    body = notes if notes is not None else read_what_to_test()
    dest.write_text(body + "\n", encoding="utf-8")
    return dest

def ios_short_version(preset_text=None):
    """CFBundleShortVersionString from the iOS export preset."""
    text = (
        preset_text if preset_text is not None
        else (ROOT / "export_presets.cfg").read_text(encoding="utf-8")
    )
    match = re.search(
        r'(?m)^name="iOS"\n(?:.*\n)*?^application/short_version="([^"\n]+)"',
        text,
    )
    if match is None:
        raise ValueError("export_presets.cfg has no iOS application/short_version")
    version = match.group(1)
    if not re.fullmatch(r"[0-9]+(?:\.[0-9]+){0,2}", version):
        raise ValueError(f"iOS short version is not usable ({version})")
    return version

def has_asc_api_credentials(env):
    """True when all three App Store Connect API key variables are set."""
    return bool(
        env.get("ASC_API_KEY_PATH")
        and env.get("ASC_API_KEY_ID")
        and env.get("ASC_API_KEY_ISSUER_ID")
    )

def notes_fallback_message(notes_path, reason):
    """Non-fatal message after a successful IPA upload that could not set notes."""
    return (
        f"{reason} The IPA upload succeeded. "
        f"Paste the TestFlight What to Test notes from {notes_path} by hand."
    )

def quote_filter(value):
    return urllib.parse.quote(str(value), safe=".-_")

def builds_query(app_id, short_version, build_number):
    """GET /v1/builds filtered by app, marketing version, and build number."""
    require_resource_id(app_id, "app id")
    return (
        "/v1/builds"
        f"?filter[app]={quote_filter(app_id)}"
        f"&filter[version]={quote_filter(build_number)}"
        f"&filter[preReleaseVersion.version]={quote_filter(short_version)}"
        "&limit=20"
    )

def match_app(apps, bundle_id):
    found = [
        item for item in apps
        if (item.get("attributes") or {}).get("bundleId") == bundle_id
    ]
    if len(found) != 1:
        return None
    return found[0]

def match_uploaded_build(builds, build_number):
    """The build whose CFBundleVersion matches, or None."""
    found = [
        item for item in builds
        if (item.get("attributes") or {}).get("version") == build_number
    ]
    if not found:
        return None
    return found[0]

def en_us_localization(localizations):
    for item in localizations:
        if (item.get("attributes") or {}).get("locale") == WHAT_TO_TEST_LOCALE:
            return item
    return None

def localization_create_body(build_id, notes):
    require_resource_id(build_id, "build id")
    return {
        "data": {
            "type": "betaBuildLocalizations",
            "attributes": {
                "locale": WHAT_TO_TEST_LOCALE,
                "whatsNew": notes,
            },
            "relationships": {
                "build": {"data": {"type": "builds", "id": build_id}},
            },
        }
    }

def localization_update_body(loc_id, notes):
    require_resource_id(loc_id, "localization id")
    return {
        "data": {
            "type": "betaBuildLocalizations",
            "id": loc_id,
            "attributes": {"whatsNew": notes},
        }
    }

def poll_for_build(
    get, token_fn, app_id, short_version, build_number,
    timeout=BUILD_POLL_TIMEOUT, interval=BUILD_POLL_INTERVAL,
    sleep=None, monotonic=None,
):
    """Wait until GET /v1/builds returns this upload. None on timeout.

    get(path, token) returns decoded JSON. token_fn() returns a JWT.
    The token is not printed.
    """
    sleeper = time.sleep if sleep is None else sleep
    clock = time.monotonic if monotonic is None else monotonic
    deadline = clock() + timeout
    query = builds_query(app_id, short_version, build_number)
    while True:
        try:
            page = get(query, token_fn())
            builds = page.get("data") or []
            matched = match_uploaded_build(builds, build_number)
            if matched is not None:
                return matched
        except RuntimeError:
            matched = None
        if clock() >= deadline:
            return None
        sleeper(interval)

def set_beta_build_notes(get, post, patch, token, build_id, notes):
    """Create or update the en-US betaBuildLocalization for this build.

    GET /v1/builds/{id}/betaBuildLocalizations, then PATCH when locale
    en-US is already there, otherwise POST a new localization.
    """
    require_resource_id(build_id, "build id")
    localizations = asc_collect(
        f"/v1/builds/{build_id}/betaBuildLocalizations",
        lambda path: get(path, token),
    )
    existing = en_us_localization(localizations)
    if existing is not None:
        loc_id = require_resource_id(existing.get("id"), "localization id")
        patch(
            f"/v1/betaBuildLocalizations/{loc_id}",
            token,
            localization_update_body(loc_id, notes),
        )
        return "updated"
    post(
        "/v1/betaBuildLocalizations",
        token,
        localization_create_body(build_id, notes),
    )
    return "created"

def publish_what_to_test(
    notes, short_version, build_number, env, notes_path=None,
    get=None, post=None, patch=None, sign=None,
    sleep=None, monotonic=None, now=None,
    timeout=BUILD_POLL_TIMEOUT, interval=BUILD_POLL_INTERVAL,
):
    """Set TestFlight What to Test after a successful upload.

    Missing API credentials, a build that never appears, or an App Store
    Connect error are non-fatal: the IPA is already uploaded. The JWT and
    the .p8 are not printed.
    """
    path = WHAT_TO_TEST if notes_path is None else Path(notes_path)
    if not has_asc_api_credentials(env):
        print(
            notes_fallback_message(
                path,
                "No App Store Connect API credentials.",
            ),
            flush=True,
        )
        print(notes, flush=True)
        return False
    key_id = env.get("ASC_API_KEY_ID", "")
    issuer = env.get("ASC_API_KEY_ISSUER_ID", "")
    if sign is None:
        key_path = env.get("ASC_API_KEY_PATH", "")
        sign = lambda data, key=key_path: openssl_es256_sign(key, data)
    if get is None:
        get = lambda url, token: asc_json("GET", url, token)
    if post is None:
        post = lambda url, token, body: asc_json("POST", url, token, body)
    if patch is None:
        patch = lambda url, token, body: asc_json("PATCH", url, token, body)
    issued_token = None
    issued_at = 0

    def token():
        nonlocal issued_token, issued_at
        stamp = int(time.time()) if now is None else int(now() if callable(now) else now)
        if issued_token is None or stamp - issued_at >= _ASC_TOKEN_REFRESH:
            issued_token = asc_token(key_id, issuer, sign, stamp)
            issued_at = stamp
        return issued_token

    try:
        apps = asc_collect(
            f"/v1/apps?filter[bundleId]={quote_filter(BUNDLE)}&limit=10",
            lambda url: get(url, token()),
        )
        app = match_app(apps, BUNDLE)
        if app is None:
            print(
                notes_fallback_message(
                    path,
                    f"App Store Connect has no app for bundle id {BUNDLE}.",
                ),
                flush=True,
            )
            print(notes, flush=True)
            return False
        app_id = require_resource_id(app.get("id"), "app id")
        print(
            f"Waiting for App Store Connect to list build {build_number} "
            f"({short_version})",
            flush=True,
        )
        build = poll_for_build(
            get, token, app_id, short_version, build_number,
            timeout=timeout, interval=interval, sleep=sleep, monotonic=monotonic,
        )
        if build is None:
            print(
                notes_fallback_message(
                    path,
                    "The uploaded build did not appear in App Store Connect "
                    "before the wait ended.",
                ),
                flush=True,
            )
            print(notes, flush=True)
            return False
        build_id = require_resource_id(build.get("id"), "build id")
        action = set_beta_build_notes(get, post, patch, token(), build_id, notes)
        print(f"What to Test notes {action} for {WHAT_TO_TEST_LOCALE}.", flush=True)
        return True
    except (RuntimeError, ValueError) as exc:
        detail = str(exc).replace("\n", " ").strip()
        print(
            notes_fallback_message(
                path,
                f"Could not set What to Test notes ({detail}).",
            ),
            flush=True,
        )
        print(notes, flush=True)
        return False

def export_command(archive, options, export_path, auth, allow_provisioning_updates=True):
    command = [
        "xcodebuild", "-exportArchive", "-archivePath", archive,
        "-exportOptionsPlist", options, "-exportPath", export_path,
    ]
    # Manual export already has the profile. Asking Xcode to update
    # provisioning here switches the style back to automatic.
    if allow_provisioning_updates:
        command.append("-allowProvisioningUpdates")
    command.extend(auth)
    return command

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--upload", action="store_true", help="upload the archive to TestFlight (internal-only unless --external is set)")
    parser.add_argument("--external", action="store_true", help="allow an uploaded build to be submitted for external beta review")
    parser.add_argument("--check", action="store_true", help="check local prerequisites without building or contacting Apple")
    parser.add_argument("--build-number", default=default_build_number())
    args = parser.parse_args()
    if sys.platform != "darwin":
        parser.error("Run on macOS with Xcode installed")
    for tool in ("xcodebuild", "rustup", "python3"):
        if not shutil.which(tool):
            parser.error(f"Missing {tool}")
    godot = os.environ.get("GODOT_BIN", "godot")
    version = subprocess.check_output([godot, "--version"], text=True).strip()
    if not version.startswith(f"{godot_template.GODOT_VERSION}."):
        parser.error(f"Godot {godot_template.GODOT_VERSION} and matching export templates required; "
                     f"found {version}. Set GODOT_BIN.")
    preset = (ROOT / "export_presets.cfg").read_text()
    match = re.search(r'^application/app_store_team_id="([^"\n]+)"', preset, re.M)
    team = os.environ.get("IOS_TEAM") or (match.group(1) if match else "")
    if not re.fullmatch(r"[A-Z0-9]{10}", team):
        parser.error("Set IOS_TEAM to your Apple Developer Program team ID")
    if not re.fullmatch(r"[1-9][0-9]{0,3}(?:\.[0-9]{1,2}){0,2}", args.build_number):
        parser.error("Build number must have a positive major of up to four digits and up to two components of two digits")
    try:
        auth = asc_auth_args(os.environ)
        identity = code_sign_identity(os.environ)
        notes = read_what_to_test()
        short_version = ios_short_version()
    except ValueError as exc:
        parser.error(str(exc))
    run("xcodebuild", "-version")
    print(f"{APP}: {BUNDLE}; team {team}; build {args.build_number}", flush=True)
    print(f"Signing identity: {identity}", flush=True)
    print(
        f"What to Test: {WHAT_TO_TEST.relative_to(ROOT)} ({len(notes)} characters)",
        flush=True,
    )
    if auth:
        print("App Store Connect API key: set", flush=True)
    if args.check:
        prepare_ios_template(dry_run=True)
        return
    # Resolve ios.zip before the Rust build so a missing template fails first.
    # The release preset names this path; without it Godot stops.
    prepare_ios_template(dry_run=False)
    cargo = subprocess.check_output(["rustup", "which", "cargo"], cwd=ROOT, text=True).strip()
    rustc = subprocess.check_output(["rustup", "which", "rustc"], cwd=ROOT, text=True).strip()
    env = dict(os.environ, RUSTC=rustc, IPHONEOS_DEPLOYMENT_TARGET=IOS_MIN)
    run("rustup", "target", "add", "aarch64-apple-ios")
    run(cargo, "build", "-p", CRATE, env=env)
    run(cargo, "build", "--release", "-p", CRATE, "--target", "aarch64-apple-ios", env=ios_release_env(env))
    stage = ROOT / "build" / "testflight" / args.build_number
    stage.mkdir(parents=True, exist_ok=False)
    copy_what_to_test(stage, notes)
    project = stage / "project"
    project.mkdir()
    run("bash", "tools/godot_headless.sh", "--frame-delay", "800", "--import")
    run("bash", "tools/godot_headless.sh", "--export-release", "iOS", project / f"{APP}.ipa")
    align_framework_minimum_os(project)
    dsyms = [capture_rust_dsym(framework) for framework in sorted(project.rglob(f"{LIB}.framework"))]
    info = project / APP / f"{APP}-Info.plist"
    with info.open("rb") as f:
        metadata = plistlib.load(f)
    metadata["CFBundleVersion"] = args.build_number
    # Neither game requests camera, microphone, or photo access.
    for key in ("NSCameraUsageDescription", "NSMicrophoneUsageDescription", "NSPhotoLibraryUsageDescription"):
        if metadata.get(key) == "":
            metadata.pop(key)
    with info.open("wb") as f:
        plistlib.dump(metadata, f)
    archive = stage / f"{APP}.xcarchive"
    installed = None
    if identity == "Apple Distribution":
        installed = prepare_distribution_profile(
            os.environ,
            BUNDLE,
            Path.home() / "Library" / "MobileDevice" / "Provisioning Profiles",
            int(datetime.datetime.now(datetime.timezone.utc).timestamp()),
            lambda path, token: asc_json("GET", path, token),
            lambda path, token, body: asc_json("POST", path, token, body),
            keychain_distribution_serial(),
            None,
        )
        print(f"App Store profile: {installed.name}", flush=True)
        if installed.xcode_managed:
            print("Xcode-managed profile: automatic signing", flush=True)
        else:
            force_manual_signing(project)
    # A manual profile name goes on the archive command. An Xcode-managed
    # profile is installed for Xcode to find, and the command stays automatic.
    profile_name = None if installed is None or installed.xcode_managed else installed.name
    run(*archive_command(
        project, archive, team, identity, auth, profile_name,
        xcode_managed=installed is not None and installed.xcode_managed,
    ))
    install_dsyms(archive, dsyms)
    print(f"Archive: {archive}", flush=True)
    if args.upload:
        has_api_key = bool(auth)
        options = stage / "ExportOptions.plist"
        with options.open("wb") as f:
            plistlib.dump(
                export_options(
                    team,
                    args.external,
                    upload_destination(has_api_key),
                    profile_name,
                ),
                f,
            )
        export_dir = stage / ("export" if has_api_key else "upload")
        run(*export_command(
            archive,
            options,
            export_dir,
            auth,
            allow_provisioning_updates=profile_name is None,
        ))
        if has_api_key:
            upload_with_altool(
                exported_ipa(export_dir),
                os.environ["ASC_API_KEY_PATH"],
                os.environ["ASC_API_KEY_ID"],
                os.environ["ASC_API_KEY_ISSUER_ID"],
                stage / "altool",
            )
        print("Uploaded. Wait for Apple processing, then assign the build to a TestFlight group.")
        publish_what_to_test(
            notes,
            short_version,
            args.build_number,
            os.environ,
            notes_path=stage / WHAT_TO_TEST.name,
        )

if __name__ == "__main__":
    main()
