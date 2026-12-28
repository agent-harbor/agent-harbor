# Third-party code in the terminal app: sources, versions and licences

<!-- cspell:ignore bcprov bcpkix bcutil bcgit bouncycastle openpgp jdk18on -->

The terminal app (`app`) and its core (`core`) depend on the Android and
Kotlin toolchains and on the libraries below. This note records, for each
library the app ships, where it comes from, the version and hashes the build
pins (`gradle/verification-metadata.xml`), how those hashes were checked, and
its licence. A change of source, version or licence is a reviewed change.

## bcprov-jdk18on

- kind: Maven artifact
- used for: Ed25519 signing with the endpoint key kept as a sealed seed (`core/.../BcEd25519.kt`, specs/Voice-Apps.md § Pairing and signed requests, step 1), on every Android version, because the platform's own providers hold Ed25519 only from Android 13. Only the lightweight API is used (`Ed25519Signer`, `Ed25519PrivateKeyParameters`); the JCA provider is not registered.
- source: <https://repo1.maven.org/maven2/org/bouncycastle/bcprov-jdk18on/1.87/> (project: <https://github.com/bcgit/bc-java>)
- version: 1.87 (released 2026-11-11)
- checksum (jar): 12d2d3dd82a9ec15e92ec7c7943ee64f6097c6dc12c07e984f1693b77565b9aa
- checksum (pom): 5f47acac9808ce09227323c51fb0d2301b1a985bfb8fb8eefdfd3c0dd9825a0c
- checked: both hashes equal Maven Central's published `.sha256` and `.sha1`, and both files' PGP signatures verify against The Legion of the Bouncy Castle Inc.'s Maven signing key, fingerprint 7B121B76A7ED6CE6E60AD51784E913A8E3A748C0, fetched from keys.openpgp.org (2026-12-24).
- dependencies: none (the POM has no parent and no dependencies).
- license: MIT ("Bouncy Castle Licence")
- license-files: third-party-licences/LICENSE-bouncycastle.md (the text from the jar's `META-INF/LICENSE.md`)
- license-note: Copyright (c) 2000-2026 The Legion of the Bouncy Castle Inc. MIT is compatible with the app's AGPL-3.0-only. The notice ships in the APK's assets (`app/build.gradle.kts` adds `third-party-licences/`).

## Build-time only: Bouncy Castle 1.77

These run inside Gradle and are not in the APK. They are listed because the build verifies every Bouncy Castle artifact it downloads.

- kind: Maven artifacts on the build's own classpath, brought in by the Android Gradle plugin 8.7.3 (`com.android.tools.build:gradle` and its `builder` depend on bcpkix-jdk18on and bcprov-jdk18on; bcpkix-jdk18on depends on bcutil-jdk18on)
- source: <https://repo1.maven.org/maven2/org/bouncycastle/> (the Gradle Plugin Portal, which the build asks first, redirects these files to Maven Central)
- version: 1.77, for bcpkix-jdk18on, bcprov-jdk18on and bcutil-jdk18on
- checksums: in `gradle/verification-metadata.xml`, a jar and a POM each
- checked: every hash equals Maven Central's published `.sha256` and `.sha1`, the Plugin Portal serves the same bytes, and all six PGP signatures verify against the key named for 1.87 above
- license: MIT ("Bouncy Castle Licence"). No notice is needed in the APK, because none of this code ships in it.
