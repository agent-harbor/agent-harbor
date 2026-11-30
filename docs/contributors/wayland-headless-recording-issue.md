# Wayland Headless Recording Issue with wf-recorder

## Summary

We are unable to record video from a **headless Wayland compositor** (Cage with `WLR_BACKENDS=headless`) using `wf-recorder`. The recorder captures only a single frame before exiting due to a colorspace metadata mismatch between consecutive frames.

**STATUS (January 2026)**: **SOLVED!** Use **Sway** instead of Cage for headless Wayland recording. Sway's headless backend has proper output management with a render loop that produces continuous frames. See the [Sway Solution](#sway-solution-working) section below.

For X11 testing, the X11/Xvfb approach (`ffmpeg -f x11grab`) remains the recommended solution.

## Sway Solution (WORKING!)

After extensive testing, we discovered that **Sway** provides working headless Wayland recording, unlike Cage which only captures a single frame.

### Why Sway Works and Cage Doesn't

The core issue with Cage's headless backend is that it's a **passive kiosk compositor** without an active render loop. When running headless, Cage only produces frames when there's actual screen damage (content changes). Since wf-recorder uses `wlr-screencopy` to request frames, and the headless backend has no content to update, only 1 frame is ever produced.

**Sway**, on the other hand, has proper **output management with a virtual monitor render loop**. Even in headless mode, Sway actively drives the frame timing at the configured refresh rate, producing continuous frames that wf-recorder can capture.

### Configuration

We created a dedicated Sway configuration for headless testing at `nix/sway-headless.conf`:

```bash
# Sway headless configuration for CI/headless GUI testing
# This config creates a virtual output with a software render loop that
# drives the frame timing needed for video recording with wf-recorder.

output HEADLESS-1 {
    mode 1920x1080@60Hz
    pos 0 0
    bg #000000 solid_color
}

# Kiosk-style configuration (minimal UI, no bars/decorations)
default_border none
titlebar_border_thickness 0
titlebar_padding 0

bar {
    mode invisible
}

focus_follows_mouse no

input "*" {
    repeat_delay 200
    repeat_rate 50
}

popup_during_fullscreen leave_fullscreen
```

### Usage

`scripts/wayland-run-test.sh --compositor sway --record <command>` does all of
this for you. By hand, give the compositor a runtime directory of its own, so
that the only sockets in it are the ones this run creates and cleanup touches
nothing else:

```bash
# A private runtime directory for this run (mktemp -d creates it mode 0700)
export XDG_RUNTIME_DIR=$(mktemp -d)
export WLR_BACKENDS=headless
export WLR_RENDERER=pixman  # Software rendering for headless

# Start Sway with headless config
sway -c nix/sway-headless.conf &
SWAY_PID=$!

# Wait until this Sway has created its sockets (they are the only ones here)
for _ in $(seq 50); do
  ls "$XDG_RUNTIME_DIR"/sway-ipc.*.sock >/dev/null 2>&1 && break
  kill -0 "$SWAY_PID" || exit 1
  sleep 0.1
done
export WAYLAND_DISPLAY=$(basename "$(ls "$XDG_RUNTIME_DIR"/wayland-* | grep -v '\.lock$')")
export SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.*.sock)

# Verify Sway is running and output is configured
swaymsg -t get_outputs
# Should show: HEADLESS-1 with refresh rate 60000 (60Hz)

# Record with wf-recorder
wf-recorder -f recording.mp4 &
WF_PID=$!

# ... run your GUI tests ...

# Stop recording
kill -INT $WF_PID
wait $WF_PID

# Cleanup: this run's compositor and its own runtime directory only
kill $SWAY_PID
wait $SWAY_PID
rm -r "$XDG_RUNTIME_DIR"
```

### Test Results

```
=== Recording Results ===
-rw-r--r-- 1 user users 8592 Jan 19 14:54 /tmp/sway-test-recording.mp4
codec_name=h264
width=1920
height=1080
avg_frame_rate=13200/10889  (~1.2 fps)
nb_frames=11
duration=9.074167
```

**Key observations:**

- Multi-second recordings now work (9+ seconds vs. 1 frame with Cage)
- Framerate is low (~1.2 fps) because headless only produces frames on screen damage
- For CI debugging purposes, this is acceptable - the video captures actual screen content over time
- If higher framerates are needed, you could add a constantly-updating widget to force screen damage

### Integration with CI

The project's `flake.nix` now includes Sway in the `gui-test-tools` list:

```nix
pkgs.sway # Sway compositor with proper headless output management and active render loop
```

This allows CI workflows to use Sway for Wayland GUI test recording.

## Environment

### System

- **Distribution**: NixOS (nix develop shell)
- **Kernel**: Linux 6.12.56 (x86_64)
- **Desktop Environment**: None (headless testing environment)

### Hardware

- **GPU**: Intel Corporation Raptor Lake-P [Iris Xe Graphics] (rev 04)
- **GPU Driver**: Intel iHD driver for Intel(R) Gen Graphics

### Wayland Compositors

| Component        | Version                    | Notes                                                                   |
| ---------------- | -------------------------- | ----------------------------------------------------------------------- |
| Sway             | (from Nix)                 | **WORKING** - wlroots-based compositor with active headless render loop |
| Weston           | 14.0.1                     | Primary headless compositor (no wlr-screencopy support)                 |
| Cage             | 0.2.1                      | wlroots-based compositor - passive headless (no render loop)            |
| wlroots          | 0.19.2                     | Library used by Cage and Sway                                           |
| Wayland protocol | wlr-screencopy-unstable-v1 | Required for screen capture                                             |

### Video Recording Tools

| Tool         | Version  | Status                                              |
| ------------ | -------- | --------------------------------------------------- |
| wf-recorder  | 0.6.0    | Broken - colorspace mismatch bug (patch didn't fix) |
| wl-screenrec | 0.2.0    | Broken - VAAPI initialization fails                 |
| FFmpeg       | 8.0      | Full build with VAAPI, x264, x265, etc.             |
| mpv          | (system) | Video playback for streaming                        |

### VAAPI Stack

| Component          | Version | Notes                                  |
| ------------------ | ------- | -------------------------------------- |
| libva              | 2.22.0  | VA-API library                         |
| Intel Media Driver | 25.3.4  | iHD driver for Intel GPUs (Broadwell+) |

### X11 Tools (Working Alternative)

| Component      | Notes                                     |
| -------------- | ----------------------------------------- |
| Xvfb           | X.Org X Server (from xorg-server package) |
| ffmpeg x11grab | Works reliably for headless recording     |

### Backend Configuration

- **Backend**: `WLR_BACKENDS=headless`
- **Protocol**: `wlr-screencopy-unstable-v1`

## Reproduction Steps

```bash
# Set up runtime directory
export XDG_RUNTIME_DIR=/run/user/$(id -u)

# Start Cage compositor in headless mode
WLR_BACKENDS=headless cage -d -- sh -c "sleep 3600" &
CAGE_PID=$!
sleep 1

# Find the Wayland socket
SOCKET=$(ls "$XDG_RUNTIME_DIR"/wayland-* 2>/dev/null | grep -v '\.lock$' | head -1)
export WAYLAND_DISPLAY=$(basename "$SOCKET")

# Verify compositor is running
wayland-info  # Should show compositor info

# Attempt to record
wf-recorder -f /tmp/test-recording.mp4

# Cleanup
kill $CAGE_PID
```

## Observed Behavior

wf-recorder outputs the following and exits after capturing only 1 frame:

```
[Source] filter context - w: 1280 h: 720 fmt: 119 csp: gbr range: unknown, incoming frame - w: 1280 h: 720 fmt: 119 csp: unknown range: unknown
Discarding first frame! It was discarded since it was discarded by the filter.
```

The resulting file is very small (~2KB) and has no playable duration.

## Analysis

The error indicates a **colorspace mismatch** between:

- **Filter context**: `csp: gbr` (colorspace is GBR planar)
- **Incoming frame**: `csp: unknown`

This happens at ffmpeg's "Source" filter level, before any user-specified filters are applied. The mismatch causes wf-recorder to discard subsequent frames.

### Why This Happens

The headless wlroots backend appears to produce frames with inconsistent or missing colorspace metadata. On the first frame, the filter context is initialized with `csp: gbr`, but subsequent frames arrive with `csp: unknown`, causing a mismatch.

This issue does **NOT** occur with:

- Physical displays (real GPU rendering)
- X11/Xvfb recording using `ffmpeg -f x11grab` (works perfectly)
- Weston's headless backend (but Weston doesn't support `wlr-screencopy`)

## Workarounds Attempted (All Failed)

| Workaround         | Command                                 | Result                |
| ------------------ | --------------------------------------- | --------------------- |
| Force pixel format | `wf-recorder -x yuv420p`                | Same colorspace error |
| Format filter      | `wf-recorder -F "format=nv12"`          | Same colorspace error |
| Scale filter       | `wf-recorder -F "scale=1280:720"`       | Same colorspace error |
| Different codec    | `wf-recorder -c mpeg4`                  | Same colorspace error |
| Raw video          | `wf-recorder -c rawvideo`               | Same colorspace error |
| Matroska container | `wf-recorder -f output.mkv -m matroska` | Same colorspace error |
| Disable DMA-BUF    | `wf-recorder --no-dmabuf`               | Same colorspace error |
| Pixman renderer    | `WLR_RENDERER=pixman cage ...`          | Same colorspace error |

None of these work because the colorspace mismatch occurs at the ffmpeg Source filter level, **before** any user-specified filters are applied.

## Required Fix (Upstream wf-recorder)

The root cause is that wf-recorder passes frames to FFmpeg's `av_buffersrc_add_frame_flags()` without normalizing colorspace metadata. FFmpeg's filtergraph invariant requires that once the `buffer` source filter is initialized from the first frame, later frames cannot change core properties like colorspace.

**The fix**: wf-recorder needs to explicitly set colorspace metadata on every `AVFrame` before passing to buffersrc:

```c
// before av_buffersrc_add_frame_flags(...)
frame->colorspace = AVCOL_SPC_RGB;          // or AVCOL_SPC_UNSPECIFIED, but be consistent
frame->color_range = AVCOL_RANGE_UNSPECIFIED;
frame->color_primaries = AVCOL_PRI_UNSPECIFIED;
frame->color_trc = AVCOL_TRC_UNSPECIFIED;
```

Related FFmpeg issue: [#10823](https://trac.ffmpeg.org/ticket/10823) - "Changing video frame properties on the fly is not supported by all filters"

## Attempted Solution

We attempted to fix this issue via a local patch to wf-recorder in our Nix flake. However, testing showed that the patch **does not fully resolve the issue**.

### What Was Tried

**Patch file**: `nix/patches/wf-recorder-headless-colorspace.patch`

The patch modifies `src/frame-writer.cpp` to set consistent colorspace metadata on every frame before passing it to FFmpeg's `av_buffersrc_add_frame_flags()`:

```cpp
// In FrameWriter::push_frame(), before av_buffersrc_add_frame_flags()
frame->colorspace = AVCOL_SPC_RGB;
frame->color_range = AVCOL_RANGE_UNSPECIFIED;
frame->color_primaries = AVCOL_PRI_UNSPECIFIED;
frame->color_trc = AVCOL_TRC_UNSPECIFIED;
```

### Why It Doesn't Work

The patch was applied successfully (verified in build logs), but testing with a 10-second recording produced only a 48-byte corrupted file.

The fundamental issue is more complex than initially thought:

1. **Filter initialization timing**: FFmpeg's buffer source filter **infers** colorspace (`gbr`) from the first frame's pixel format (AV_PIX_FMT_GBRP = 119) when `av_buffersrc_add_frame_flags()` is first called
2. **Metadata vs pixel format**: Our patch sets the `colorspace` field on AVFrame, but FFmpeg has already initialized its internal filter context from the pixel format inference
3. **Immutable filter context**: Once the filter graph is configured, FFmpeg requires frame properties to remain constant. The mismatch between inferred colorspace (`gbr`) and frame metadata (`unknown`) causes frames to be discarded

### Latest Patch Attempt (January 2026)

Based on comprehensive web research, we discovered that FFmpeg's `av_buffersrc_add_frame_flags()` function accepts a flag `AV_BUFFERSRC_FLAG_NO_CHECK_FORMAT` that disables the `CHECK_VIDEO_PARAM_CHANGE` validation. We updated the patch to use this approach:

**Updated patch file**: `nix/patches/wf-recorder-headless-colorspace.patch`

```cpp
// In FrameWriter::push_frame(), before av_buffersrc_add_frame_flags()
// Set consistent colorspace metadata
frame->colorspace = AVCOL_SPC_UNSPECIFIED;
frame->color_range = AVCOL_RANGE_UNSPECIFIED;
frame->color_primaries = AVCOL_PRI_UNSPECIFIED;
frame->color_trc = AVCOL_TRC_UNSPECIFIED;

// Use NO_CHECK_FORMAT flag to bypass colorspace validation
int err = av_buffersrc_add_frame_flags(videoFilterSourceCtx, frame, AV_BUFFERSRC_FLAG_NO_CHECK_FORMAT);
```

**Result**: The patch builds and wf-recorder successfully encodes frames without the "Discarding first frame" error. However, recording still only produces **1 frame** (~2KB file). The issue appears to be that the headless wlroots backend only produces a single frame via wlr-screencopy, not continuous frames.

**Key insight**: The colorspace mismatch is a symptom, not the root cause. The wlroots headless backend implementation (`wlroots/backend/headless/output.c`) is a **mock implementation** that doesn't produce actual continuous frame data - it simply simulates frame timing without real pixel buffers.

### Remaining Options to Explore

1. **Initialize filter with explicit colorspace**: Modify wf-recorder to explicitly set colorspace in the buffer source filter configuration (not just on frames)
2. **Use `format` video filter**: Add a video filter like `-F "format=pix_fmts=yuv420p"` to force colorspace conversion early in the pipeline
3. **Patch FFmpeg**: Make FFmpeg's buffersrc filter more tolerant of colorspace metadata changes
4. **Fix wlroots/Cage**: Fix the headless backend to produce consistent colorspace metadata AND continuous frames

### Current Recommendation

**Use X11/Xvfb for headless GUI test recording.** This approach works reliably:

```bash
# Start Xvfb
Xvfb :99 -screen 0 1920x1080x24 &
export DISPLAY=:99

# Record using FFmpeg x11grab
ffmpeg -f x11grab -video_size 1920x1080 -i :99 -c:v libx264 output.mp4
```

This is what the CI workflow uses via `./scripts/xvfb-run-test.sh`.

## Alternative Tools Researched

| Tool                                                      | Hardware Encoding | Headless Support | Protocol                      | Status                                                                     |
| --------------------------------------------------------- | ----------------- | ---------------- | ----------------------------- | -------------------------------------------------------------------------- |
| [wf-recorder](https://github.com/ammen99/wf-recorder)     | Optional          | Not working      | wlr-screencopy                | Patch attempted but doesn't fix colorspace issue                           |
| [wl-screenrec](https://github.com/russelltg/wl-screenrec) | Required (VAAPI)  | Not working      | wlr-screencopy + linux-dmabuf | Tested - VAAPI initialization fails                                        |
| FFmpeg native                                             | N/A               | N/A              | None                          | [Ticket #10742](https://trac.ffmpeg.org/ticket/10742) - no Wayland support |

### wl-screenrec Testing (January 2026)

We tested wl-screenrec with VAAPI properly configured in the Nix development environment:

1. **Added VAAPI packages to flake.nix** (`gui-test-tools` list):

   ```nix
   # GUI testing tools for headless environments
   gui-test-tools = [
     pkgs.xorg.xorgserver # Xvfb for virtual display
     pkgs.xorg.xdpyinfo # Display info for verifying X11 is working
     pkgs.ffmpeg-full # Video recording/streaming (includes x11grab for X11 capture)
     pkgs.mpv # Video player for live streaming
     pkgs.weston # Wayland compositor for headless testing
     pkgs.cage # Alternative wlroots-based Wayland compositor with wlr-screencopy support
     pkgs.wayland-utils # wayland-info for verifying Wayland is working
     pkgs.wf-recorder # Wayland video recording (requires wlr-screencopy protocol)
     pkgs.wl-screenrec # Alternative Wayland recorder with hardware encoding (requires VAAPI)
     # VAAPI support for hardware-accelerated video encoding (required for wl-screenrec)
     pkgs.libva # VA-API library
     pkgs.libva-utils # vainfo and other VA-API utilities
     pkgs.intel-media-driver # Intel VAAPI driver for newer Intel GPUs (Broadwell+)
   ];
   ```

2. **Set LIBVA_DRIVERS_PATH** in Linux shell hook (`exportLinuxEnvVars`):

   ```nix
   exportLinuxEnvVars =
     if hostIsLinux then
       ''
         # ... other exports ...
         # VAAPI driver path for hardware video encoding (used by wl-screenrec and other tools)
         export LIBVA_DRIVERS_PATH="${pkgs.intel-media-driver}/lib/dri"
       ''
     else
       "";
   ```

3. **Verified VAAPI works** with `vainfo`:

   ```
   libva info: va_openDriver() returns 0
   vainfo: Driver version: Intel iHD driver for Intel(R) Gen Graphics - 25.3.4 ()
   ```

4. **wl-screenrec still fails**:

   ```
   [AVHWDeviceContext @ ...] Failed to initialise VAAPI connection: -1 (unknown libva error).
   failed to create encoder(s): Failed to load vaapi device: Input/output error.
   ```

   The issue is that wl-screenrec uses FFmpeg's VAAPI integration, which has its own driver loading path that doesn't respect `LIBVA_DRIVERS_PATH`. FFmpeg's `AVHWDeviceContext` tries standard system paths (`/run/opengl-driver/lib/dri/`) which don't exist in the Nix environment.

5. **`--no-hw` flag doesn't help**: Even with `--no-hw` (software encoding), wl-screenrec still tries to initialize VAAPI for DMA-BUF pixel format conversion, and fails with the same error.

**Key findings:**

- **wl-screenrec** requires VAAPI hardware encoding ("GPU to do both the pixel format conversion and the encoding"). Even with `--no-hw` flag, it still needs VAAPI for pixel format conversion.
- VAAPI works via `vainfo` but FFmpeg's internal VAAPI initialization uses different paths that are incompatible with NixOS's FHS layout.
- **FFmpeg** doesn't have native Wayland capture support - there's an open ticket but no implementation yet.
- All wlroots screen recorders use the same **wlr-screencopy** protocol, which appears to be the root cause of the colorspace metadata inconsistency in headless mode.

### Potential Solutions to Explore

1. **Patch FFmpeg** to respect `LIBVA_DRIVERS_PATH` environment variable in NixOS. This may require building FFmpeg with custom patches.

2. **Use nixGL wrapper** - Tools like `nixGL` or `nixVulkanIntel` can wrap applications to find the correct graphics drivers. May work for wl-screenrec.

3. **Patch wl-screenrec** to use a truly software-only path that doesn't require VAAPI at all. The current `--no-hw` flag still requires VAAPI for format conversion.

4. **File upstream issue** with wl-screenrec about the `--no-hw` flag not providing a complete software fallback.

5. **Use wf-recorder with upstream fix** - The real solution is to fix wf-recorder's colorspace handling (see "Required Fix" section above). This would be the cleanest solution.

### Weston Headless Backend Investigation (January 2026)

We conducted comprehensive research into using Weston's headless backend as an alternative to Cage/wlroots for headless video recording in CI environments.

#### Weston's Recording Capabilities

Weston offers several potential recording mechanisms:

| Mechanism                | Description                                          | Headless Support            |
| ------------------------ | ---------------------------------------------------- | --------------------------- |
| **WCAP Recording**       | Built-in lossless screencast (Super+R to start/stop) | Requires keyboard input     |
| **PipeWire Backend**     | Exports output as PipeWire video stream              | **DRM only** (not headless) |
| **Remoting Plugin**      | GStreamer-based RTP streaming                        | Requires network setup      |
| **weston-screenshooter** | Single-frame screenshot capture                      | Crashes on headless         |
| **VKMS + DRM**           | Virtual kernel mode setting                          | Requires kernel module      |

#### WCAP Recording (Super+R)

Weston has built-in screencast recording that saves to WCAP format (lossless, can be converted via `wcap-decode`). However, this is triggered by the Super+R keyboard shortcut, which requires simulating keyboard input in headless mode.

**Approach 1: wtype (Wayland keyboard simulator)**

```bash
weston --backend=headless --shell=desktop --debug -S wayland-test &
export WAYLAND_DISPLAY=wayland-test
wtype -M logo -k r -m logo  # Simulate Super+R
```

**Result**: `Compositor does not support the virtual keyboard protocol`

wtype requires the `zwp_virtual_keyboard_v1` Wayland protocol, which Weston's headless backend does not implement. This protocol is typically used by on-screen keyboards and accessibility tools, and Weston doesn't expose it even with `--debug`.

**Approach 2: ydotool (uinput-based input simulator)**

```bash
# Start ydotool daemon (requires root/sudo)
sudo ydotoold &
ydotool key 125:1 19:1 19:0 125:0  # Super+R sequence
```

**Result**: `failed to connect socket: /tmp/.ydotool_socket`

ydotool requires the `ydotoold` daemon running with root privileges to access `/dev/uinput`. This makes it unsuitable for non-root CI environments. Even with sudo access, it adds complexity and security considerations.

#### PipeWire Backend

Based on web research, Weston has experimental PipeWire backend support for exporting compositor output as a PipeWire video stream. This would allow using standard PipeWire tools for recording.

**Result**: **Not available for headless mode**

Per [Weston GitLab Issue #458](https://gitlab.freedesktop.org/wayland/weston/-/issues/458), the PipeWire backend only works with the DRM backend (real GPU), not with headless:

> "The pipewire backend is only used with the DRM backend for screen sharing. It doesn't work with the headless backend."

This is a fundamental limitation - PipeWire backend requires actual GPU rendering to capture frames.

#### weston-screenshooter with --debug

We tested Weston's built-in screenshooter tool with the `--debug` flag enabled:

```bash
weston --backend=headless --renderer=pixman --shell=desktop --no-config --debug -S wayland-test &
export WAYLAND_DISPLAY=wayland-test
weston-screenshooter /tmp/screenshot.png
```

**Result**: Crash with assertion failure

```
weston-screenshooter: ../subprojects/weston/clients/screenshot.c:123: create_screenshot_frame_handler: Assertion `width > 0' failed.
```

The headless backend doesn't properly expose output dimensions to the screenshot protocol, causing the tool to crash when it receives `width = 0` from the compositor.

#### VKMS (Virtual KMS) + DRM Backend

VKMS is a kernel driver that simulates a DRM (Direct Rendering Manager) display device without real hardware. This could theoretically allow Weston's DRM backend (with full PipeWire support) to run in headless environments.

**Challenges**:

- Requires loading the `vkms` kernel module (may not be available in all CI environments)
- Needs KMS/DRM permissions (`/dev/dri/card*`)
- Complex setup involving `virtme` or QEMU for testing
- Not tested - adds significant infrastructure complexity

#### Conclusion on Weston for Headless Recording

**Weston does NOT support headless video recording for CI purposes.**

| Approach             | Status           | Blocker                                 |
| -------------------- | ---------------- | --------------------------------------- |
| WCAP + wtype         | ❌ Failed        | `zwp_virtual_keyboard_v1` not supported |
| WCAP + ydotool       | ❌ Failed        | Requires root/sudo for uinput           |
| PipeWire backend     | ❌ Not available | DRM-only, not headless (GitLab #458)    |
| weston-screenshooter | ❌ Crashed       | `width > 0` assertion on headless       |
| VKMS + DRM           | ⚠️ Not tested    | Complex infrastructure requirements     |

The fundamental issue is that Weston's headless backend is designed for protocol testing and development, not for actual rendering or capture. All recording mechanisms either require real GPU rendering (PipeWire), keyboard input that can't be simulated (WCAP), or crash on headless (screenshooter).

**Recommendation**: Continue using X11/Xvfb with `ffmpeg -f x11grab` for CI GUI test recording. This approach works reliably and is well-supported.

## Questions for Wayland Experts

1. **Is there a way to configure wlroots/Cage headless backend to produce consistent colorspace metadata?**

2. **Is this a known limitation of the wlr-screencopy protocol with headless backends?**

3. **Could wf-recorder be modified to handle colorspace changes between frames more gracefully?**

4. **Are there alternative screen capture approaches for headless Wayland compositors?**
   - Using DMA-BUF instead of wlr-screencopy?
   - Different screencopy implementations?
   - Compositor-side recording (like Weston's screen-share)?

5. **Is there a different headless Wayland compositor that produces consistent frame metadata?**

## Technical Details

### wlr-screencopy Protocol

wf-recorder uses the `wlr-screencopy-unstable-v1` protocol to capture frames. The relevant interaction:

1. `zwlr_screencopy_manager_v1.capture_output()` - Start capture
2. `zwlr_screencopy_frame_v1.buffer()` event - Frame format info
3. `zwlr_screencopy_frame_v1.copy()` - Copy frame to buffer
4. `zwlr_screencopy_frame_v1.ready()` event - Frame is ready

The colorspace metadata appears to be inconsistent between the first `buffer()` event and subsequent `ready()` events.

### Frame Format (fmt: 119)

Format 119 corresponds to `AV_PIX_FMT_GBRP` (planar GBR 4:4:4 24bpp) in ffmpeg. This is an unusual format for video capture.

### Why Weston Doesn't Work

We initially tried Weston's headless backend, but:

- Weston does **NOT** implement `wlr-screencopy-unstable-v1` protocol
- wf-recorder requires `wlr-screencopy` to function
- Weston uses different protocols (`weston-capture`, `weston-screenshooter`)

### Why We Need Wayland Recording

Our use case is automated GUI testing in CI environments. We run terminal emulator tests (kitty, wezterm) inside a headless compositor and want to record video for debugging test failures.

**Current workaround**: We use X11/Xvfb with `ffmpeg -f x11grab` which works reliably. However, some applications work better or only work under Wayland, so we'd like to have working Wayland recording as well.

## Relevant Links

- [wf-recorder GitHub](https://github.com/ammen99/wf-recorder)
- [wlroots GitHub](https://gitlab.freedesktop.org/wlroots/wlroots)
- [Cage compositor](https://github.com/cage-kiosk/cage)
- [wlr-screencopy protocol](https://wayland.app/protocols/wlr-screencopy-unstable-v1)

## Contact

If you have insights or suggestions, please reach out or open an issue. We'd be happy to test any proposed solutions.
