---
title: Linux Desktop Audio Entry Research
status: Implemented-Linux-Initial
last_updated: 2026-05-19
---

<!-- cspell:words ALSA ashpd downmix CPAL PipeWire PulseAudio Wayland XDG -->

# Linux Desktop Audio Entry Research

## Summary

Agent Harbor should treat Linux desktop audio entry as two separate problems:

1. Global shortcut delivery, which is fragmented by X11 versus Wayland.
2. Microphone capture, which is fragmented by ALSA, PulseAudio, JACK, and
   PipeWire.

The implementation now uses:

- X11: the existing `global-hotkey` backend for coding, web chat, and
  hold-to-talk press/release events.
- Wayland: the XDG Desktop Portal
  `org.freedesktop.portal.GlobalShortcuts` interface through `ashpd`, including
  both `Activated` and `Deactivated` signals so hold-to-talk has a release
  event.
- Audio capture: the existing `ah-voice` CPAL recorder, upgraded to use the
  platform default input config, handle runtime sample formats, downmix to mono,
  and resample to 16 kHz.
- Task handoff: `ah-tier1` writes a WAV and invokes
  `ah task --voice-prompt-file`, so ASR, correction, intent parsing, and Manager
  Agent routing remain in the existing CLI path.

## Online Findings

- The XDG GlobalShortcuts portal exposes activation and deactivation signals,
  which is the right Wayland abstraction for hold-to-talk because a press-only
  shortcut is not enough.
  Source:
  <https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html>
- The XDG shortcuts specification defines triggers as modifiers such as `CTRL`,
  `ALT`, `SHIFT`, and `LOGO` plus a key identifier joined by `+`; the Tier-1
  Wayland backend converts `global-hotkey` syntax into that trigger syntax.
  Source: <https://specifications.freedesktop.org/shortcuts/latest>
- `global-hotkey` remains useful for X11, but public crate metadata documents
  Linux support as X11-only; it is not the long-term Wayland answer.
  Source: <https://libraries.io/cargo/global-hotkey>
- CPAL is a suitable cross-platform capture layer for hold-to-talk because it
  exposes runtime sample formats and default input stream configuration. On
  Linux it reaches ALSA by default, with JACK, PipeWire, or PulseAudio available
  optionally depending on build/features and host setup.
  Sources: <https://docs.rs/cpal/latest/cpal/> and
  <https://github.com/RustAudio/cpal>
- PipeWire is the modern Linux multimedia direction because it aims to cover
  low-latency capture/playback and compatibility use cases historically split
  across PulseAudio and JACK.
  Sources: <https://docs.pipewire.org/> and
  <https://pipewire.github.io/pipewire.org/>

## Implementation Notes

Hold-to-talk is intentionally minimal while idle:

- Tier-1 registers a third shortcut distinct from coding and web-chat shortcuts.
- Press starts capture; release stops capture.
- The resident process records and stores only WAV bytes.
- The resident process does not load Whisper, TTS, semantic index data, or intent
  parsing code for the hold-to-talk path.
- The WAV is sent to `ah task --voice-prompt-file`.

Always-on mode is opt-in and is allowed to increase Regime B memory:

- The listener uses the same recorder and `ah task --voice-prompt-file` handoff.
- Tier-1 passes `--voice-required-leader "Harbor, please"` by default.
- The CLI strips that phrase after transcription and rejects chunks that do not
  start with it, avoiding a separate Tier-1 ASR or parser.
- The leader token is configurable, so `Jarvis, please ...` and similar names
  are supported.

The Tier-1 audio footprint measurement now has explicit gates for the resident
baseline and hold-to-talk idle path:

- Baseline RSS must remain at or below 50 MiB on Linux/macOS and 120 MiB on
  Windows.
- Hold-to-talk idle must remain at or below +8 MiB RSS, +2 threads, +0 FDs, and
  1.0% CPU.
- Always-on RSS, thread, FD, and CPU deltas are still printed separately, but
  they are not part of the baseline/hold-to-talk gate because always-on is an
  opt-in Regime B mode.

## Linux Measurement

Command:

```sh
cargo run -p ah-tier1 -- --measure-audio-footprint-seconds 1
```

Environment:

- Linux TTY session.
- No active `DISPLAY`, `WAYLAND_DISPLAY`, or `XDG_CURRENT_DESKTOP`.
- No desktop portal session validated in this run.
- No microphone latency or real keyword-detection quality was measured here.
- Measurement completed after the new gates were enforced.

Results:

| Mode              |  RSS bytes | RSS delta | Threads | Thread delta | FDs | FD delta | CPU percent |
| ----------------- | ---------: | --------: | ------: | -----------: | --: | -------: | ----------: |
| Baseline          | 18,792,448 |         0 |       1 |            0 |   4 |        0 |         n/a |
| Hold-to-talk idle | 21,897,216 | 3,104,768 |       2 |            1 |   4 |        0 |      0.0000 |
| Always-on enabled | 24,338,432 | 5,545,984 |       4 |            3 |   4 |        0 |      2.0000 |

Interpretation:

- Hold-to-talk meets the intended shape: one idle control thread, no audio
  device open while idle, and no measurable idle CPU in this environment.
- Always-on has a meaningful Regime B CPU/thread/RSS cost, as expected, and
  should remain opt-in. In this no-desktop/no-mic run it did not retain extra
  file descriptors after initialization.
- The numbers above are not final product gates for desktop RSS because this
  measurement mode does not instantiate the Slint window or tray; it isolates
  the audio-entry wiring.

## Remaining Linux Validation

- Validate the XDG portal backend on KDE Plasma and GNOME sessions where the
  GlobalShortcuts portal is available.
- Validate fallback behavior on Wayland compositors without the portal.
- Validate CPAL capture against PipeWire, PulseAudio compatibility, raw ALSA,
  and JACK-enabled hosts.
