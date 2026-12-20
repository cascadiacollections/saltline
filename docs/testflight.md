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

The default command creates a signed release archive under `build/testflight/<UTC build number>/`. `--upload` additionally sends it to App Store Connect with `testFlightInternalTestingOnly=true`, so it is limited to internal testers. With `ASC_API_KEY_PATH`, `ASC_API_KEY_ID`, and `ASC_API_KEY_ISSUER_ID` unset, that upload is `xcodebuild` `destination=upload` through the signed-in Xcode account. With those three set, the upload exports an IPA and sends it with `xcrun altool`, the same path GitHub Actions uses. Build numbers use UTC days since 2020, hour, and minute, fitting Apple’s four/two/two digit limits. Allow a minute between builds or use `--build-number` to provide a higher value. After Apple processes the upload, install through TestFlight using the Apple Account in your internal group. Builds expire after 90 days.

Tester notes live in [`ios/WhatToTest.en-US.txt`](../ios/WhatToTest.en-US.txt). The file must exist, be non-empty after stripping, and stay within Apple's 4000-character What to Test limit. `just testflight --check` validates that file along with the other local prerequisites, and does not contact Apple. A signed archive copies the notes next to the build output. After a successful `--upload` with the three App Store Connect API variables set, `tools/testflight.py` polls `/v1/builds` until the new build appears, then creates or updates the `en-US` `betaBuildLocalizations` `whatsNew` text. A Mac upload that leaves those variables unset, or a wait that ends before the build appears, still counts as a successful IPA upload: the script prints the notes and the path so they can be pasted into App Store Connect by hand. The API key and the JWT are not printed.

The release export uses `./build/godot-templates/ios.zip`, not whatever iOS template happens to be installed for the editor. `prepare-ios --require` runs first. `just testflight` downloads the release named in `tools/godot_templates.lock.json` when the zip is not already local, then requires its sha256 to match `ios.sha256`. A missing or mismatched pin fails the archive and the upload. It does not fall back to the official Godot template. `just testflight --check` passes the same `--require`, validates `ios/WhatToTest.en-US.txt`, and does not download or build, so it fails until a matching zip is already in `build/godot-templates`. See [godot-templates.md](godot-templates.md).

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

[`.github/workflows/testflight.yml`](../.github/workflows/testflight.yml) runs the same `tools/testflight.py` entry point as `just testflight`.

A push to `main` uploads an internal TestFlight build when it changes something that ships: game code, the Rust crates, Godot scenes and assets, `tools/godot_templates.lock.json`, and build config (`export_presets.cfg`, `project.godot`, `Justfile`, `Cargo.toml`, `rust-toolchain.toml`). A push does not start when every changed file is documentation (`**/*.md`, `docs/**`), GitHub Actions (`.github/**`), the marketing site (`site/**`), or a license file (`LICENSE`, `**/LICENSE`, `third_party/**LICENSE*`). A push that also changes the game still deploys. `workflow_dispatch` ignores that filter and keeps the inputs below.

The job runs on a macOS runner only when `github.ref` is `refs/heads/main` or a `refs/tags/v*` tag. It does not use the `release` environment. The five Apple secrets are organization secrets of `cascadiacollections`, the same names ShoutKit and Racer read, so one set covers all three. Dispatch the workflow from `main` or a `v*` tag. A ref outside that guard does not run the job.

On a push, if any of the five secrets is empty, the job prints a notice listing the missing `cascadiacollections` org secrets and exits 0, so `main` stays green until the secrets exist. A `workflow_dispatch` with `upload` on fails if any secret is missing. A manual archive with `upload` off fails too, because signing needs the same five.

| Input | Default | Effect |
|---|---|---|
| `upload` | off | A push uploads an internal build and ignores this input. On a manual run, on is `just testflight --upload`. Off stops after the signed archive. |
| `external` | off | With `upload`, this is `just testflight --upload --external`, so the build can be submitted for external beta review. A push leaves it off. |
| `build_number` | empty | Passed as `--build-number`. Empty uses the UTC default. A push uses the default. |

Concurrency is one run per ref (`testflight-${{ github.ref }}`, `cancel-in-progress: false`). A second run on the same ref waits, so two builds do not share a minute in the default build number.

Signing on the runner uses an Apple Distribution certificate in a temporary keychain and an App Store Connect API key. Xcode 26 treats automatic signing as development signing, so `CODE_SIGN_STYLE=Automatic` together with `CODE_SIGN_IDENTITY=Apple Distribution` fails before the archive is signed. `tools/testflight.py` asks the API for an App Store profile (`IOS_APP_STORE`) for `com.cascadiacollections.saltline` that contains that certificate. It lists that bundle id's profiles and leaves `include=` off the collection, because Apple drops the certificate link when the included resources are truncated. A profile whose link is missing is still installed when the embedded certificate serial matches, including Xcode's name `iOS Team Store Provisioning Profile: <bundle id>`. That Xcode profile's bytes are `profileContent` on the bundle-id list. `GET /v1/profiles/{id}` answers 404 for the same id, so the script does not download it that way. The script creates a profile only when none matches and installs it. A profile created in Certificates, Identifiers & Profiles is archived with `CODE_SIGN_STYLE=Manual`, and the export plist uses that profile (`signingStyle=manual`). A profile Xcode created (`IsXcodeManaged`) is rejected by manual signing, so the archive leaves `CODE_SIGN_IDENTITY` unset, keeps `CODE_SIGN_STYLE=Automatic`, and passes `-allowProvisioningUpdates`. The export plist stays automatic in that case. `-allowProvisioningUpdates` is also the Mac path, where the identity is Apple Development and Xcode is signed in.

Creating that profile needs an **Admin** team key. A Developer key can download a profile that already exists and cannot create a distribution profile. Apple then answers 403, "This request is forbidden for security reasons". Create the App Store profile once in Certificates, Identifiers & Profiles for `com.cascadiacollections.saltline` and this Apple Distribution certificate, or replace the API key with an Admin team key. An App Manager key can upload the build and cannot create the profile.

`xcodebuild -exportArchive` with `destination=upload` ignores that API key on a CI runner and asks for a signed-in Apple ID. The upload exports an IPA (`destination=export` in `ExportOptions.plist`, internal-only unless `external` is on) and sends it with `xcrun altool --upload-app --type ios --apiKey <id> --apiIssuer <issuer>`. `altool` reads `AuthKey_<id>.p8` from `~/.appstoreconnect/private_keys/` or `./private_keys/`. After `altool` succeeds, the same API key sets TestFlight What to Test from `ios/WhatToTest.en-US.txt`: the script waits for the build to appear in App Store Connect, then `PATCH`es an existing `en-US` localization or `POST`s one. If the build does not appear before the wait ends, the job still succeeds and the log names `ios/WhatToTest.en-US.txt` for a manual paste. The workflow also uploads a `what-to-test` artifact with that file, and with the copy written next to the archive. The keychain, the `.p12`, and the `.p8` are removed at the end of the job (`if: always()`), including when a later step fails. Nothing in this path is committed.

A Mac that leaves `ASC_API_KEY_PATH`, `ASC_API_KEY_ID`, and `ASC_API_KEY_ISSUER_ID` unset still archives as Apple Development through the Xcode account. `just testflight` and `just testflight --upload` are that path, and `--upload` keeps `destination=upload`. Set the three variables, with the Apple Distribution certificate in the keychain, to sign with the API key; `--upload` then exports an IPA and calls `altool`. Set `IOS_CODE_SIGN_IDENTITY` to `Apple Development` or `Apple Distribution` only when you need to override the choice. `Apple Distribution` also requires the API key, because the profile comes from App Store Connect.

`prepare-ios --require` runs first, as on a Mac, and uses the `ios.sha256` pin in `tools/godot_templates.lock.json`. The download is `gh release download` with `GH_TOKEN` set to the workflow token (`contents: read`). Without that token the runner is anonymous, and the shared IP rate limit fails the archive before it signs.

### Secrets

Add these five as **organization secrets** of `cascadiacollections` (org Settings → Secrets and variables → Actions, or `gh secret set NAME --org cascadiacollections`) and grant them to this repository. They are the same five ShoutKit and Racer use. They are not environment secrets of `release`. This workflow reads these names, and does not read `APPLE_NOTARY_*` or `APPLE_DEVELOPER_ID_*`.

The API key's team must be `9L45FNA7XM`. Uploading the build needs **App Manager** or **Admin**. Creating the App Store profile needs an **Admin** team key. A Developer-role key, which is enough for notarization, can download an existing profile and cannot create one. One Admin key can also be the notary key; store it again under the names below.

1. **Apple Distribution certificate.** On developer.apple.com, Certificates → + → Apple Distribution. Or in Xcode, Settings → Accounts → Manage Certificates → + → Apple Distribution. In Keychain Access, export that certificate and its private key as a password-protected `.p12`. Use Apple Distribution, which is the certificate that signs an App Store archive. The Developer ID Application certificate (`APPLE_DEVELOPER_ID_P12`) signs the macOS download, and an Apple Development certificate signs a phone plugged into the Mac.
2. **App Store Connect API key.** App Store Connect → Users and Access → Integrations → App Store Connect API → Team Keys → Generate. Download the `.p8` once. Copy the Key ID and the Issuer ID from that page. `APP_STORE_CONNECT_API_KEY_P8` accepts the `.p8` as PEM text, including the `BEGIN PRIVATE KEY` and `END PRIVATE KEY` lines, or base64 of that file.

| Secret | Value |
|---|---|
| `APP_STORE_CONNECT_API_KEY_ID` | the key ID, 10 characters |
| `APP_STORE_CONNECT_ISSUER_ID` | the issuer ID, a UUID |
| `APP_STORE_CONNECT_API_KEY_P8` | the AuthKey `.p8` as PEM text, or `base64 < AuthKey_KEYID.p8` |
| `APPLE_DISTRIBUTION_CERTIFICATE_P12_BASE64` | `base64 < Distribution.p12` |
| `APPLE_DISTRIBUTION_CERTIFICATE_PASSWORD` | the `.p12` export password |

```sh
gh secret set APP_STORE_CONNECT_API_KEY_ID --org cascadiacollections
gh secret set APP_STORE_CONNECT_ISSUER_ID --org cascadiacollections
base64 < AuthKey_KEYID.p8 | gh secret set APP_STORE_CONNECT_API_KEY_P8 --org cascadiacollections
base64 < Distribution.p12 | gh secret set APPLE_DISTRIBUTION_CERTIFICATE_P12_BASE64 --org cascadiacollections
gh secret set APPLE_DISTRIBUTION_CERTIFICATE_PASSWORD --org cascadiacollections
```

Keep the `.p12` and `.p8` offline as well. A GitHub secret cannot be read back. Wrapped base64 is fine. The App Store provisioning profile is not a sixth secret. The script downloads it with the API key, and creates it when that key is an Admin team key, matching the distribution certificate already imported. The workflow has no Apple ID password.

## Public beta

Upload with `just testflight --upload --external`, or run the `testflight` workflow by hand with `upload` and `external` both on, to allow external testing. A push to `main` uploads for internal testing only. The default upload remains internal-only. After Apple processing, add the build to the **Public Beta** external group and submit it for Beta App Review. External testers can install after approval.

Public invitation: https://testflight.apple.com/join/PgjfndD9
