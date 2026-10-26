<!-- cspell:words SSIM ssim veryfast guiassert cutime cstime stime utime libx264 vaapi VAAPI fdinfo smaps rollup PSS Xvfb keyframe keyframes x11grab -->

# Screen capture cost: linux x86_64

Generated 2026-10-26T15:03:01Z by `just bench-screen-capture`.

## Host

- CPU: 13th Gen Intel(R) Core(TM) i9-13900K (32 logical)
- Memory: 64000 MiB
- Kernel: 6.18.55
- GPU devices: 0x8086:0xa780 (i915)
- Battery: none (not applicable)
- Desktop session: GuiAssert headless session, linux-xvfb backend (Xvfb, private D-Bus and AT-SPI buses)
- GuiAssert: 0.1.0

## Fixture session

- Script `agent-desktop-hour` (3600 s), timeline SHA-256 `273d1288db013ebb231f993dd6848879a87458f66ae6273f74d420bc83b13449` (911 events, 1280x800)
- Measured 3600 s per pipeline; per-hour figures are scaled by 1.00

## Parameters

- Sample interval 1000 ms (accessibility and SSIM pipelines)
- SSIM gate: `1 - SSIM` of the most-changed tile of a 4x4 grid > 0.1; keyframe at least every 300 s; diff blocks 32 px
- Accessibility: full snapshot at least every 300 s, deltas otherwise
- Video: 2 fps; software `libx264 -preset veryfast -crf 30 (GOP 60 s)`; hardware `h264_vaapi -qp 30 on /dev/dri/renderD128 (GOP 60 s)`
- GuiAssert transport: serve (serve restarted every 20 requests)
- Baseline (session, no capture): 24.5 CPU-s, 69.9 MiB mean / 151.4 MiB peak PSS

## Cost per hour

| Pipeline | CPU-s/h | % of a core | of which session-side | Mean PSS  | Peak PSS  | GPU                            | Battery | Bytes/h   | Entries/h |
| -------- | ------- | ----------- | --------------------- | --------- | --------- | ------------------------------ | ------- | --------- | --------- |
| a11y     | 224.3   | 6.23 %      | 102.8                 | 41.2 MiB  | 78.2 MiB  | not used                       | n/a     | 548.8 KiB | 916       |
| ssim     | 645.4   | 17.93 %     | 5.8                   | 153.3 MiB | 300.8 MiB | not used                       | n/a     | 35.9 MiB  | 631       |
| video    | 71.8    | 1.99 %      | 4.1                   | 373.6 MiB | 382.6 MiB | not used                       | n/a     | 21.6 MiB  | -         |
| video-hw | 47.3    | 1.32 %      | 5.7                   | 62.7 MiB  | 73.8 MiB  | render 11.9 s/h, video 7.4 s/h | n/a     | 9.9 MiB   | -         |

## Pipelines

### a11y

Accessibility snapshots on change: the focused window's tree (GuiAssert `tree --focused`, AT-SPI) polled every sample interval, reduced to roles, names, text and bounds, stored as a full snapshot or a delta when it changed (JSON + zstd).

- CPU: 121.57 s own (sampled 121.54 s), 127.28 s in the session processes
- Stored: 548.8 KiB in the run (548.8 KiB/h)
- Entries: 916 (11 full, 905 diffs)
- Samples: 3600 (0 overran their interval)
- GuiAssert serve restarted 179 times
- `store`: 916 calls, mean 0.3 ms, p50 0.2 ms, p95 0.4 ms, max 7.2 ms
- `tree`: 3600 calls, mean 43.9 ms, p50 32.9 ms, p95 86.4 ms, max 189.1 ms
- Replay: 911/911 events applied, lateness mean 0.1 ms, max 3.8 ms

### ssim

SSIM-gated keyframes plus diffs: a screenshot every sample interval (GuiAssert `screenshot`), compared with the last state through `vision-compare --tiles 4x4` (ah-screen-activity ChangeDetector); a new state is stored as a PNG keyframe or as a PNG atlas of the changed 32-px blocks against the last keyframe.

- CPU: 639.57 s own (sampled 639.33 s), 30.35 s in the session processes
- Stored: 35.9 MiB in the run (35.9 MiB/h)
- Entries: 631 (12 full, 619 diffs)
- Samples: 3600 (0 overran their interval)
- GuiAssert serve restarted 359 times
- `screenshot`: 3600 calls, mean 118.3 ms, p50 112.4 ms, p95 157.2 ms, max 345.4 ms
- `store`: 631 calls, mean 8.8 ms, p50 6.6 ms, p95 23.9 ms, max 40.4 ms
- `vision-compare`: 3599 calls, mean 64.0 ms, p50 62.1 ms, p95 87.1 ms, max 218.5 ms
- Compared samples above each threshold: > 0.02: 1552, > 0.05: 1255, > 0.1: 630, > 0.15: 521, > 0.2: 505, > 0.3: 485
- Replay: 911/911 events applied, lateness mean 2.3 ms, max 99.6 ms

### video

Continuous video, software encoder: the session's display encoded continuously by ffmpeg (H.264, libx264).

- CPU: 67.72 s own (sampled 67.69 s), 28.61 s in the session processes
- Stored: 21.6 MiB in the run (21.6 MiB/h)
- Replay: 911/911 events applied, lateness mean 2.3 ms, max 99.0 ms

### video-hw

Continuous video, hardware encoder: as `video`, encoded on the GPU (VAAPI H.264 on Linux).

- CPU: 41.67 s own (sampled 41.63 s), 30.20 s in the session processes
- Stored: 9.9 MiB in the run (9.9 MiB/h)
- Replay: 911/911 events applied, lateness mean 2.3 ms, max 99.4 ms

## GuiAssert transport

| Verb             | Transport | Calls | Mean wall | p95 wall | CPU per call | Daemon memory growth per call |
| ---------------- | --------- | ----- | --------- | -------- | ------------ | ----------------------------- |
| `version`        | cli       | 50    | 43.0 ms   | 46.6 ms  | 39.2 ms      | -                             |
| `tree`           | cli       | 50    | 65.6 ms   | 76.2 ms  | 52.6 ms      | -                             |
| `screenshot`     | cli       | 50    | 136.5 ms  | 147.5 ms | 125.2 ms     | -                             |
| `vision-compare` | cli       | 50    | 93.5 ms   | 106.5 ms | 89.6 ms      | -                             |
| `version`        | serve     | 50    | 5.6 ms    | 4.7 ms   | 2.0 ms       | 1.34 MiB                      |
| `tree`           | serve     | 50    | 26.5 ms   | 29.3 ms  | 17.3 ms      | 3.31 MiB                      |
| `screenshot`     | serve     | 50    | 112.3 ms  | 134.4 ms | 104.2 ms     | 11.07 MiB                     |
| `vision-compare` | serve     | 50    | 55.2 ms   | 61.9 ms  | 53.0 ms      | 12.11 MiB                     |

## Other platforms

- macos: pending measurement (run `just bench-screen-capture` there)
- windows: pending measurement (run `just bench-screen-capture` there)

## Notes

- Each pipeline ran alone in a fresh GuiAssert headless session (its own Xvfb display, D-Bus and AT-SPI buses, window manager and fixture app), after a baseline run of the same replay with no capture.
- Pipeline CPU is getrusage(RUSAGE_CHILDREN) of the reaped worker (it includes its guiassert serve and ffmpeg children, and their start-up before the replay); session-side CPU is /proc utime+stime+cutime+cstime of the session's process trees between the replay's start and end; the overhead column is that minus the baseline's, so it is noisy near zero.
- Memory is the sum of PSS (smaps_rollup) over the worker's process tree, sampled once a second. GPU is the DRM fdinfo engine time of the worker's process tree (drm-usage-stats); 'not used' means no process of the pipeline had a GPU client with engine time.
- Bytes are the stored records before encryption (archive file with 4-byte framing per entry) or the video file.
