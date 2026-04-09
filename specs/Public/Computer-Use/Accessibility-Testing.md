<!-- cspell:words NVDA Orca VoiceOver SSIP speechd espeak Spiel speechLogger extensionPoints JAWS speakWithoutPauses libspeechd SSML speechdispatcherfactory -->

## Computer Use — Accessibility Testing with Screen Readers

### Overview

Beyond using accessibility APIs to _drive_ applications (the primary use case in [Computer-Use](Computer-Use.md)), Agent Harbor can also _test_ whether applications are accessible — by simulating the experience of a blind user and capturing what a screen reader would announce.

This is a distinct capability from structural accessibility tree inspection. The accessibility tree tells you what _data_ an application exposes; a screen reader test tells you what a blind user actually _experiences_ — including announcement ordering, verbosity, live region updates, focus management, and reading order.

### Goals

- **Capture screen reader speech as text**: Intercept what Orca (Linux), NVDA (Windows), or VoiceOver (macOS) would say, without producing audio. Deliver the text directly to the agent.
- **Screen reader navigation**: Expose high-level navigation commands (Tab, heading jump, landmark jump, form field navigation) as tool operations, simulating how a blind user explores an application.
- **Announcement stream**: Provide a continuous text stream of screen reader output between agent actions, capturing live region updates, status changes, and focus announcements.
- **Regression testing**: Enable assertions like "when I Tab to the Submit button, the screen reader announces 'Submit, button, Alt+S'" — catching accessibility regressions in CI.

### Non-Goals

- Testing Braille output (future work).
- Testing with multiple screen readers simultaneously.
- Modifying screen reader behavior or settings beyond what's needed for text capture.

### Architecture: Bypassing Audio

The fundamental challenge is that screen readers produce _audio_ output (speech synthesis). We need the _text_ that would be spoken, without actually synthesizing audio. Each platform offers different mechanisms:

#### Linux: Speech-Dispatcher Output Module

Orca speaks through [speech-dispatcher](https://github.com/brailcom/speechd), a daemon that routes text to speech synthesizers (espeak, Festival, Piper, etc.) via the SSIP protocol. The architecture is:

```
Orca → speech-dispatcher (SSIP) → output module (espeak/festival/...) → audio
```

**Production path**: A real speech-dispatcher output module that streams NDJSON over a Unix socket. This module is linked against `libspeechd_module` and writes structured utterance data preserving:

- The text content (what would be spoken)
- SSML markup (emphasis, pauses, pitch changes) — optional metadata
- Speech priority (message, text, notification, progress)
- Language and voice metadata

**Developer fallback only**: The generic shell-command module (`GenericExecuteSynth`) is allowed only as a developer debug fallback, not as the production capture path.

**Configuration**: Orca is configured to use our tap module as its output module, either exclusively (no audio) or alongside a real TTS engine.

```bash
# Run Orca with our custom speech output module
speech-dispatcher -m agent-harbor-tap
orca --replace --speech-system=speechdispatcherfactory
```

#### Windows: NVDA Extension Points

NVDA (Python-based, open source) has a well-documented extension point system for intercepting speech before it reaches the synthesizer.

**Production path**: The `speech.extensions.pre_speech` extension point receives speech sequences before they are sent to the TTS engine. This is the same mechanism used by the [Speech Logger add-on](https://github.com/opensourcesys/speechLogger).

The minimum supported NVDA version for Agent Harbor accessibility testing is **2025.3** or later. Older NVDA versions are unsupported for the production contract — no monkey-patching fallback is provided.

```python
# NVDA add-on: capture speech as text
from speech.extensions import pre_speech

def on_speech(speechSequence, **kwargs):
    text = extract_text(speechSequence)
    send_to_agent_harbor(text)  # Write to named pipe / socket

pre_speech.register(on_speech)
```

**No audio needed**: NVDA can be configured with a "no speech" synthesizer while still processing all accessibility events and generating speech sequences. The extension point fires regardless of whether audio is actually produced.

**Delivery**: The captured text is written to a named pipe (`\\.\pipe\agent-harbor-speech`) or a local TCP socket, which the Agent Harbor MCP server reads and delivers to the agent.

#### macOS: VoiceOver Custom Speech Provider

VoiceOver is less open than Orca or NVDA. The production capture mechanism depends on the macOS version.

**Production path (macOS 14.5+)**: A custom speech synthesis provider voice registered as a macOS speech synthesis provider. VoiceOver is configured to use this voice. The provider writes structured utterance data to a local IPC channel instead of producing audio. This is the cleanest approach and provides the richest metadata.

**Fallback path (older macOS)**: `NSAccessibilityAnnouncementRequestedNotification` as the capture mechanism:

```swift
NSWorkspace.shared.notificationCenter.addObserver(
    forName: NSAccessibility.announcementRequestedNotification, ...
)
```

This captures announcements without needing VoiceOver to actually produce audio, but may not capture all announcement types.

**Clipboard capture is development-only** and not part of the production contract.

**Audio tap + speech-to-text** is not used — the custom voice and notification approaches provide text directly without the latency and complexity of audio processing.

### Unified Speech Event Schema

All platform speech taps emit events conforming to this normalized schema:

```json
{
  "timestamp": "RFC3339 or monotonic timestamp",
  "text": "normalized spoken text",
  "kind": "focus|announcement|alert|status|other",
  "source": "orca|nvda|voiceover",
  "ssml": "optional",
  "metadata": {}
}
```

`text` is mandatory and is the only field used by portable assertions. `ssml` and richer metadata are optional and may be present only on platforms that expose them naturally.

### Concurrent Operation with Appium

Concurrent Appium automation and screen-reader capture is a **required contract**, not an open question. The system must support both running side by side without missed actions or corrupted speech capture. A dedicated integration test verifies this for each platform (see the milestones file for verification entries).

On Linux, AT-SPI supports multiple consumers, so Orca and Appium can coexist naturally. On Windows, NVDA's extension point mechanism captures speech independently of UI Automation. On macOS, VoiceOver capture operates independently of the Appium Mac2 driver's NSAccessibility usage.

### MCP Tools for Screen Reader Testing

These tools extend the existing [MCP tools](Computer-Use.md#mcp-tools) with screen reader-specific operations.

#### Speech Capture

| Tool                        | Parameters                             | Description                                                                                                                                  |
| --------------------------- | -------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| `desktop_sr_start`          | `reader?: string`                      | Start the screen reader (auto-detected by platform, or specify `orca`, `nvda`, `voiceover`). Configures text capture — no audio is produced. |
| `desktop_sr_stop`           | —                                      | Stop the screen reader and text capture.                                                                                                     |
| `desktop_sr_get_speech`     | `since?: timestamp`, `clear?: boolean` | Return all captured speech text since the last call (or since a timestamp). Optionally clear the buffer.                                     |
| `desktop_sr_last_utterance` | —                                      | Return the most recent screen reader announcement.                                                                                           |

#### Screen Reader Navigation

| Tool                       | Parameters        | Description                                                                                                                                                                            |
| -------------------------- | ----------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `desktop_sr_navigate`      | `command: string` | Execute a screen reader navigation command. Returns the announcement triggered by the navigation.                                                                                      |
|                            |                   | **Commands**: `next` (Tab), `previous` (Shift+Tab), `next_heading`, `next_landmark`, `next_form_field`, `next_link`, `next_button`, `next_list`, `read_line`, `read_all`, `where_am_i` |
| `desktop_sr_speak_element` | `path: string`    | Have the screen reader announce a specific element (as if the user navigated to it). Returns the announcement text.                                                                    |

#### Assertions

| Tool                       | Parameters                             | Description                                                                                                                                            |
| -------------------------- | -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `desktop_sr_assert_speech` | `expected: string`, `timeout?: number` | Wait for the screen reader to announce text matching the expected pattern. Fails if the timeout is reached. Used for accessibility regression testing. |

### Example: Testing a Form's Accessibility

```
# Start the screen reader in text-capture mode
Tool: desktop_sr_start

# Navigate to the form
Tool: desktop_sr_navigate
Parameters: { command: "next_form_field" }
→ Returns: "Email address, edit, required"

# Verify the first field is properly labeled
Tool: desktop_sr_assert_speech
Parameters: { expected: "Email*edit*required" }

# Type something and move to next field
Tool: desktop_type
Parameters: { text: "user@example.com" }

Tool: desktop_sr_navigate
Parameters: { command: "next_form_field" }
→ Returns: "Password, edit, required, protected"

# Navigate to the submit button
Tool: desktop_sr_navigate
Parameters: { command: "next_button" }
→ Returns: "Submit, button"

# Click it and check for error/success announcement
Tool: desktop_do_action
Parameters: { path: "<button path>", action: "click" }

Tool: desktop_sr_get_speech
Parameters: { clear: true }
→ Returns: "Form submitted successfully, alert"
# The "alert" suffix indicates it was announced as a live region update
```

### Example: Testing Reading Order

```
Tool: desktop_sr_start

# Read all elements sequentially
Tool: desktop_sr_navigate
Parameters: { command: "read_all" }
→ Returns full reading order:
  "My Application, frame
   Main menu, menu bar
   File, menu
   Edit, menu
   View, menu
   Navigation, toolbar
   URL Bar, edit, https://example.com
   Reload, button
   Welcome, heading level 1
   Hello, world.
   Sign In, button
   Cancel, button"

# Verify heading comes before content
Tool: desktop_sr_assert_speech
Parameters: { expected: "*heading*Hello*" }
```

### Integration with Agent Harbor CI

Screen reader tests can run in CI using Agent Harbor's isolated desktop sessions:

1. The nested Wayland compositor provides a display for Orca (Linux).
2. Orca runs with the production speech-dispatcher output module — no audio hardware needed.
3. The test script uses `desktop_sr_*` tools to navigate and assert.
4. Results are structured: each assertion produces a pass/fail with the expected vs. actual announcement text.

On Windows CI (with a managed executor image and NVDA 2025.3+), the same tests run with NVDA and the `pre_speech` extension point. On macOS (with a managed executor image), with VoiceOver and the custom speech synthesis provider voice (or notification fallback on older images).

### Relationship to Appium

Appium doesn't natively support screen reader testing — it uses the accessibility tree directly (bypassing the screen reader entirely). The screen reader testing layer runs _alongside_ Appium:

- **Appium**: Drives the application (launch, navigate, interact) via the accessibility tree.
- **Screen reader tap**: Captures what the screen reader would say during those interactions.

The agent uses both simultaneously — structural queries via Appium for reliable automation, and screen reader capture for accessibility verification. Concurrent operation is a required contract verified by dedicated integration tests on each platform.

### Resolved Questions

The following questions from earlier drafts have been resolved:

- **Orca module format**: A real speech-dispatcher output module (not the generic shell-command module) is the production path. See [Linux: Speech-Dispatcher Output Module](#linux-speech-dispatcher-output-module).
- **VoiceOver capture**: Custom speech synthesis provider voice on macOS 14.5+, notification fallback on older releases. Clipboard capture is development-only. See [macOS: VoiceOver Custom Speech Provider](#macos-voiceover-custom-speech-provider).
- **Screen reader versions**: NVDA minimum supported version is 2025.3. No monkey-patching fallback for older versions. See [Windows: NVDA Extension Points](#windows-nvda-extension-points).
- **Speech semantics**: Portable assertions use normalized `text` only. SSML and richer metadata are optional. See [Unified Speech Event Schema](#unified-speech-event-schema).
- **Concurrent operation**: Required contract — concurrent Appium and screen-reader capture must work without interference. See [Concurrent Operation with Appium](#concurrent-operation-with-appium).

### References

- [speech-dispatcher](https://github.com/brailcom/speechd) — Common high-level interface to speech synthesis (Linux)
- [Orca](https://orca.gnome.org/) — Linux screen reader (Python, AT-SPI)
- [NVDA](https://www.nvaccess.org/) — Windows screen reader (Python, open source)
- [NVDA Speech Logger](https://github.com/opensourcesys/speechLogger) — Add-on demonstrating speech capture via extension points
- [NVDA Developer Guide](https://download.nvaccess.org/documentation/developerGuide.html) — Extension points documentation
- [nvda-testing-driver](https://github.com/kastwey/nvda-testing-driver) — .NET library for automated NVDA testing
- [VoiceOver](https://support.apple.com/guide/voiceover/welcome/mac) — macOS built-in screen reader
- [AudioTee](https://stronglytyped.uk/articles/audiotee-capture-system-audio-output-macos) — macOS system audio capture
