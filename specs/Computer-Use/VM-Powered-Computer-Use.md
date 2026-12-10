<!-- cspell:ignore RFB framebuffer VNC keysym keysyms VNRecognizeText csrutil OOBE recoveryOS Tart Tahoe systemextensionsctl nvram amfi ZRLE keycode keycodes zlib SetColourMapEntries ServerCutText -->

# VM-Powered Computer Use

This is a companion to [Computer-Use.md](Computer-Use.md). The Computer-Use
substrate comes in **two flavours**:

1. **Full desktop sessions** ([Computer-Use.md](Computer-Use.md)) —
   accessibility-first automation of a real desktop (host compositor / RDP /
   nested compositor), preferring the OS accessibility tree (AT-SPI / UI
   Automation / NSAccessibility) and falling back to screenshots + OCR.

2. **VM-powered computer use** (this spec) — drive a **guest VM purely through
   the VM software's own screen**: capture the hypervisor's framebuffer for
   screenshots, run OCR **host-side** to locate on-screen text/targets, and
   inject pointer/keyboard input — all over the hypervisor's VNC/screen
   interface. It is **visual-only**: a guest exposes no host-side accessibility
   tree, so the accessibility-first tier does not apply here.

## Motivation

Some guest-OS interactions have **no in-guest agent and no accessibility
bridge** — pre-boot, **recoveryOS**, OOBE/installers, and firmware / boot-security
UIs. The immediate driver is the
[macOS SIP-Off VM Automation](../../milestones/macOS-SIP-Off-VM-Automation.milestones.org)
initiative (**M5**), which must drive a macOS guest's **recoveryOS** to run
`csrutil disable` and bake a SIP-off base image — a screen only reachable through
the hypervisor's own VNC surface (Tart's `--vnc-experimental` is documented as
available "in recovery mode and in macOS installation"). This flavour is the
`ah desktop` visual tier pointed at a VM's framebuffer instead of the host
compositor, and it is buildable and testable **now**, without the full desktop
substrate ([Computer-Use.md](Computer-Use.md) macOS session milestones M0.c/M0.d).

## Design

### Transport — the hypervisor's VNC/RFB surface

The VM's screen and input are reached over a **VNC (RFB) endpoint** the hypervisor
already exposes:

- **Apple Silicon Tart / Virtualization.framework:** `tart run <vm>
--vnc-experimental` starts Virtualization.framework's built-in VNC server and
  prints a `vnc://…` URL (host, port, and a generated password). This server —
  unlike `--vnc` (macOS Screen Sharing, which needs Remote Login enabled inside
  the guest) — **works in recoveryOS and the installer**, which is exactly where
  the accessibility-less screens live.
- The client speaks **RFB 3.8**: `FramebufferUpdateRequest` → framebuffer pixels
  (screenshots); `PointerEvent` / `KeyEvent` → mouse + keyboard input.
- The same client generalizes to any RFB server (QEMU's `-vnc`, wayvnc, …), so
  other hypervisors slot in later without changing the primitive surface.

**Framebuffer encodings and limits.** The client's `SetEncodings` lists
**ZRLE** (encoding 16, RFC 6143 §7.7.6) first and **Raw** (encoding 0, which
every RFB server implements) second, so a server that does not offer ZRLE
falls back to Raw. The client decodes exactly these two; a rectangle in any
other encoding is a protocol error. ZRLE's zlib stream spans the whole
connection, so the client keeps one decoder per connection for every update
it reads. While waiting for a `FramebufferUpdate`, the client reads and
discards the other server messages RFC 6143 §7.6 allows at any time
(`SetColourMapEntries`, `Bell`, `ServerCutText`, which a server sends when the
guest's clipboard changes); any other message type is a protocol error. Two
limits bound the work one update can cause: every rectangle lies inside the
framebuffer, and the rectangles of one update cover at most **four times** the
framebuffer's area in total; an update that breaks either is a protocol
error. After any failure of a capture, from writing its
`FramebufferUpdateRequest` onward, the connection's stream is at an unknown
point: the client refuses further captures on it, and the caller reconnects.
The client reports, per update, how many rectangles the server sent in each
encoding, so a live run shows whether a server chose ZRLE or fell back to Raw.

### OCR — host-side, pluggable

Screenshots are decoded on the **host**; OCR runs host-side so no software need be
installed in the guest. On macOS the default backend is **Apple Vision**
(`VNRecognizeTextRequest`) via a small compiled shim — no external binary, returns
recognized strings with **bounding boxes**. The OCR backend is an interface so a
Tesseract (or other) backend can slot in on non-Apple hosts.

### Primitive parity with `ah desktop`

VM-powered computer use exposes the **same visual verbs** as the `ah desktop`
visual tier ([Computer-Use.md](Computer-Use.md) Tiers 2–3), operating on a VM
target instead of the host compositor:

| Verb                              | Meaning against a VM                                            |
| --------------------------------- | --------------------------------------------------------------- |
| `screenshot [--region]`           | Decode the current framebuffer (optionally a sub-rect) → image. |
| `ocr [--region]`                  | Run OCR → recognized text + pixel bounding boxes.               |
| `click <x> <y>` / `move` / `drag` | Send `PointerEvent`s at framebuffer pixels.                     |
| `click-text <query>`              | screenshot → OCR → locate `query` → click its box center.       |
| `type <text>`                     | Send `KeyEvent`s (keysym-mapped) for a string.                  |
| `key <combo>`                     | Send a key / chord (e.g. `return`, `ctrl+c`).                   |
| `wait-text <query> [--timeout]`   | Poll screenshot+OCR until `query` appears (or times out).       |

The accessibility-tree tools (Computer-Use Tier 1) are **N/A** for a VM target and
are not offered on it.

### Integration surface

The VM target is a **session backend** for the existing `ah desktop` surface, not a
fork: a desktop session may be created against a VM (e.g. `ah desktop … --vm
<tart-name>` / a `VmVncTarget`) and the existing session lifecycle, CLI verbs, and
MCP tools operate on it. The coordinate model is **framebuffer pixels**;
`click-text` maps an OCR bounding-box center to a `PointerEvent`.

## Non-goals

- Not the accessibility-first full desktop session — that is
  [Computer-Use.md](Computer-Use.md).
- No guest-side agents, tools, or installed software; interaction is purely the
  external framebuffer + injected input.
- Not a general remote-desktop **viewer** product (the Linux login-session
  wayvnc/noVNC path is a server+proxy for human viewing; this is a **client** that
  captures + acts programmatically).

## Consumers

- [macOS SIP-Off VM Automation](../../milestones/macOS-SIP-Off-VM-Automation.milestones.org)
  **M5** — drive recoveryOS (`Utilities → Terminal → csrutil disable → reboot`) to
  bake a SIP-off base image, which in turn unblocks **M4** (the live
  `es_new_client()` go/no-go for the Tier-3 observer).

## Testability

Unlike the SIP-off go/no-go, this substrate is **fully exercisable on the SIP-on
dev host**: the VNC client, input injection, OCR, and the locate-and-click
orchestration can all be validated live against an **ordinary booted Tart guest**
(e.g. `macos-tahoe-base`) — no SIP-off or recovery state is required to prove the
_mechanism_. Only the recovery-specific _content_ (the `csrutil disable` script)
belongs to the SIP-off consumer. Milestones therefore keep the reusable substrate
(VNC/RFB, input, OCR, orchestration) as real, host-testable work, with a thin
gated live-VM integration cell.
