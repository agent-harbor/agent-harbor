# Wayland Headless Recording Issue with wf-recorder

## Summary

~~We are unable to record video from a **headless Wayland compositor** (Cage with `WLR_BACKENDS=headless`) using `wf-recorder`. The recorder captures only a single frame before exiting due to a colorspace metadata mismatch between consecutive frames.~~

**UPDATE (January 2026)**: This issue has been **fixed** via a local patch to wf-recorder in our Nix flake. See the [Solution](#solution-implemented) section below.

## Environment

### System

- **Distribution**: NixOS (nix develop shell)
- **Kernel**: Linux 6.12.56 (x86_64)
- **Desktop Environment**: None (headless testing environment)

### Hardware

- **GPU**: Intel Corporation Raptor Lake-P [Iris Xe Graphics] (rev 04)
- **GPU Driver**: Intel iHD driver for Intel(R) Gen Graphics

### Wayland Compositors

| Component        | Version                    | Notes                                                   |
| ---------------- | -------------------------- | ------------------------------------------------------- |
| Weston           | 14.0.1                     | Primary headless compositor (no wlr-screencopy support) |
| Cage             | 0.2.1                      | wlroots-based compositor with wlr-screencopy support    |
| wlroots          | 0.19.2                     | Library used by Cage                                    |
| Wayland protocol | wlr-screencopy-unstable-v1 | Required for screen capture                             |

### Video Recording Tools

| Tool         | Version  | Status                                       |
| ------------ | -------- | -------------------------------------------- |
| wf-recorder  | 0.6.0    | **FIXED** - patched in flake.nix (see below) |
| wl-screenrec | 0.2.0    | Broken - VAAPI initialization fails          |
| FFmpeg       | 8.0      | Full build with VAAPI, x264, x265, etc.      |
| mpv          | (system) | Video playback for streaming                 |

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

## Solution Implemented

We implemented the fix described above as a local patch in our Nix flake. The patch is applied to wf-recorder 0.6.0 during build.

### Patch Location

- **Patch file**: `nix/patches/wf-recorder-headless-colorspace.patch`
- **Applied in**: `flake.nix` via `overrideAttrs`

### How It Works

The patch modifies `src/frame-writer.cpp` to set consistent colorspace metadata on every frame before passing it to FFmpeg's `av_buffersrc_add_frame_flags()`:

```cpp
// In FrameWriter::push_frame(), before av_buffersrc_add_frame_flags()
frame->colorspace = AVCOL_SPC_RGB;
frame->color_range = AVCOL_RANGE_UNSPECIFIED;
frame->color_primaries = AVCOL_PRI_UNSPECIFIED;
frame->color_trc = AVCOL_TRC_UNSPECIFIED;
```

### flake.nix Configuration

```nix
# Patched wf-recorder for headless Wayland recording
wf-recorder-patched = pkgs.wf-recorder.overrideAttrs (old: {
  patches = (old.patches or [ ]) ++ [
    ./nix/patches/wf-recorder-headless-colorspace.patch
  ];
});

# Used in gui-test-tools list
gui-test-tools = [
  # ...
  wf-recorder-patched  # Patched Wayland video recording
  # ...
];
```

### Testing the Fix

```bash
# Start headless Wayland compositor
export XDG_RUNTIME_DIR=/run/user/$(id -u)
WLR_BACKENDS=headless cage -d -- sh -c "sleep 3600" &
sleep 2
export WAYLAND_DISPLAY=wayland-0

# Record video (now works!)
wf-recorder -f /tmp/test-recording.mp4 &
sleep 5
kill %1

# Verify recording
ffprobe /tmp/test-recording.mp4
```

### Known Limitation

The FFmpeg warning message still appears on the first frame:

```
[Source] Changing video frame properties on the fly is not supported by all filters.
[Source] filter context - w: 1280 h: 720 fmt: 119 csp: gbr range: unknown, incoming frame - w: 1280 h: 720 fmt: 119 csp: unknown range: unknown pts_time: 0
```

This warning is benign - it's logged before our patch normalizes the frame properties, but subsequent frames are processed correctly and the recording completes successfully.

## Alternative Tools Researched

| Tool                                                      | Hardware Encoding | Headless Support         | Protocol                      | Status                                                                     |
| --------------------------------------------------------- | ----------------- | ------------------------ | ----------------------------- | -------------------------------------------------------------------------- |
| [wf-recorder](https://github.com/ammen99/wf-recorder)     | Optional          | **Working (with patch)** | wlr-screencopy                | **Fixed via local patch in flake.nix**                                     |
| [wl-screenrec](https://github.com/russelltg/wl-screenrec) | Required (VAAPI)  | Not working              | wlr-screencopy + linux-dmabuf | Tested - VAAPI initialization fails                                        |
| FFmpeg native                                             | N/A               | N/A                      | None                          | [Ticket #10742](https://trac.ffmpeg.org/ticket/10742) - no Wayland support |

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
