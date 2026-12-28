# The Android terminal app

An always-on voice endpoint for an old Android phone
([specs/Phone-PWA.md → The Terminal App](../../specs/Phone-PWA.md#the-terminal-app-android)).

- `core/`: the terminal's decisions (the hub URL, the Device Owner's policy
  plan, the boot path, the audio watchdog, the heartbeat, pairing with a hub
  given by URL and the signature on its requests, the VAD, the rolling buffer
  and the excerpt behind a spotter interface), in plain Kotlin,
  with JVM unit tests: `nix develop -c gradle :core:test`.
- Third-party code the app ships, with its pinned hashes and licences:
  `THIRD-PARTY.md` (the hashes are enforced by `gradle/verification-metadata.xml`).
- `app/`: the Android layer that applies them: the Device Owner admin, the
  persistent Home activity in Lock Task, the boot receiver (it only launches
  Home) and the microphone foreground service. Build: `nix develop -c gradle
:app:assembleDebug`.

Gradle and the Android build tools need a lot of memory: run these builds on a
machine with room for them, not on a small workstation or a shared CI host.
