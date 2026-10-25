<!-- cspell:words screenpipe Recall's ukg Rewind's SSIM keyframes keyframe denylist VBS ScreenCaptureKit DXGI ddagrab pipewire wlr screencopy guiassert -->

# Screen Activity Archive

> **Status:** ☐ Proposed (2026-10-20). Only two layer-1 building blocks are
> implemented: change detection and pixel-only window detection over GuiAssert's
> vision verbs (`crates/ah-screen-activity`, GuiAssert-Substrate milestone GA4).
> Its requirements are `[status:proposed]` until the developer confirms them.
> Key custody, which this spec shares with the other sensitive stores, is in
> [Sensitive-Store-Key-Custody.md](Sensitive-Store-Key-Custody.md).

## Overview

A screen activity archive is a searchable record of what was on a screen:
which applications and windows were shown, the text they displayed, and
periodic images of them. Rewind (macOS) and Microsoft Recall (Windows) made
the idea familiar. Agent Harbor needs the same machinery for several reasons
of its own, so this spec defines it once, as layered building blocks, and
uses it for five cases:

1. **Agent-friendly screen reading.** Desktop automation already has to turn
   a screen into something an agent can read cheaply
   ([Computer-Use.md § Accessibility-First, Visual-Fallback](Computer-Use/Computer-Use.md#accessibility-first-visual-fallback)).
2. **Computer vision.** GuiAssert (the GuiAssert repository, Nim) already
   segments a recording into distinct visual states by SSIM
   (`video_analysis.nim`), detects windows and their text from pixels alone
   (`vision_windows.nim`), captures stills (`screen_capture.nim`) and runs
   OCR with word boxes (`ocr.nim`).
3. **Archives of agent desktop sessions.** Agents run desktop work in
   background sessions. Their users want a reviewable record of what each
   agent did, and future sessions benefit from it as context.
4. **Organization-mandated monitoring.** A team manager may be required to
   keep a full record of activity on company machines.
5. **Personal recall.** An end user may want a Rewind/Recall-like memory of
   their own screen, searched by a local agent.

The archive is a **sensitive data source** in the sense of
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md): a new source kind,
`screen-activity`, that a session either has or doesn't, under the same
grants, LLM governance, sandbox hiding, daemon authentication, read budgets,
step-up, masking and audit. This spec adds what is specific to screen
capture: the capture pipeline, the trust modes, the storage format and the
search over it.

## Implementation Status

| Component                                         | Status | Notes                                                                                                                            |
| ------------------------------------------------- | ------ | -------------------------------------------------------------------------------------------------------------------------------- |
| Screenshots, recording, OCR for agent sessions    | ⚠     | `ah desktop screenshot`, `ah desktop ocr`, session recording ([Computer-Use.md](Computer-Use/Computer-Use.md)); not an archive   |
| GuiAssert vision (segmentation, window detection) | 🚧     | Through the binding (GA4): `ChangeDetector`, `segment_states` and `detect_windows` in `crates/ah-screen-activity`; awaits review |
| Sealed-to-public-key write path                   | ☐      | Planned for history and `.ahr` recordings in SDS4; reused here                                                                   |
| Capture tool, archive store, search, trust modes  | ☐      | This spec                                                                                                                        |

## Authoritative Requirements

`[status:proposed]`: drafted from the developer's request of 2026-10-20 and
awaiting confirmation.

### SAA-AREQ1: Capture is off until its owner opts in, per trust mode

Nothing is captured until the person who owns the archive turns capture on
for that mode: the user for personal recall, the user or the launch for an
agent session's archive, the organization for monitoring. Observed: on a fresh
install no capture process runs and no archive file exists. Enabling one mode
does not enable another.

### SAA-AREQ2: Monitoring is never covert

When an archive is being captured for anyone other than the person at the
screen (organization monitoring), a persistent indicator the monitored person
can see says so, and the person can see the policy that governs it.
Observed: with monitoring on, the indicator is present on every display and
in the system tray or menu bar. Disabling it ends capture instead of hiding it.

### SAA-AREQ3: Text first, pixels second

The capture prefers structured content (the accessibility tree, window and
application metadata, URLs) and falls back to images plus OCR or computer
vision only where structured content is missing or insufficient, mirroring the
accessibility-first rule of desktop automation. Observed: an archive entry for
an accessible application carries its text and element structure without OCR.
OCR output appears only for windows that expose no usable text.

### SAA-AREQ4: The capture path cannot read the archive

The process that captures and writes the archive holds only a public key.
Reading the archive needs the private key, which the capture path never has.
Observed: a compromised capture process, or malware that takes over its
memory, can append to the archive but cannot decrypt anything already
written, including its own earlier output.

### SAA-AREQ5: Sensitive content is excluded before it is stored

Password fields, private-browsing windows, DRM-protected surfaces, the
applications and sites on a deny list, and any period the user paused are
never written to the archive, not even encrypted. Observed: a capture during
which a password is typed and a private window is open contains neither the
password nor any frame or text from the private window.

### SAA-AREQ6: The archive is a sensitive data source

Reads go through the daemon and obey every control of
[Sensitive-Data-Sources.md](Sensitive-Data-Sources.md) (SDS-AREQ1 to
SDS-AREQ8). Observed: an agent session without a `screen-activity` grant gets
nothing from it on any path, and a granted one gets masked, budgeted,
audited results.

### SAA-AREQ7: Search runs where the key is

Decryption and search happen only in a component that holds the read key:
the user's daemon after unlock, or a remote key holder that has proved its
identity (see the custody spec). Observed: an archive copied to another
machine, or hosted by a holder that never received the key, can be stored and
returned but not searched.

### SAA-AREQ8: Retention is bounded and enforced

Every archive has a retention limit, by age and by size, and deletes what
falls outside it. Organization archives follow the organization's retention
policy, and the user can see it. Observed: entries older than the limit are
gone from disk after the next sweep, including their images and index rows.

### SAA-AREQ9: The archive cannot launder Agent Harbor content past its controls

Agent Harbor's own windows (the Electron GUI, the WebUI in any browser tab
served by the daemon, the TUI's terminal window) display content that is
itself a sensitive data source, governed by read budgets and masking. By
default the archive excludes those windows, exactly like a password field. A
user who opts to archive them gets entries that carry the sensitivity of the
source they came from: they are readable only by principals that could read
that source, and they are charged to that source's budget. Observed: with
default settings, a capture of the WebUI showing a chat transcript contains no
text or pixels of the transcript. With the opt-in, an agent session that holds
a `screen-activity` grant but no `llm-chat-history` grant cannot find the
transcript through the archive.

## Design

### Layers

```text
 4. Search          FTS over captured text, optional embeddings, time/app filters
 3. Secure storage  append-only sealed chunks, index, retention, key custody
 2. Capture tool    a daemon-managed recorder for a desktop: the user's or an agent's
 1. Building blocks screenshots, video, accessibility snapshots, OCR, CV segmentation
```

Each layer is usable on its own. Desktop automation uses layer 1 alone.
Agent-session archives use layers 1 to 3 and expose layer 4 to later
sessions. Personal recall and organization monitoring use all four.

### Layer 1: capture building blocks

These extend what `ah desktop` already has
([Computer-Use.md § Convenience Subcommands](Computer-Use/Computer-Use.md#convenience-subcommands)):

- **Accessibility snapshot:** the focused window's accessibility tree
  (AT-SPI, UI Automation, NSAccessibility) reduced to visible text, roles and
  bounds, plus application id, window title and, for browsers, the URL.
- **Stills and video:** the existing per-platform backends (ScreenCaptureKit
  or `avfoundation` on macOS, Desktop Duplication / `ddagrab` on Windows,
  `wlr-screencopy` / PipeWire on Linux).
- **Change detection:** frame-to-frame similarity (SSIM, as in GuiAssert's
  `video_analysis.nim`) decides when the screen has changed enough to record a
  new state. An unchanged screen produces no new entry. A frame is compared
  with the last keyframe through GuiAssert's `vision-compare --tiles 4x4`, and
  is a new state when `1 - SSIM` of its most-changed tile exceeds the threshold
  (default 0.1, provisional until SDS14 measures capture cost); a recording is
  split by `vision-segment` under the same threshold.
- **Vision fallback:** OCR with word boxes, and pixel-only window detection
  (GuiAssert's `vision_windows.nim`) for surfaces with no accessibility data
  (remote desktops, games, canvas apps, recorded video).

GuiAssert is Nim and Agent Harbor is Rust. Agent Harbor calls GuiAssert as a
separate program over its fixed JSON contract (one process per verb, or the
`guiassert serve` daemon); the vision verbs this archive needs are mapped in
[Computer-Use/GuiAssert-Substrate.md](Computer-Use/GuiAssert-Substrate.md).

### Layer 2: the capture tool

A capture session belongs to the daemon and records one desktop: the user's
console session, or an agent's isolated desktop session
([Computer-Use.md § Isolated Agent Desktop Sessions](Computer-Use/Computer-Use.md#isolated-agent-desktop-sessions)).
For each change it writes an **entry**:

- time, application id, window title, URL when known, display;
- extracted text (from accessibility, or OCR when needed) with element
  bounds;
- a keyframe image when the change is visual, or a diff against the last
  keyframe when that is smaller;
- for agent sessions: the session id, and the agent action that preceded the
  change (from the automation log), so a reviewer can see cause and effect.

Exclusions are applied **before** an entry is formed (SAA-AREQ5): secure text
fields (the accessibility role, and the OS secure-input state on macOS),
private and incognito windows, surfaces the OS marks as protected (DRM, or
windows that opt out of capture), the deny list, pause, and Agent Harbor's
own windows (SAA-AREQ9; identified by process code identity and, for the
WebUI, by the daemon's origin in the browser's URL). An excluded
region is blacked out in the image and dropped from the text, and the entry
records only that an exclusion happened.

Sampling adapts to activity: entries are written on change, not at a fixed
rate, with a ceiling on frequency and a keyframe at least every N minutes of
activity so a diff chain never grows without bound.

### Trust modes

| Mode            | Who enables it            | Who holds the read key                       | Visible to the person at the screen         |
| --------------- | ------------------------- | -------------------------------------------- | ------------------------------------------- |
| `personal`      | The user                  | The user (their vault)                       | Their own setting; indicator optional       |
| `agent-session` | The user or the launch    | The user who launched the agent              | Shown in the session's task view            |
| `org-monitored` | The organization's policy | The organization (org key), never the vendor | Mandatory, persistent indicator (SAA-AREQ2) |

Each mode is a separate archive with its own key. An organization archive is
encrypted to an organization key that the organization's administrators hold.
Its policy (what is captured, retention, who may search) is part of the
organization's configuration and is shown to the monitored user. A user's
personal archive on the same machine is not readable by the organization, and
the organization's archive is not readable by the user. Legal requirements for
monitoring (notice, consent, works councils, data-protection law) differ by
jurisdiction. The product makes monitoring visible and policy-bound; whether
it is lawful in a given place is the deploying organization's responsibility,
and the setup flow says so.

### Layer 3: storage

The archive reuses the write-only path planned for history and recordings in
[Encrypted-Chat-History-Database.md § Lockable history key](Encrypted-Chat-History-Database.md#lockable-history-key):

- Each archive has an X25519 key pair. The **public key** is given to the
  capture tool. The **private key** is held as described in
  [Sensitive-Store-Key-Custody.md](Sensitive-Store-Key-Custody.md).
- The capture tool groups entries into **chunks** (a few minutes of activity).
  Each chunk gets a fresh data key, is compressed (zstd for text, a video or
  image codec for keyframes), sealed with the data key (XChaCha20-Poly1305 with
  the vault's key commitment), and the data key is sealed to the archive
  public key (ephemeral X25519, HKDF, AEAD, as `ah-vault-crypto::wrap`).
- Chunks are append-only files with a small plaintext header: format version,
  archive id, time range, chunk sequence number and a hash of the previous
  chunk, so deletion or reordering is detectable. Nothing else is in
  plaintext.
- An **index** (time, application, window, text) is built only where the
  private key is: the daemon ingests sealed chunks after unlock into a
  page-encrypted SQLite database with FTS5, as `history.sqlite` does
  (SDS3). Until then the chunks sit sealed in a spool, exactly like history
  written while locked.
- **Retention** deletes whole chunks by age and size, then removes their index
  rows. Organization archives take their limits from organization policy.

Residual leakage, accepted: chunk sizes and times reveal how much activity
there was and when, not what it was.

### Layer 4: search

- Full-text search over captured text with FTS5 (words and substrings),
  filtered by time range, application, window title, URL and, for agent
  archives, session.
- Optional semantic search through [Semantic-Index.md](Semantic-Index.md),
  computed where the key is. Embeddings are as sensitive as the text, so
  they are stored inside the encrypted index, never alongside the sealed
  chunks.
- Results are entries: time, application, window, matching text snippet and
  a thumbnail of the nearest keyframe. Opening an entry reconstructs the
  frame from its keyframe and diffs.
- Agents use the delivery surfaces of
  [Sensitive-Data-Sources.md § Delivery to agents](Sensitive-Data-Sources.md#delivery-to-agents):
  `ah history search --source screen-activity` and the MCP tools, with grants,
  budgets, masking and audit. Images are returned only when the grant allows
  them, since an image cannot be masked as reliably as text.

### Importing existing archives

| Tool       | Format                                                                                                                                                                                                                                                                                                                                                                     | Plan                                                                                                                                                     |
| ---------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| screenpipe | Open source (MIT). SQLite (`~/.screenpipe/db.sqlite`) with frames, OCR text, transcripts and FTS; MP4 media under `~/.screenpipe/data/` ([docs](https://docs.screenpi.pe/architecture))                                                                                                                                                                                    | Optional importer. The schema should be read from the source at a pinned version, since published descriptions differ.                                   |
| Recall     | Originally an unencrypted SQLite database (`ukg.db`) plus JPEG snapshots. Since the 2024 redesign, data is encrypted inside a VBS enclave with keys bound to Windows Hello ESS, and only the enclave releases it after authorization ([Microsoft, 2024-09-27](https://blogs.windows.com/windowsexperience/2024/09/27/update-on-recall-security-and-privacy-architecture/)) | No supported import path. Out of scope.                                                                                                                  |
| Rewind     | Undocumented. Screen and audio capture was turned off on 2025-12-19 after the Meta acquisition of Limitless ([9to5Mac](https://9to5mac.com/2025/12/05/rewind-limitless-meta-acquisition/))                                                                                                                                                                                 | Out of scope. An existing local store may still be readable on an unwiped Mac, but the format is unverified and undocumented, so no importer is planned. |

Using either commercial tool directly as Agent Harbor's archive is not viable:
Recall's data is reachable only through the enclave and its own UI, and
Rewind's capture no longer runs.

## Open Questions

- **GuiAssert integration.** Decided: a subprocess over GuiAssert's contract,
  with `guiassert serve` for latency and a Nix-pinned binary for packaging
  ([Computer-Use/GuiAssert-Substrate.md](Computer-Use/GuiAssert-Substrate.md)).
  What remains open is the archive's own capture cost (below).
- **Capture cost.** CPU, GPU, battery and disk per hour for the
  accessibility-first pipeline versus continuous video. To be measured before
  any default is chosen (milestone SDS14).
- **Images and masking.** Text is masked before it leaves the daemon
  (SDS-AREQ7). Images can carry the same secrets. Options: return images only
  under a step-up grant, or redact OCR-detected secrets in the image.
- **Organization archives and personal data.** Should an organization archive
  exclude the user's personal trust-mode windows (a personal browser profile),
  and who decides?
- **Agent-session archive by default.** Should agent desktop sessions be
  archived by default (they are not the user's own screen), with the archive
  encrypted to the launching user?
- **Audio.** Rewind and screenpipe also record audio. Out of scope here
  unless the developer wants it.

## Key Integration Tests

- A capture of a scripted desktop session in an agent desktop produces entries
  whose text comes from the accessibility tree for an accessible app, and from
  OCR only for an inaccessible one.
- A password typed into a secure field, a private browser window and a
  deny-listed app appear in no chunk, as text or pixels (scan of decrypted
  chunks, with a negative control that captures the same screen without
  exclusions).
- The capture process, given only the public key, cannot decrypt a chunk it
  wrote (falsifying mutation: giving it the private key makes the test fail).
- Deleting or reordering a chunk is detected on ingest.
- Retention removes chunks and index rows past the limit.
- A capture of the GUI and of the WebUI showing a fixture transcript contains
  none of it by default; with the opt-in, a session granted only
  `screen-activity` cannot retrieve the transcript text (SAA-AREQ9).
- Organization mode: the indicator is present on every display while capture
  runs, and capture stops when the indicator process is killed.
