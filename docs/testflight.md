# Personal TestFlight testing

Bundle ID: `com.cascadiacollections.saltline`. Apple team: `9L45FNA7XM`.

App Store Connect record: [Saltline Dev](https://appstoreconnect.apple.com/apps/6826944922/distribution) (Apple ID `6826944922`). The **Personal Testing** internal group has automatic distribution enabled and includes the account-holder Apple Account.

Use a paid Apple Developer Program team, Xcode signed into that account in Settings > Accounts, Rust via rustup, and Godot **4.8** with matching iOS export templates. Set `GODOT_BIN` if your default Godot differs. Set `IOS_TEAM` to override the preset team.

The app record and internal group are already registered. For another Apple team, create an iOS app with the matching bundle ID and an internal group containing your App Store Connect user, with automatic distribution enabled. Complete any Apple agreements yourself and answer export compliance based on the app's actual use of encryption.

```sh
just testflight --check
just testflight
just testflight --upload
```

The default command creates a signed release archive under `build/testflight/<UTC build number>/`. `--upload` additionally sends it to App Store Connect with `testFlightInternalTestingOnly=true`, so it is limited to internal testers. Build numbers use UTC days since 2020, hour, and minute, fitting Apple’s four/two/two digit limits. Allow a minute between builds or use `--build-number` to provide a higher value. After Apple processes the upload, install through TestFlight using the Apple Account in your internal group. Builds expire after 90 days.

The release export uses `./build/godot-templates/ios.zip`, not whatever iOS template happens to be installed for the editor. `prepare-ios --require` runs first. `just testflight` downloads the release named in `tools/godot_templates.lock.json` when the zip is not already local, then requires its sha256 to match `ios.sha256`. A missing or mismatched pin fails the archive and the upload. It does not fall back to the official Godot template. `just testflight --check` passes the same `--require` and does not download or build, so it fails until a matching zip is already in `build/godot-templates`. See [godot-templates.md](godot-templates.md).

The iOS Rust library is built with debug info, `dsymutil` writes `libsalt_line_godot.framework.dSYM`, and the framework binary is then stripped. The archive's `dSYMs` folder gets that dSYM, and the upload sends symbols (`uploadSymbols`). The script checks the dSYM UUID against the stripped binary before upload. A mismatch fails the build.

On a Mac, Xcode manages signing and provisioning through its existing account. No credentials or signing keys are committed. These commands do not publish an App Store release. For quick device development, open the exported Xcode project and run on your connected iPhone. For frame-time profiling and the soak benchmark, see [profiling-ios.md](profiling-ios.md). GitHub Actions signing is the section below.

References: [Apple TestFlight](https://developer.apple.com/testflight/), [add internal testers](https://developer.apple.com/help/app-store-connect/test-a-beta-version/add-internal-testers).

Initial upload verified on October 25, 2026: build `2489.23.7`. Apple accepted the signed archive for internal TestFlight processing. That upload reported a missing dSYM for the Rust GDExtension. Build `2531.18.35` (commit `1481c6b`, 6 December 2026) also uploaded, still on the official iOS template, still without Rust symbols. The dSYM step above is what a later Mac upload has to confirm Apple actually stored.

On a Mac, after this change:

```sh
just testflight --check          # fails unless the pinned ios.zip is available
just ios-template                # optional: build the stripped ios.zip (Xcode, a long compile)
just testflight --upload         # archive, dSYM, upload
```

`just ios release` also runs `prepare-ios` before the release export. `just ios` (debug) does not.

## GitHub Actions

[`.github/workflows/testflight.yml`](../.github/workflows/testflight.yml) runs the same `tools/testflight.py` entry point as `just testflight`. Start it from the Actions tab (`workflow_dispatch`). A commit landing on a branch does not start it.

The job runs on a macOS runner and requests the `release` environment, which admits `main` and `v*` tags ([RELEASING.md](../RELEASING.md)). Choose one of those refs in the Run workflow form. If that environment has required reviewers, the run waits for approval before it can read the secrets.

| Input | Default | Effect |
|---|---|---|
| `upload` | off | On is `just testflight --upload` (internal TestFlight). Off is `just testflight` and stops after the signed archive. |
| `external` | off | With `upload`, this is `just testflight --upload --external`, so the build can be submitted for external beta review. |
| `build_number` | empty | Passed as `--build-number`. Empty uses the UTC default. |

One run at a time: a second dispatch waits, so two builds do not share a minute in the default build number.

Signing on the runner uses an Apple Distribution certificate in a temporary keychain and an App Store Connect API key. `xcodebuild` receives `-authenticationKeyPath`, `-authenticationKeyID`, `-authenticationKeyIssuerID`, and `-allowProvisioningUpdates`, which lets it create or download the App Store provisioning profile and upload the archive. The archive identity is Apple Distribution. The keychain, the `.p12`, and the `.p8` are removed at the end of the job (`if: always()`), including when a later step fails. Nothing in this path is committed.

A Mac that leaves `ASC_API_KEY_PATH`, `ASC_API_KEY_ID`, and `ASC_API_KEY_ISSUER_ID` unset still archives as Apple Development through the Xcode account. `just testflight` and `just testflight --upload` are that path. Set `IOS_CODE_SIGN_IDENTITY` to `Apple Development` or `Apple Distribution` only when you need to override the choice.

`prepare-ios --require` runs first, as on a Mac. The 4.8 bump set `ios.sha256` to null so the iOS template workflow can publish a new `ios.zip`. Until a lock change pins that zip, this workflow and `just testflight` both stop before the Rust build.

### Secrets

Add these five as **environment secrets** of `release` (repository Settings → Environments → `release` → Environment secrets, or `gh secret set NAME --env release`). They belong with the Developer ID and notary secrets. An organization secret this repository can read is also visible to the job; the environment gate still applies, so a ref the `release` environment does not admit never receives them.

The API key's team must be `9L45FNA7XM`. Its role must be **App Manager** or **Admin**, so `-allowProvisioningUpdates` can manage the profile. A Developer-role key, which is enough for notarization, cannot do that. One App Manager key can also be the notary key; store it again under the names below. This workflow reads `APPLE_ASC_*`, and does not read `APPLE_NOTARY_*`.

1. **Apple Distribution certificate.** On developer.apple.com, Certificates → + → Apple Distribution. Or in Xcode, Settings → Accounts → Manage Certificates → + → Apple Distribution. In Keychain Access, export that certificate and its private key as a password-protected `.p12`. Use Apple Distribution, which is the certificate that signs an App Store archive. The Developer ID Application certificate (`APPLE_DEVELOPER_ID_P12`) signs the macOS download, and an Apple Development certificate signs a phone plugged into the Mac.
2. **App Store Connect API key.** App Store Connect → Users and Access → Integrations → App Store Connect API → Team Keys → Generate. Download the `.p8` once. Copy the Key ID and the Issuer ID from that page.

| Secret | Value |
|---|---|
| `APPLE_DISTRIBUTION_P12` | `base64 < Distribution.p12` |
| `APPLE_DISTRIBUTION_P12_PASSWORD` | the `.p12` export password |
| `APPLE_ASC_API_KEY` | `base64 < AuthKey_KEYID.p8` |
| `APPLE_ASC_KEY_ID` | the key ID, 10 characters |
| `APPLE_ASC_ISSUER_ID` | the issuer ID, a UUID |

```sh
base64 < Distribution.p12 | gh secret set APPLE_DISTRIBUTION_P12 --env release
gh secret set APPLE_DISTRIBUTION_P12_PASSWORD --env release
base64 < AuthKey_KEYID.p8 | gh secret set APPLE_ASC_API_KEY --env release
gh secret set APPLE_ASC_KEY_ID --env release
gh secret set APPLE_ASC_ISSUER_ID --env release
```

Keep the `.p12` and `.p8` offline as well. A GitHub secret cannot be read back. Wrapped base64 is fine. The provisioning profile is created or downloaded by `-allowProvisioningUpdates`, so it is not a sixth secret, and the workflow has no Apple ID password.

## Public beta

Upload with `just testflight --upload --external`, or run the `testflight` workflow with `upload` and `external` both on, to allow external testing. The default upload remains internal-only. After Apple processing, add the build to the **Public Beta** external group and submit it for Beta App Review. External testers can install after approval.

Public invitation: https://testflight.apple.com/join/PgjfndD9
