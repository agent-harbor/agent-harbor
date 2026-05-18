---
title: Desktop Audio Platform Backlog
status: Planned
last_updated: 2026-05-18
---

<!-- cspell:words AppKit CoreAudio CGEventTap hotplug WASAPI Win32 WinRT -->

# Desktop Audio Platform Backlog

## Scope

This tracks the remaining non-Linux work for M12i desktop audio entry. Linux
implementation details and measurements are tracked separately in
[Linux-Desktop-Audio-Entry.md](Linux-Desktop-Audio-Entry.md).

The implementation goal is the same on every desktop platform:

- Hold-to-talk is cheap when idle, starts capture on key-down, stops on key-up,
  and sends the WAV through `ah task --voice-prompt-file`.
- Always-on audio is opt-in, visible in tray/menu state, gated by the
  configurable `<leader>, please ...` phrase, and measured separately from the
  baseline resident process.
- Tier-1 does not carry ASR, domain correction, intent parsing, semantic-index
  data, TTS models, or large rolling audio buffers in the baseline hidden state.

## macOS Outstanding Work

- **Shortcut backend:** validate the existing `global-hotkey`/Carbon
  `RegisterEventHotKey` path for a distinct hold-to-talk shortcut, including
  reliable key-up/release semantics. If release is not available through the
  global-hotkey path, design a narrowly scoped fallback for the configured chord
  only; do not introduce broad key logging.
- **Permissions:** document and implement the macOS microphone-permission flow,
  including denied/revoked permission behavior and actionable tray/menu errors.
- **Capture backend:** validate CPAL/CoreAudio capture across default input
  devices, external microphones, sample formats, and device hotplug. Implement
  configured microphone-device selection before checking off M12i L9a.
- **Always-on:** replace the current fixed-window capture loop with the shared
  VAD/end-of-transmission boundary once available, and keep the leader phrase
  stripped by the shared `ah task` path.
- **Tray/menu state:** verify the additive audio overlay and privacy-visible
  listening/capturing/processing/transmitting states with the native macOS tray
  path.
- **Memory budget:** measure baseline, hold-to-talk idle, active capture, and
  always-on on Apple Silicon. Baseline must remain under the M12 Tier-1
  macOS/Linux resident budget when always-on is disabled.
- **Tests:** add automated or diagnostic coverage for duplicate shortcut
  rejection, key-down/key-up/cancel/error paths, microphone-denied behavior,
  empty/silent capture, CLI handoff failure, and tray-state transitions.

## Windows Outstanding Work

- **Shortcut backend:** implement and validate a Windows hold-to-talk shortcut
  path that can observe both press and release for the configured chord. If the
  existing global shortcut backend is press-only on Windows, use a narrowly
  scoped Win32 input strategy for the configured chord and document the security
  and permission tradeoffs.
- **Permissions:** document and implement Windows microphone access behavior,
  including denied/revoked permission states and clear tray/menu errors.
- **Capture backend:** validate CPAL/WASAPI capture across default input devices,
  external microphones, sample formats, and device hotplug. Implement configured
  microphone-device selection before checking off M12i L9a.
- **Always-on:** keep the feature disabled by default, use the shared leader
  phrase guard, and replace fixed-window capture with the shared
  VAD/end-of-transmission boundary once available.
- **Tray/menu state:** verify the additive tray audio overlay against the Windows
  notification-area implementation, including listening-enabled and active
  capture privacy states.
- **Memory budget:** measure baseline, hold-to-talk idle, active capture, and
  always-on on Windows. Baseline must remain under the M12 Tier-1 Windows
  resident budget when always-on is disabled; always-on deltas must be reported
  separately.
- **Tests:** add automated or diagnostic coverage for duplicate shortcut
  rejection, key-down/key-up/cancel/error paths, microphone-denied behavior,
  empty/silent capture, CLI handoff failure, and tray-state transitions.

## Shared Acceptance Gates

- No platform is complete until `ah-tier1` can prove the voice entry path reuses
  `ah task --voice-prompt-file` and does not duplicate transcription,
  correction, or intent parsing.
- No platform is complete until it has a no-device/no-permission test harness or
  diagnostic mode that can assert capture failure behavior without requiring
  manual microphone interaction.
- No platform is complete until the status file records current memory/CPU/FD
  measurements for baseline, hold-to-talk idle, and always-on enabled.
