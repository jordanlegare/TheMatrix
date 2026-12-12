# Android launcher artwork

The maintainer approved the original green radar-hub image: neon code rain, radial peer-network symbol and perspective grid. The checked-in `drawable-nodpi/thematrix_launcher_art.webp` is a 192 × 192 pixel WebP resized from the approved image, not a substitute illustration. Git blob: `6c09a7cf3345dba8e326ee25f037eb134f3269de`.

The manifest uses `@mipmap/ic_launcher` for both normal and round launcher icons. API 26+ uses an adaptive icon with a black background and inset artwork so Android can apply its launcher mask. A bitmap drawable is supplied as the unqualified fallback. The same main source set is automatically compiled by Android Gradle Plugin/AAPT2 for debug and release; no external image download or generation is required during the build. Launcher masks can crop the outer green frame. Monochrome themed-icon artwork is not supplied.

Local checks (see [mobile build instructions](mobile-sdk-local.md)):

- Build the app using `bash scripts/mobile/build-android.sh` (both variants when the signed-device build change is merged).
- With the SDK generated, run `gradle -p apps/android :processDebugResources :processReleaseResources`.
- On the disposable emulator, run `gradle -p apps/android :connectedDebugAndroidTest -Pandroid.testInstrumentationRunnerArguments.class=org.thematrix.app.LauncherIconTest`.
- Inspect the launcher, Recents, and Android Settings app info. Check a circular and rounded-square launcher mask. Install the signed release on a compatible physical device when available. Do not clear app data merely to refresh a launcher cache.

No native compilation or device display has been verified by the connector session.
