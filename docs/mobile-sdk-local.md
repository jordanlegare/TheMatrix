# Local mobile SDK installation and validation (M3)

For Kotlin and Swift examples, transfer operations and error handling, see the [SDK guide and API reference](sdk.md).

Mobile SDKs are built and validated on developer-owned machines, not GitHub Actions. GitHub runs the existing host Rust regression suite and host UniFFI binding test only. The local SDKs are not standalone installable phone applications; M5/M6 add the native app interfaces.

Install Python 3.9 or later for archive checks. Run from the repository root at the commit being validated. Install the tools below yourself; do not run the build as root or place credentials in the repository. Keep logs and generated artifacts local unless explicitly sharing evidence.

## Android — Linux x86_64

### Guided setup

Run from the repository root as the developer who will build the APK. Use Bash without sudo.

```bash
bash scripts/prerequisite-install.sh --check
bash scripts/prerequisite-install.sh
```

The first command reports missing tools without installing anything. A report with gaps exits 1. The interactive command checks each dependency before offering installation, manual setup, skip or quit. Choose **m** to work in another terminal or Android Studio. Return and press Enter to recheck. If a new PATH, KVM group membership or firmware change requires a fresh login, quit and rerun. APT and DNF packages and KVM access changes require separate approval. Other distributions can install system packages manually. Google licence prompts stay interactive.

The helper verifies downloaded Gradle, Rustup and Android CLI archives against pinned SHA-256 values. The optional local Temurin 17 download uses Adoptium release metadata. Existing SDK paths can be supplied via ANDROID_HOME. Set JAVA_HOME and GRADLE_HOME for custom locations. Gradle goes under ~/.local/opt when missing. Android Studio itself is optional. Use a disposable emulator because the connected tests install and remove packages.

### Build and run the debug APK

Disconnect phones and other emulators before installing. Run the following command with your disposable x86_64 AVD. It loads the saved environment if present, audits compilation prerequisites, generates the SDK bindings and both native libraries, and runs `gradle :assembleRelease` followed by `gradle :assembleDebug` from `apps/android`. The release is signed and exported before debug assembly begins. It then verifies and exports the APK before starting or reusing `thematrix-m3` and waiting up to five minutes for boot. If you skipped saving the environment, first apply the exports printed by setup. The launcher detects Gradle 8.10.2 from the configured `GRADLE_HOME`, PATH or the standard installation directories, resolves symlinks and exports the actual installation root as `GRADLE_HOME` for all child build processes. It prints the selected path before compilation.

```bash
bash scripts/mobile/build-android.sh
```

The launcher exports a non-debuggable signed APK to `~/Downloads/TheMatrix/TheMatrix-release.apk` for manual installation on a compatible Android 8.0+ ARM64 or x86_64 device. SDK Build Tools 35.0.0 align, sign and verify the APK. On first signing setup a persistent local PKCS12 signing key is created in `${XDG_CONFIG_HOME:-$HOME/.config}/thematrix/android-release-signing`. Keep an encrypted backup of the entire directory including its password file. Subsequent builds reuse the same key and refuse a certificate mismatch with the previous export. This is a local sideload build, not Play Store publication. Android will not update an installation signed by a different key, including a debug APK; do not uninstall or clear an existing protected profile to resolve a signing conflict. Both APKs share the application ID. The release is never automatically installed on a phone.

The launcher checks the debug APK's Rust and JNA libraries for both ABIs, copies it to `~/Downloads/TheMatrix/APK/TheMatrix-debug.apk`, verifies the copy, then installs and opens it on the emulator. Failed assembly or APK verification leaves any previous export in place. If emulator startup or installation fails after export, the new APK remains available. The emulator stays open. This is a debug build for local testing, not evidence of passing SDK or device tests.

- Use `--build-only` to build and export both APKs without starting or contacting an emulator. KVM, an AVD and emulator system images are not required for this mode.
- Use `--avd NAME` to select a different disposable emulator. See `emulator -list-avds` for names.
- Use `--update` to run `git pull --ff-only origin main` on a clean main checkout before building. The default builds the current checkout.
- Run `python3 scripts/mobile/test_android_build.py` for offline launcher tests with simulated tools.
- The internal arguments `aarch64-linux-android` and `x86_64-linux-android` still build individual native libraries.

Full validation is separate from APK assembly. With an already running disposable emulator, use the following commands to exercise SDK instrumentation, standalone AAR integration, app unit tests and app instrumentation. These gates remain required for native acceptance.

```bash
source "${XDG_CONFIG_HOME:-$HOME/.config}/thematrix/android-env.sh"
adb devices
# Use the emulator serial printed during setup. Disconnect other test devices.
bash scripts/mobile/validate-android-app.sh
```

A successful audit checks tools and emulator availability. The separate validation runs the actual builds and device tests. See [Android foreground app](#android-foreground-app-m5-partial) for APK installation and [identity protection](#android-identity-migration) before launching. Run `python3 scripts/mobile/test_prerequisites.py` as an ordinary Linux user to exercise installer prompts with temporary tools.

### Java and Kotlin JVM target

The Android app, SDK library (`:engine` when included by the app), and standalone AAR consumer all use JDK 17 and explicitly target JVM 17 for Java and Kotlin. This prevents Gradle's inconsistent JVM-target error (Java 1.8 versus Kotlin 17). Keep JVM target validation enabled; no Android minimum API change is required by this configuration. With the saved environment loaded and SDK bindings/native libraries generated, run the following targeted compile regression before the full native validation:

```bash
gradle -p apps/android :engine:compileDebugJavaWithJavac :engine:compileDebugKotlin :compileDebugJavaWithJavac :compileDebugKotlin
```

The full `bash scripts/mobile/validate-android-app.sh` also builds the SDK and the standalone consumer on the developer workstation.

### Manual setup

Install Rust (repository minimum 1.96), a JDK 17, the normal native build prerequisites (C/C++ compiler, make, Perl, pkg-config), unzip, Android Studio or Android command-line tools, and Gradle 8.10.2. Enable hardware virtualization/KVM for the emulator. Obtain tools from the [Android developer site](https://developer.android.com/studio) and [Gradle distribution site](https://gradle.org/releases/).

Set the actual local SDK directory; the example is the Android Studio default on Linux:

```bash
export ANDROID_HOME="$HOME/Android/Sdk"
export PATH="$ANDROID_HOME/cmdline-tools/latest/bin:$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$PATH"
sdkmanager --licenses
sdkmanager "platform-tools" "platforms;android-35" "build-tools;35.0.0" \
  "ndk;28.2.13676358" "emulator" "system-images;android-35;google_apis;x86_64"
avdmanager create avd -n thematrix-m3 -k "system-images;android-35;google_apis;x86_64"
emulator -avd thematrix-m3
```

After the emulator boots, use another terminal with the same environment. Select the intended emulator with `ANDROID_SERIAL` if more than one device is connected.

```bash
adb devices
adb shell getprop sys.boot_completed
bash scripts/mobile/validate-local.sh android
```

The command generates Swift/Kotlin source from the local Rust library, builds both Android ABIs at API 26, verifies ELF architecture and contract symbols, checks the AAR contents and Kotlin Engine class, and runs instrumentation twice on the emulator. The standalone consumer in `sdk/android/consumer` repeats the real worker tests against the release AAR with explicit AndroidX Annotation, JNA and coroutine dependencies. It has no generated source or SDK project dependency. The tested AAR is copied to a fresh `target/mobile/validated-android.*` directory after successful instrumentation. Gradle's intermediate AAR is not acceptance evidence by itself.

Import the resulting AAR in a local Android project; local file dependencies do not convey transitive metadata, so include `androidx.annotation:annotation:1.9.1`, JNA 5.17.0 (Android AAR) and kotlinx-coroutines-android 1.10.1. Android-mode UniFFI generates `androidx.annotation.RequiresApi` references; keep the annotation dependency on the SDK compile classpath rather than editing the generated Kotlin source. The app inherits the SDK's annotation dependency through its `:engine` project dependency. The SDK uses AGP 8.8.2 and compileSdk 35.

## iOS — Apple-silicon Mac only

### Guided iOS setup

On the Mac, run from the repository root as your normal user. The installer targets the same Xcode 16.4 and native arm64 host as the validator. Check [Apple’s supported macOS versions](https://developer.apple.com/support/xcode/) before changing your system. Intel Macs, Rosetta terminals and Linux hosts cannot run the iOS validation.

```bash
bash scripts/prerequisite-install-ios.sh --check
bash scripts/prerequisite-install-ios.sh
```

The audit exits 0 when its checks pass, 1 for incomplete setup or 2 for unsupported hosts and invalid arguments. The interactive run offers install/configure, manual setup, skip and quit. Return to Terminal after a manual installation and press Enter to check again. Rerun after quitting to resume discovery.

The installer can open Apple's download page and the selected Xcode for first launch. Handle Apple login, licence review and Xcode installation directly with Apple. Keep existing Xcode versions alongside 16.4. Set `DEVELOPER_DIR` before running for a nonstandard installation. The helper uses process-local selection and never runs `sudo xcode-select --switch`.

When needed, the installer offers Homebrew packages, a checksum-verified Rustup installer or native stable toolchain, both iOS Rust targets and an iOS 18 runtime. It prefers a valid `IOS_SIMULATOR_UDID`, then a booted iPhone, then an available iPhone. It can create and boot a simulator with approval. Use a disposable simulator. You can save the settings to a separate file and optionally load it in future Bash or zsh sessions. Automatic loading affects other Xcode projects in those shells.

If you saved the environment, run the following in the current terminal. Otherwise use the exports printed by the installer first.

```bash
source "${XDG_CONFIG_HOME:-$HOME/.config}/thematrix/ios-env.sh"
bash scripts/mobile/validate-local.sh ios
```

A successful validation produces `target/mobile/validated-ios.*/TheMatrixEngine-iOS.tar.gz` and checksums. This is a Swift SDK with an XCFramework. The installer does not handle signing certificates, provisioning profiles or IPA production. Run `python3 scripts/mobile/test_ios_prerequisites.py` for simulated installer regressions. These do not replace local Xcode validation.

### Manual iOS setup

Apple's Xcode and iOS Simulator are required; an ordinary Linux or Windows computer cannot complete this gate. Use a developer-owned Apple-silicon Mac. Install Rust and Xcode 16.4 with the iOS 18 simulator runtime, finish Xcode first-launch setup and accept its license. Use the installed Xcode path (adjust if different). See [Xcode downloads](https://developer.apple.com/download/all/).

```bash
export DEVELOPER_DIR=/Applications/Xcode_16.4.app/Contents/Developer
xcodebuild -version
xcrun simctl list devices available
export IOS_SIMULATOR_UDID="REPLACE_WITH_LOCAL_IPHONE_SIMULATOR_UDID"
bash scripts/mobile/validate-local.sh ios
```

The command generates bindings from the local macOS library, builds device and simulator arm64 Rust libraries with the iOS 15 deployment target, verifies architecture and symbols, creates the XCFramework and runs the Swift XCTest lifecycle suite. The package check requires distinct iOS device and simulator entries with the expected headers and module maps. It archives the Swift package in a fresh `target/mobile/validated-ios.*` directory only after successful tests. Add the generated package in Xcode using a local Swift package dependency (extract the archive first). No signing or distribution is performed.

## SDK lifecycle contract v2

Regenerate the Swift or Kotlin wrapper and ship it with its matching native libraries. Check `engineApiVersion() == 2` and `networkApiVersion() == 1` before constructing a handle. In Kotlin, compare with `2u` and `1u`. The SDK contract version is independent of the application version and transfer formats. Bindings generated against v1 must be replaced. The Android app now performs the [identity migration](#android-identity-migration). Provider formats are unchanged.

- Construct off the UI thread with a nonzero port and two dedicated, absolute, disjoint directories under app-private storage. Construction can create directories and persistent empty lock files. Never supply user-selected directories or untrusted paths. The SDK rejects final symlinks and parent traversal. It relies on the platform to secure parent directories against replacement. Locks coordinate participating SDK instances, so keep desktop profiles separate. Use the same paths on restart.
- Up to four SDK runtimes can coexist per process. Each owns two asynchronous worker threads, up to four blocking threads and eight queued commands. A suspended handle retains its runtime and storage locks. `Busy` indicates capacity or a lock conflict. Wait for a release before retrying. `StorageUnavailable` covers filesystem failures.
- Await `resume()` before showing the local peer. Required TCP and QUIC listener registration and startup must succeed. External reachability needs independent confirmation. The mobile profile retains signed discovery, cached trust, relay client behavior and verified storage. Android device sessions start public IPv4 discovery and UPnP in the background. Relay serving is opt-in and independent of Android Kademlia promotion. iOS and loopback workers skip these probes and stay Kademlia clients.

  To check Android on a physical phone, select a free port such as 43210, join a test room over Wi-Fi with UPnP IGD enabled and inspect the router for TCP and UDP mappings to the phone. Check a second client's signed announcement for the phone's peer ID and selected port. Test TCP and QUIC separately from outside the LAN. Check the Kademlia promotion log on bootstrap connection, accepted relay reservation, public AutoNAT result or the five-minute fallback. Quit normally and check that app-created mappings disappear and pre-existing rules survive. Repeat with UPnP disabled and on cellular. Check that private AutoNAT results retire unverified candidates and accepted relay circuits still work.
- Read `status()`, then await `waitForChange(revision)` with the last revision. Consume the returned snapshot and pass its revision to the next call. Up to eight pending waits share one latest-value stream. Revisions can skip. Cancel the wait when the screen disappears. No callbacks or polling loop are required. Stop watching at `Closed` or `ShutdownFailed`, which return immediately. `Failed` indicates startup, worker or suspension failure. Surface a generic error and use an explicit retry after resolving the cause.
- A cancelled queued resume can be skipped. An already executing command runs to completion. Reconcile through status and await `suspend()` when backgrounded. A cancelled suspension still requests cleanup. `shutdown()` bypasses the command queue, finishes active work, rejects queued commands and waits for runtime disposal and storage release. Concurrent and repeated shutdown calls share the terminal result. Dispose the Kotlin handle with `close()` afterwards. Last-reference disposal alone gives no completion guarantee.
- After resume, await `network()` to access [Network v1](sdk.md#network-v1). Reacquire it after each suspension. The lifecycle smoke tests alone do not verify transfers, process-kill recovery or device handoff.

## Evidence and repeatability

Each local SDK run checks the target Cargo graph, compares defined native exports with the generated C header, and writes `SHA256SUMS` beside the successful artifact. Verify with `sha256sum -c SHA256SUMS` on Linux or `shasum -a 256 -c SHA256SUMS` on macOS. Keep the artifact and its checksum together. Checksums detect accidental changes and provide no signing guarantee.

The validation command regenerates only the SDK build outputs under `target/mobile` (bindings, JNI libraries, iOS package and headers); it does not touch user engine data. Do not run two validations concurrently in the same checkout. Native test reports, architecture checks and command output remain local; preserve the exact Git commit, host OS/architecture, Rust and platform tool versions, commands, pass/fail output and artifact path/checksum in the migration tracker or PR. Do not mark M3 complete until both local native smoke tests pass. Physical-device interoperability and full transfer tests are later gates.

## Android foreground app (M5, partial)

Use the Linux prerequisites and an isolated x86-64 emulator above. The app uses the SDK project directly. The local command regenerates bindings and native libraries, runs the SDK checks, then builds and exercises the debug app. It checks for both Rust and JNA in both ABI directories and prints the APK checksum. Use a disposable emulator because connected instrumentation installs and removes test packages.

```bash
bash scripts/mobile/validate-android-app.sh
# After validation, install the debug build on the selected test device.
gradle -p apps/android :installDebug
```

Launch **TheMatrix**. Choose Matrix sign-in or **Start offline P2P**. The app uses the Rust offline engine with port 4001, relay serving disabled and private data and download directories inside Android's no-backup area. A fresh install has no Matrix room or cached contacts. The displayed peer suffix identifies the local worker for comparison. It does not establish listener readiness, connectivity or successful peer exchange. Offline start does not request credentials. Startup protects the two device identities using the Keystore adapter described below.

### Returning from a call

Calls that background the Activity stop foreground networking. Return to TheMatrix, unlock if prompted and let shutdown finish. If automatic reconnect is off, use **Resume interrupted room** while the process still holds the previous connection. After process replacement use **Restore saved Matrix session** on the original homeserver, then **Last room**. Keep app storage and the original Android Keystore entry.

If Matrix cannot verify the saved encrypted room, the picker stays signed in. Once connectivity returns, tap **Refresh rooms and invitations** and open the joined room again. A listed invitation still needs explicit acceptance. If membership was actually withdrawn, contact the room administrator. For unconfirmed worker shutdown, force stop the app through Android settings and reopen it without clearing storage.

**Stop networking** and Activity `onStop` request shutdown. A document picker has a two-minute grace period before shutdown. The process-level session waits for Rust shutdown before releasing the binding and permitting another start. Rotation or leaving the app can therefore require another tap. An unconfirmed shutdown blocks restart until process replacement. Android may kill the process without a final callback. No foreground service, wake lock or background transfer is requested.

For manual verification, compare the peer suffix after rotation, backgrounding and a process restart. Check that the app never starts automatically. Use TalkBack and large text to check the controls, live status and scroll order. Record device model, Android version, ABI, commit, APK checksum and outcomes. Exclude private paths and full peer IDs. The debug build uses the SDK's API 35 baseline. Review [Play target requirements](https://developer.android.com/google/play/requirements/target-sdk) before distribution. See also [Activity lifecycle](https://developer.android.com/guide/components/activities/activity-lifecycle) and [Compose setup](https://developer.android.com/develop/ui/compose/setup).

### Inspect a foreground worker

After starting, **Files** reads a Network v1 snapshot and up to 64 transfer IDs. **Reload inventory** reads local state. **Request peer refresh** asks Rust to refresh the inventory and returns to page one. Replies can arrive later. Reload after peers respond. A new profile can have zero entries until Matrix room peers announce themselves; explicit offline start uses only cached membership.

On a trusted test profile, select a transfer to check its size, advertised provider count, local seeding and retained incoming progress. **Update status** rereads that selection. Only Rust's completion flag confirms success. No status can mean the worker has no retained row. Labels use shortened IDs and can collide. Pages are live, so changes can shift rows or leave an empty last page. Return to the previous page or refresh. A missing or ambiguous selection should show an unavailable message without revealing internal errors.

Test with TalkBack at large font size. Check the empty screen, page navigation with more than 64 offers, selection after withdrawal, and backgrounding during refresh. After restart verify that the old detail view is gone. Updates are foreground-only. Transfer commands require explicit user action. The app closes each Network handle after use. A request already accepted by Rust may finish after the UI stops waiting.

### Android routing, transfers and local blocks

Choose **Relay only** before starting to restrict room peer routes to circuits. Direct control connections to upstream relays remain possible. The default is direct-first. Change routing live from **Settings → Network**. The app remembers an applied choice on subsequent launches. A relay route still needs a valid reservation. This switch never enables relay serving.

Android observes the [default network](https://developer.android.com/develop/connectivity/network-ops/reading-network-state) while running. After an unmetered handoff settles for two seconds on the inventory page, the app requests a refresh. A busy worker can skip that request. Metered links show a warning before downloading. This does not limit the engine's existing traffic or guarantee uninterrupted handoff.

With a trusted profile, open a transfer. **Find providers** requests discovery. Only providers in the current offer can be selected. The app checks routes for eight advertised providers at a time. Use **More providers** and **Previous providers** to browse the rest. **Found by provider discovery** means the advertised peer also appeared in the latest discovery results. A disconnected peer can still appear in these results. Confirm a download after comparing size, digest prefix and peer. Use **Update status** to read progress. Test cancellation and retry, then compare the completed file against its source. **Stop seeding** retains the local copy. Files stay in app-private storage. After successful discovery, verify that **Download** remains available for an authorized provider.

Open **Local transfers**. Choose **Active**, **Needs attention**, **Complete** or **Seeding**. Counts apply to the current page of up to 64 rows. A complete file can also be seeding. A restored seed without a receipt only counts toward All and Seeding. Check that **Refresh transfers** retains the filter and that **Next page** works even when no rows match.

For a failed, cancelled or unavailable item choose **Check retry options**. Check that a missing or ambiguous offer returns to the filtered page with an explanation. Restore the offer and confirm that the shortcut opens the latest digest and provider list without starting a download. Test **Back to local transfers** on the second page. With nine advertised peers, select the ninth, then change the offer or block that peer before confirmation. Verify the app refuses the stale request.

Withdraw the desktop offer while the phone has retained progress. Confirm that the row is still visible, and try cancelling if the download remains active. Verify that retry requires a fresh authorized offer. Repeat after completion and confirm **Stop seeding** works without the remote offer and preserves the downloaded file. Check **Next page** and **First page** with over 64 rows, screen reader labels, back navigation and background shutdown. After restarting, a restored seed can appear without download history.

Test **Block peer**, confirm the disconnection, and open **Blocked peers** to unblock even if the offer disappeared. Verify on restart. Local unblocking grants no room membership. Exercise mobile data and Wi-Fi transitions, check that no download starts automatically, and record actual relay routes and identity continuity. Use only authorized test peers.

### Android identity migration

**Use a disposable profile for validation.** Starting the Compose app upgrades both device identities. A protected profile requires a compatible build, its original app storage and its Android Keystore alias. Downgrading to a build that expects plaintext keys is unsupported. Roll back application logic only to a build retaining this storage reader. There is no plaintext export or downgrade command.

1. With the engine's profile locks held, the Android adapter uses a non-exportable [Android Keystore AES key](https://developer.android.com/reference/android/security/keystore/KeyGenParameterSpec) under `org.thematrix.identity.v1.<profile>`. It wraps a fresh 32-byte random profile key with AES-256-GCM, a provider-generated 12-byte IV, the alias as authenticated data and a 16-byte tag. It publishes `android-profile-v1.bin` without replacing an existing file, syncs the directory and decrypts the committed envelope.
2. The adapter supplies that profile key to Rust through UniFFI and clears its byte array in a finally block. Temporary copies may exist in the process or generated bindings. This protects storage at rest, without claiming protection against compromise of the running app, hardware backing or biometric gating.
3. Rust stores the existing libp2p protobuf and 96-byte ML-KEM/X25519 encoding together in `mobile-identity-v1.bin`. A random 12-byte nonce precedes AES-256-GCM ciphertext and tag. Authenticated data is `TheMatrix/mobile-identity/v1`. Fresh profiles generate both identities in memory. Migration needs both valid legacy files. Rust verifies the durable record and compares both original encodings before replacing the legacy paths with non-secret markers. Interrupted retirement resumes on the next unlock. Flash media may retain old blocks.
4. The unlocked pair stays in the engine until shutdown, including while suspended. The app shuts down on leaving the foreground. Matrix tokens, downloads, provider metadata and other stores are outside this protection. No new Matrix login, key deletion or logout operation is introduced. Never delete an alias to sign out. Uninstall, clearing app data or permanent key loss can make the identity and files addressed to it unrecoverable. Do not move or rename a profile. On failure preserve the files and alias, check device unlock and storage availability and retry with a compatible build.

Run `bash scripts/mobile/validate-android-app.sh` on the developer host. The SDK and standalone AAR consumer both run `IdentityStorageTest` with a disposable alias. The test creates a legacy profile, compares peer IDs across two opens, damages and removes the envelope, then deletes only its test alias. Verify on a test phone that process termination and restart preserve the peer and that a previously authorized encrypted transfer remains readable. Record the commit, tools, APK hash and results without recording keys, private paths or peer IDs.

### Matrix online workflow

Build and launch using `bash scripts/mobile/build-android.sh`. Use an existing Matrix account on an HTTPS homeserver supporting password login and encrypted rooms. Select **Connect to Matrix**, then create a private encrypted room or enter its room ID/alias, or accept an invitation. The worker must not start before Rust confirms the selected joined encrypted room and membership. Chat opens first. Files, People and Settings use the same engine. Foreground chat checks recent messages every eight seconds by default. Use Refresh for full membership and offer reconciliation. Invite a second test account, accept from the desktop/TUI, exchange encrypted messages in both directions, verify peer discovery and a desktop-originated file download, and verify a withdrawn member cannot continue connecting. Test wrong credentials, invalid room, cancellation, and background/restart. Disconnect keeps membership; restore uses the same homeserver and encrypted local session. Do not clear app data to repair login errors. Record exact build commit and local results without passwords, tokens, or private room IDs. Existing account signup, device verification/cross-signing, and full room administration are not provided in this increment.

### Cross-client file and room checks

1. Regenerate the SDK and run `bash scripts/mobile/validate-android-app.sh` locally. Test the same commit on a disposable emulator and a physical phone. Use two test accounts and confirm both devices have announced their signed keys.
2. Select a joined room or pending invitation in Iced or TUI, confirm Join and test an alias. With automatic invitation acceptance enabled, desktop may already have joined. Compare presence, membership and trust sorting. Export a participant list, review it on Android and invite into a separate test room only after checking the IDs. Check malformed input and duplicate entries.
3. In Android **Chat → +**, cancel the picker and the confirmation separately. Neither should publish. Share a multi-chunk document. Check a provider with unknown size, truncated reads, insufficient space, revocation, lost membership and picker timeout. Confirm no private staging files survive normal completion or the next startup. Sharing uses P2P only and needs space for the plaintext import and encrypted snapshot.
4. Download from a chosen provider in both desktop clients and compare the SHA-256 with the original. Reverse the direction and use Android **Files → Local transfers → Save to Downloads** (Android 10+) or **Save as…**. Test a tampered private copy and missing receipt. Neither may export bytes. If the destination provider creates an empty document before verification fails, discard it.
5. Exercise live relay-only and direct-first changes, a bad bootstrap address, block/unblock, cancellation, retry and stop seeding. Verify actual routes and that only upstream relay control can stay direct in relay-only mode.

Android currently pages the first 256 known rooms and members in groups of 40. Manual room and user ID entry remains available. Torrent intake and relay serving remain desktop functions. Android exports a summary without identifiers and uses P2P without Matrix media fallback for outbound shares. Test **Keep P2P and disconnect Matrix** with active seeds. The peer suffix must remain stable, relay serving must remain off and chat must disappear. Change routing in offline mode and confirm the same worker remains active. Inspect **Save diagnostics without identifiers** for counts only.

### Android keyboard checks

Run `bash scripts/mobile/validate-android-app.sh` on the disposable API 35 emulator with a software keyboard enabled. With a physical keyboard attached, check **Show virtual keyboard** in Android’s physical keyboard settings. The app respects system input settings. The instrumentation suite checks actual IME visibility on API 30+, including dismissing and tapping the still-focused username field again.

- Tap each field directly and check that the cursor stays visible above the keyboard in portrait and landscape. Use Next from homeserver to username to password. Go uses the same checks as Connect.
- In the room picker, Go submits an eligible ID or alias. In Chat, Send submits a nonblank message within the byte limit. Check that a failed send retains the draft.
- Search dismisses the keyboard while keeping the live member or file filter. Done on a Matrix user ID leaves invitation and authorization to the explicit controls.
- Go on a bootstrap address invokes Add bootstrap peer only when enabled. Verify the same behavior in online and offline mode.

### Android biometric unlock

The Android app uses AndroidX BiometricPrompt with BIOMETRIC_STRONG. Android selects the eligible sensor. The lock defaults on when strong biometrics are enrolled. Devices without supported hardware or enrollment can start manually before activation. Once enabled, cancellation, lockout or enrollment removal keeps the app locked. Restore enrollment in Android settings and retry. Changing the lock requires biometric confirmation. Security switches appear below the sign-in form and under Settings while connected.

The app checks foreground authorization before opening the existing profile. This is an application lock. It preserves the original Keystore envelope and does not change the wrapping key to require hardware authentication on each use. The app does not receive biometric templates. Recents screenshots are blocked. Rotation preserves the current visit. A system file picker has the existing two-minute grace period.

Connect successfully once on this version. The first run cannot distinguish an older saved form draft from a working connection. With **Reconnect after unlock** enabled, each biometric unlock can start one restore. The app remembers the last successful mode, HTTPS server, account-bound room hash and outbound routing choice. Offline mode restores offline. Relay serving stays off. A failed login leaves the good record intact. Quitting the room clears it. A normal disconnect keeps it. Turn off reconnect to return to the sign-in screen on future unlocks. An expired session, denied membership or lost connectivity requires manual action. There is no automatic fallback to another room or offline mode.

Run the ordinary instrumentation suite on a clean emulator without enrollment. On a second disposable profile with a strong face or fingerprint enrolled, verify cancellation leaves the profile unopened. Rotate during authentication, retry, start a session, background and return. Verify a single restore, wrong-server recovery, membership removal, explicit quit, offline routing, sensor lockout, enrollment removal and the reconnect toggle. Test both saved profiles and new installs without deleting the original profile.

### Android Keystore consent and Matrix sign-in

First Connect or Restore asks for app consent to protect this installation's identity and Matrix session. Cancelling starts no login and saves no consent. The existing wrapping key does not require biometric authentication. The prompt is an app explanation and choice, separate from Android device unlock. Explicit offline startup still uses the local protected identity. Never clear data or uninstall to troubleshoot a login failure.

The Android SDK initializes the platform certificate verifier before Matrix login. The first build needs access to the pinned upstream Maven archive on raw.githubusercontent.com. The verifier supplies a network security configuration for certificate revocation lists. Matrix URLs still require HTTPS and certificate verification. Rebuild the Rust libraries, Kotlin bindings and APK together.

1. Run `bash scripts/mobile/validate-android-app.sh` on the disposable emulator. The SDK and archive tests each open a temporary Keystore profile twice, initialize TLS and check missing-session rejection without sending credentials. The app test checks cancellation of both consent paths.
2. Run `bash scripts/mobile/build-android.sh` and install over the existing build with the same signing key. Try an existing password-enabled Matrix account on the correct HTTPS homeserver. Cancel and retry, approve, then confirm that encrypted room selection appears.
3. Disconnect and choose **Restore saved Matrix session** on the original server. Use Restore also if sign-in succeeded but initial synchronization failed. A saved session is never overwritten by a new password attempt. Check the reported failure stage for a wrong server, rejected credentials or network outage. Do not include credentials or private identifiers in reports.

### Diagnose debug APK packaging

Run `bash scripts/mobile/build-android.sh --build-only` to assemble and export without contacting a device. The launcher prints the location of a private Gradle stack trace under `target/mobile/assemble-debug.*.log`. Look for the deepest `Caused by:` entry if `:packageDebug` fails. Review logs for local paths before sharing excerpts.

The app packages Cargo's already stripped Rust libraries unchanged. The Android project sets a 4 GiB maximum Gradle heap and limits Gradle to two workers. If packaging reports `OutOfMemoryError: Java heap space`, check `$GRADLE_USER_HOME/gradle.properties` (normally `~/.gradle/gradle.properties`) for an `org.gradle.jvmargs` override. To test with the existing native outputs and sufficient available RAM, run `gradle -p apps/android -Dorg.gradle.jvmargs="-Xmx4g -Dfile.encoding=UTF-8" :assembleDebug --max-workers=1 --stacktrace --console=plain` from the repository root.

For other eligible packaging failures, the launcher prints disk and file size limits and retries assembly once with `--rerun-tasks --no-build-cache`. It stops immediately for detected Java heap, disk space, quota, file size or permission errors. Correct those conditions before retrying. Both packaged Rust libraries must match the verified SDK inputs before export. The launcher leaves existing exported APKs and device profiles alone on failure.

### Android first profile retry

Older builds attempted to publish the encrypted profile with a hard link, which [Android app policy prohibits](https://android.googlesource.com/platform/system/sepolicy/+/refs/heads/main/private/app_neverallows.te). This can fail before any homeserver request. Update in place with the same signing key and retry. Do not uninstall, clear storage, delete the alias or wipe the emulator.

The SDK moves the synced temporary file within the same private directory under the engine lease and a process lock. If only the Keystore alias exists it reuses that key. It refuses to recreate a missing envelope alongside a sealed Rust identity, replace an existing envelope, or regenerate a missing key for an existing envelope.

On a disposable emulator with native libraries built, run the following from the repository root.

```sh
gradle -p apps/android :engine:connectedDebugAndroidTest \
  -Pandroid.testInstrumentationRunnerArguments.class=org.thematrix.sdk.IdentityStorageTest,org.thematrix.sdk.EngineSmokeTest
```

Check first use, retry after alias creation, restart, tampering, missing files and key loss. For manual verification, open the updated app, choose **Start offline P2P**, then restart and verify the peer suffix is stable. Stop offline mode before Matrix sign-in.

### Chat and P2P verification

Rebuild the APK and bindings together with `bash scripts/mobile/build-android.sh`. Run `bash scripts/mobile/validate-android-app.sh` on the disposable AVD. The additive UniFFI `RefreshTimeline` action returns only the account, room, snapshot flag and recent messages. Merge those messages into the current view without replaying announcements or initiating transfers. The full Snapshot action remains available.

- Enter an encrypted room. Check the latest message, keyboard, multiline input, the send action, scrolling back and draft retention across the four bottom tabs. Drafts stay in memory only. People opens roster export and invitation review. Settings opens Session, Network and Downloads.
- Restart and verify the last joined room ranks first for the same account when listed. Check the submitted HTTPS server and username, routing, last accepted bootstrap address, member sort, transfer filter, chat refresh, compact layout and destination preference. Bootstrap entry is prefilled for explicit use. Never persist passwords, URI grants, unsent messages or automatic invitations. Rust retains the auto-download choice.
- With an authorized peer connected, repeat a transfer over direct and circuit routes. Test a fresh offer before inventory propagation and a delayed fallback request after reconnect. Verify a P2P manifest and authenticated peer chunks, no Matrix file payload to a connected requester, then verify disconnected recovery separately. A relay reservation alone does not establish a room peer connection.
- Open a completed transfer under Files. The default public export on Android 10+ streams a verified copy into Downloads/TheMatrix and publishes only after the complete write. Android 8–9 use the system picker. Compare the exported digest and private original. Test low space, cancellation, duplicate names and interrupted exports. Public copies are decrypted and remain after uninstall.

### Android system navigation checks

Run `bash scripts/mobile/validate-android-app.sh` locally on an unlocked emulator with three-button navigation enabled (Settings → System → Navigation mode, or the equivalent on the device). The Compose and UI Automator tests exercise actual system Back, Home and Recents input. Also repeat with gesture navigation and a physical device:

1. Sign into an encrypted room. Open Settings → Downloads → Files; press Back repeatedly. Expect Downloads, Settings, Chat, then Android's normal root-task behavior. The on-screen arrow follows the same page history. Open a local transfer/detail or dialog and confirm Back closes the inner destination first. With the keyboard open, the first Back should dismiss the keyboard.
2. Press Home, reopen TheMatrix from the launcher, press Recents and switch to another app. Confirm Android owns both actions and the task remains selectable. The existing background shutdown policy still stops networking and retains the protected profile; restore the saved session if necessary. No ongoing background transfer is promised.
3. Rotate while on a settings page; confirm the same page is restored without disconnecting solely for a configuration change. Record APK hash, Android version, three-button/gesture mode, and any SystemUI/ANR log if Home or Recents still fails. If those buttons also fail in Settings or another app, diagnose the emulator/SystemUI rather than adding app key interception.

These native gates are local-only; do not treat host CI as an emulator result.

### Release signing password EOF

If APK signing reports `Failed to read Key "thematrix" password ... end of file reached` immediately after creating the signing identity, keep the existing signing directory and rerun the corrected launcher. The PKCS12 store and key share one password; apksigner now reads the single-line password file once using `--ks-pass` and reuses it for the private key. Do not regenerate the certificate, add extra password lines, print the password or delete the profile. No Android data migration is required. Signing remains noninteractive and certificate/export verification stays enabled.

## Mobile discovery diagnostics

Rebuild the AAR and Swift package with their matching generated bindings. Both use the Rust [signed discovery policy](matrix-peer-discovery.md#route-publication-and-mobile-admission). No application-side Matrix announcement is needed.

- Kotlin uses `network.lastDiscoveryRouteCount()` and Swift uses `try network.lastDiscoveryRouteCount()`.
- A missing value means this worker has no confirmed publication. Zero means an admission without routes. Values 1–16 count routes in the last confirmed announcement. The count does not reveal IPs, imply reachability or track expiry. A failed send leaves the previous confirmed count intact.
- Obtain a fresh network after resume. A stopped network throws the existing stopped error.

For device acceptance, inspect decrypted discovery events in a disposable encrypted room from a second authorized device. Compare the signed peer ID and increasing sequence with the sending SDK's count. Start offline, connect without a direct candidate or accepted reservation, accept a relay, lose the last route, invite a user, then recover and quit. Check admission, a nonempty announcement, admission during loss and refresh, a recovered announcement and a withdrawal on orderly shutdown. Repeat with Android Wi-Fi/cellular handoff, iOS foreground resume, direct TCP/QUIC and relay-only operation. Check file-key exchange before route recovery, replay out of order and older-client behavior. Keep private event contents out of test reports.
