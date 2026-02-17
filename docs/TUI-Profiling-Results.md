# TUI Profiling Results

Baseline profiling data captured on 2026-02-12 from the profiling infrastructure
built in this branch. All benchmarks run in release mode on Linux x86_64.

Additional measurements were captured on 2026-02-13 and 2026-02-14 as this branch
was rebased onto the latest `tui-linux-dashboard` changes and then further optimized.
See the most recent "Reprofile" section below for the current baselines.

For methodology and how to reproduce, see [TUI-Profiling-Guide.md](TUI-Profiling-Guide.md).
For the research that motivated this work, see
[TUI-Rendering-Optimization-Research.md](TUI-Rendering-Optimization-Research.md).

## Reprofile (Post-Rebase Benchmarks) — 2026-02-16

Working-tree baseline refresh on branch `tui-linux-dashboard-optimization`.

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                   | Allocs |  Bytes |
| ------------------------ | -----: | -----: |
| Empty (0 cards), 160x40  |     13 | 0.7 KB |
| 1 card, 160x40           |     13 | 0.7 KB |
| 4 cards, 160x40          |     13 | 0.7 KB |
| 8 cards, 160x40          |     13 | 0.7 KB |
| 4 cards, 188x45 (4K)     |     13 | 0.7 KB |
| 4 cards, 80x24 (minimal) |     13 | 0.7 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 242.8 µs (0.24 ms) |
| Tab focus cycling   | 240.8 µs (0.24 ms) |
| Scroll with 8 cards | 293.1 µs (0.29 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 1,774,978 bytes in 4,401 blocks
- Peak live: 1,206,889 bytes in 624 blocks
- End residual: 0 bytes in 0 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               93 µs |
| 120x32   |              120 µs |
| 160x40   |              168 µs |
| 188x45   |              203 µs |

## Reprofile (Draft Card Scratch Reuse + Profiling Harness Cleanup) — 2026-02-15

Working-tree baseline refresh on branch `tui-linux-dashboard-optimization`.

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                   | Allocs |  Bytes |
| ------------------------ | -----: | -----: |
| Empty (0 cards), 160x40  |     13 | 0.7 KB |
| 1 card, 160x40           |     13 | 0.7 KB |
| 4 cards, 160x40          |     13 | 0.7 KB |
| 8 cards, 160x40          |     13 | 0.7 KB |
| 4 cards, 188x45 (4K)     |     13 | 0.7 KB |
| 4 cards, 80x24 (minimal) |     13 | 0.7 KB |

<!-- markdownlint-enable MD060 -->

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 1,758,798 bytes in 4,257 blocks
- Peak live: 1,206,889 bytes in 624 blocks
- End residual: 0 bytes in 0 blocks

Compared to the previous baseline section (2026-02-14, 2,782,056 bytes / 4,382 blocks):

- Total bytes: -36.78%
- Total blocks: -2.85%
- Peak bytes: -2.69%
- Peak blocks: -11.11%

## Reprofile (Stable Profiling + Manual Layout + Direct Title Draw) — 2026-02-14

Rebased branch commit: `ad7b271b8` (on `origin/tui-linux-dashboard@6c4a2d78c`).

Note: this reprofile includes a profiling-harness fix (hit-testing registry reuse across frames), so
`profile-tui-alloc` steady-state diff-frame numbers are **not directly comparable** to older sections
from before that harness change.

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                   | Allocs |  Bytes |
| ------------------------ | -----: | -----: |
| Empty (0 cards), 160x40  |     13 | 0.7 KB |
| 1 card, 160x40           |     13 | 0.7 KB |
| 4 cards, 160x40          |     13 | 0.7 KB |
| 8 cards, 160x40          |     13 | 0.7 KB |
| 4 cards, 188x45 (4K)     |     13 | 0.7 KB |
| 4 cards, 80x24 (minimal) |     13 | 0.7 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 250.7 µs (0.25 ms) |
| Tab focus cycling   | 230.1 µs (0.23 ms) |
| Scroll with 8 cards | 246.2 µs (0.25 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 2,782,056 bytes in 4,382 blocks
- Peak live: 1,240,298 bytes in 702 blocks
- End residual: 23,040 bytes in 65 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               55 µs |
| 120x32   |               95 µs |
| 160x40   |              149 µs |
| 188x45   |              187 µs |

## Reprofile (ViewCache Control Boxes + Title Box) — 2026-02-14

Rebased branch commit: `a91d1b805` (remove title-box and draft-control alloc churn).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                   | Allocs |  Bytes |
| ------------------------ | -----: | -----: |
| Empty (0 cards), 160x40  |     20 | 1.5 KB |
| 1 card, 160x40           |     23 | 2.5 KB |
| 4 cards, 160x40          |     30 | 4.8 KB |
| 8 cards, 160x40          |     38 | 5.8 KB |
| 4 cards, 188x45 (4K)     |     30 | 4.8 KB |
| 4 cards, 80x24 (minimal) |     30 | 4.8 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 242.1 µs (0.24 ms) |
| Tab focus cycling   | 223.8 µs (0.22 ms) |
| Scroll with 8 cards | 241.8 µs (0.24 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 3,280,781 bytes in 6,545 blocks
- Peak live: 1,258,354 bytes in 713 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               53 µs |
| 120x32   |               89 µs |
| 160x40   |              138 µs |
| 188x45   |              171 µs |

## Reprofile (In-Place Truncation) — 2026-02-13

Rebased branch commit: `f2444226c` (avoid truncation allocs in task/arena render path).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                   | Allocs |  Bytes |
| ------------------------ | -----: | -----: |
| Empty (0 cards), 160x40  |     33 | 2.1 KB |
| 1 card, 160x40           |     36 | 3.1 KB |
| 4 cards, 160x40          |     43 | 5.4 KB |
| 8 cards, 160x40          |     51 | 6.4 KB |
| 4 cards, 188x45 (4K)     |     43 | 5.4 KB |
| 4 cards, 80x24 (minimal) |     43 | 5.4 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 250.1 µs (0.25 ms) |
| Tab focus cycling   | 229.3 µs (0.23 ms) |
| Scroll with 8 cards | 248.5 µs (0.25 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 3,341,379 bytes in 7,840 blocks
- Peak live: 1,258,333 bytes in 713 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               57 µs |
| 120x32   |               96 µs |
| 160x40   |              147 µs |
| 188x45   |              186 µs |

## Reprofile (Draft Control Labels Borrowed) — 2026-02-13

Rebased branch commit: `aa3312500` (cut draft control label allocs with borrowed/static segments).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                   | Allocs |  Bytes |
| ------------------------ | -----: | -----: |
| Empty (0 cards), 160x40  |     33 | 2.1 KB |
| 1 card, 160x40           |     36 | 3.1 KB |
| 4 cards, 160x40          |     43 | 5.4 KB |
| 8 cards, 160x40          |     51 | 6.4 KB |
| 4 cards, 188x45 (4K)     |     43 | 5.4 KB |
| 4 cards, 80x24 (minimal) |     55 | 5.6 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 250.3 µs (0.25 ms) |
| Tab focus cycling   | 228.7 µs (0.23 ms) |
| Scroll with 8 cards | 247.5 µs (0.25 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 3,339,699 bytes in 7,835 blocks
- Peak live: 1,258,333 bytes in 713 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               57 µs |
| 120x32   |               98 µs |
| 160x40   |              151 µs |
| 188x45   |              191 µs |

## Reprofile (Empty Draft Placeholder Fast Path) — 2026-02-13

Rebased branch commit: `0386a1bd0` (render empty draft placeholder without `tui_textarea` allocations).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                   | Allocs |  Bytes |
| ------------------------ | -----: | -----: |
| Empty (0 cards), 160x40  |     45 | 2.3 KB |
| 1 card, 160x40           |     48 | 3.3 KB |
| 4 cards, 160x40          |     55 | 5.6 KB |
| 8 cards, 160x40          |     63 | 6.6 KB |
| 4 cards, 188x45 (4K)     |     55 | 5.6 KB |
| 4 cards, 80x24 (minimal) |     67 | 5.8 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 247.4 µs (0.25 ms) |
| Tab focus cycling   | 226.1 µs (0.23 ms) |
| Scroll with 8 cards | 245.1 µs (0.25 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 3,357,827 bytes in 9,043 blocks
- Peak live: 1,258,333 bytes in 713 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               56 µs |
| 120x32   |               96 µs |
| 160x40   |              148 µs |
| 188x45   |              187 µs |

## Reprofile (Direct-Draw Filter Bar + Footer) — 2026-02-13

Rebased branch commit: `bf9ec8d98` (filter bar/footer direct draw + alloc-free key display).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                       | Allocs |   Bytes |
| ---------------------------- | -----: | ------: |
| Empty (0 cards), 160x40      |     52 |  6.3 KB |
| 1 card, 160x40               |     55 |  7.3 KB |
| 4 cards, 160x40              |     62 |  9.6 KB |
| 8 cards + 6 activity, 160x40 |     70 | 10.6 KB |
| 4 cards, 188x45 (4K)         |     62 |  9.6 KB |
| 4 cards, 80x24 (minimal)     |     74 |  9.8 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 252.9 µs (0.25 ms) |
| Tab focus cycling   | 235.0 µs (0.24 ms) |
| Scroll with 8 cards | 252.2 µs (0.25 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 3,768,875 bytes in 9,746 blocks
- Peak live: 1,258,333 bytes in 713 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               58 µs |
| 120x32   |               98 µs |
| 160x40   |              151 µs |
| 188x45   |              187 µs |

## Reprofile (Direct-Draw Draft Card Controls) — 2026-02-13

Rebased branch commit: `9a31464de` (draft-card direct-draw optimization).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                       | Allocs |   Bytes |
| ---------------------------- | -----: | ------: |
| Empty (0 cards), 160x40      |    124 | 34.1 KB |
| 1 card, 160x40               |    127 | 35.1 KB |
| 4 cards, 160x40              |    134 | 37.4 KB |
| 8 cards + 6 activity, 160x40 |    142 | 38.4 KB |
| 4 cards, 188x45 (4K)         |    134 | 37.6 KB |
| 4 cards, 80x24 (minimal)     |    145 | 29.1 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 254.8 µs (0.25 ms) |
| Tab focus cycling   | 233.4 µs (0.23 ms) |
| Scroll with 8 cards | 253.1 µs (0.25 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 6,613,617 bytes in 16,950 blocks
- Peak live: 1,259,307 bytes in 721 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               61 µs |
| 120x32   |              101 µs |
| 160x40   |              155 µs |
| 188x45   |              194 µs |

## Reprofile (Direct-Draw Task Cards) — 2026-02-13

Rebased branch commit: `973b2258d` (direct-draw optimization).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

<!-- markdownlint-disable MD060 -->

| Config                       | Allocs |   Bytes |
| ---------------------------- | -----: | ------: |
| Empty (0 cards), 160x40      |    200 | 58.9 KB |
| 1 card, 160x40               |    203 | 59.9 KB |
| 4 cards, 160x40              |    210 | 62.2 KB |
| 8 cards + 6 activity, 160x40 |    218 | 63.3 KB |
| 4 cards, 188x45 (4K)         |    210 | 62.8 KB |
| 4 cards, 80x24 (minimal)     |    217 | 44.8 KB |

<!-- markdownlint-enable MD060 -->

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 263.5 µs (0.26 ms) |
| Tab focus cycling   | 246.5 µs (0.25 ms) |
| Scroll with 8 cards | 258.5 µs (0.26 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 9,016,761 bytes in 24,559 blocks
- Peak live: 1,259,307 bytes in 721 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               66 µs |
| 120x32   |              107 µs |
| 160x40   |              160 µs |
| 188x45   |              201 µs |

## Reprofile (Post-Rebase) — 2026-02-13

Rebased branch commit: `d6872416c` (post-optimization).

### Per-Frame Allocation Counts (Steady-State Diff Frames)

From `just profile-tui-alloc`:

| Config                       | Allocs |    Bytes |
| ---------------------------- | -----: | -------: |
| Empty (0 cards), 160x40      |    203 |  58.9 KB |
| 1 card, 160x40               |    252 |  68.4 KB |
| 4 cards, 160x40              |    397 |  96.3 KB |
| 8 cards + 6 activity, 160x40 |    589 | 131.3 KB |
| 4 cards, 188x45 (4K)         |    397 |  96.8 KB |
| 4 cards, 80x24 (minimal)     |    348 |  66.2 KB |

### Responsiveness (Event-to-Render Latency)

From `just bench-tui -- event_to_render` at 160x40 with 4 cards:

| Action              |             Median |
| ------------------- | -----------------: |
| Character input     | 272.0 µs (0.27 ms) |
| Tab focus cycling   | 254.5 µs (0.25 ms) |
| Scroll with 8 cards | 277.7 µs (0.28 ms) |

### DHAT Summary (100 Frames, 160x40, 4 Cards)

From `just profile-tui-heap`:

- Total: 12,421,018 bytes in 43,263 blocks
- Peak live: 1,259,284 bytes in 720 blocks
- End residual: 41,096 bytes in 76 blocks

### Differential Rendering (Frame 2+)

From `just bench-tui -- multi_frame_diff` with 4 cards and 3 activity entries:

| Viewport | Diff Frame (Median) |
| -------- | ------------------: |
| 80x24    |               71 µs |
| 120x32   |              111 µs |
| 160x40   |              166 µs |
| 188x45   |              207 µs |

## 1. Render Speed (Criterion Benchmarks)

### Full Render Timing (median, µs)

| Config              | 80x24 | 120x32 | 160x40 | 188x45 |
| ------------------- | ----: | -----: | -----: | -----: |
| 0 cards, 0 activity |    78 |    141 |    224 |    286 |
| 0 cards, 3 activity |    79 |    143 |    223 |    292 |
| 0 cards, 6 activity |    79 |    141 |    225 |    285 |
| 1 card, 0 activity  |    82 |    145 |    231 |    290 |
| 1 card, 3 activity  |    82 |    145 |    226 |    292 |
| 1 card, 6 activity  |    82 |    145 |    229 |    295 |
| 4 cards, 0 activity |    94 |    159 |    244 |    308 |
| 4 cards, 3 activity |    94 |    169 |    248 |    318 |
| 4 cards, 6 activity |    93 |    158 |    248 |    319 |
| 8 cards, 0 activity |    94 |    182 |    377 |    690 |
| 8 cards, 3 activity |   120 |    289 |    311 |    615 |
| 8 cards, 6 activity |   103 |    228 |    280 |    376 |

**Key finding**: Viewport size is the dominant factor. Going from 80x24 to 188x45
adds ~210 µs (3.6x) regardless of card count. The base cost (~222 µs at 160x40
with zero cards) comes from ratatui buffer allocation and fill, not TUI widget logic.

### Differential Rendering (Frame 2+)

Steady-state cost with 4 cards and 3 activity entries, measured on a persistent
terminal (diff path, not cold start):

| Viewport | Diff Frame |
| -------- | ---------: |
| 80x24    |      82 µs |
| 120x32   |     184 µs |
| 160x40   |     187 µs |
| 188x45   |     208 µs |

Diff frames are 15-25% cheaper than cold-start frames. The savings are modest
because ratatui's double-buffering already handles most of the optimization
internally.

## 2. Scaling (Linear vs Superlinear)

Card count vs render time at 160x40, 3 activity entries per card:

| Cards | Median (µs) |
| ----: | ----------: |
|     1 |         227 |
|     2 |         233 |
|     4 |         246 |
|     8 |         274 |
|    16 |         275 |
|    32 |         275 |

**Scaling is sub-linear** and plateaus at ~8 cards. Cards beyond the visible
viewport are not rendered, so adding more cards has negligible cost. No O(n^2)
algorithms detected.

## 3. Responsiveness (Event-to-Render Latency)

Full cycle: `handle_key_event()` + `render()` at 160x40 with 4 cards:

| Action              |           Median |
| ------------------- | ---------------: |
| Character input     | 268 µs (0.27 ms) |
| Tab focus cycling   | 247 µs (0.25 ms) |
| Scroll with 8 cards | 277 µs (0.28 ms) |

**Responsiveness is excellent.** All interactions complete in under 0.3 ms,
well below the 16.6 ms budget for 60 fps. Not a bottleneck.

## 4. Text Processing

| Function                | Clean text | ANSI-heavy | With truncation |
| ----------------------- | ---------: | ---------: | --------------: |
| `sanitize_display_text` |     124 ns |     118 ns |          628 ns |
| `sanitize_single_line`  |     175 ns |     154 ns |             n/a |

**Text processing is not a bottleneck.** Nanosecond-scale costs, ~1000x smaller
than a single render frame. ANSI-heavy text is actually slightly faster than
clean text (likely due to early-exit branch prediction).

## 5. RAM / Heap Allocations

### Per-Frame Allocation Counts (Steady-State Diff Frames)

| Config                       | Allocs |  Bytes | Note                |
| ---------------------------- | -----: | -----: | ------------------- |
| Empty (0 cards), 160x40      |    213 |  59 KB | Baseline            |
| 1 card, 160x40               |    272 |  69 KB | +59 allocs per card |
| 4 cards, 160x40              |    450 |  98 KB | Typical workload    |
| 8 cards + 6 activity, 160x40 |    687 | 138 KB | Heavy workload      |
| 4 cards, 188x45 (4K)         |    496 | 108 KB | Larger viewport     |
| 4 cards, 80x24 (minimal)     |    361 |  67 KB | Smallest viewport   |

Cold start (frame 0) is 2-7x more expensive: e.g. empty dashboard allocates
686 blocks / 401 KB on the first frame due to ViewCache population, theme
initialization, and initial layout computation.

The research document estimated 50-150 transient allocations per frame. **The
actual count is 213-687 per frame** — 2-4x higher than estimated. This is the
primary optimization target.

### DHAT Heap Profile: Allocation Hotspots

Top allocation sources across 100 frames with 4 cards and 3 activity entries
at 160x40 (total: 48,315 blocks, 12.6 MB):

| #   | Function                                |  Total Bytes |    Blocks | Per-Frame |
| --- | --------------------------------------- | -----------: | --------: | --------: |
| 1   | `render_tasks_grid`                     |     5,831 KB |    25,701 |     58 KB |
| 2   | `render_draft_card_with_visibility`     |     2,541 KB |     6,100 |     25 KB |
| 3   | `render` (top-level)                    |     1,031 KB |     2,965 |     10 KB |
| 4   | `build_control_box`                     |       342 KB |     4,500 |      3 KB |
| 5   | `InlineAutocomplete::with_dependencies` |       267 KB |         4 |      3 KB |
| 6   | `truncate_to_width`                     |        36 KB |     2,000 |     360 B |
| 7   | `KeyMatcher::fmt` (keybinding display)  |        22 KB |     1,400 |     217 B |
| 8   | `render_filter_bar`                     |        12 KB |       900 |     117 B |
| --  | **Ratatui Text/Line/Span conversions**  | **1,064 KB** | **9,600** | **11 KB** |

**DHAT summary**:

- Total: 48,315 blocks / 12.6 MB over 100 frames (~483 allocs/frame, ~126 KB/frame)
- Peak live heap: 1.25 MB (594 live blocks at peak)
- End-of-run residual: 41 KB (76 blocks) — no significant leaks

## 6. Identified Optimization Opportunities (Ranked by Measured Impact)

### High Impact

1. **`render_tasks_grid` allocations** (58 KB/frame, 257 allocs/frame)
   The #1 hotspot. Creates ratatui `Text`/`Line`/`Span` objects from `String`
   every frame for all visible cards. Most of these are format strings that
   could be cached when the underlying data hasn't changed.
   - Fix: Cache rendered `Text`/`Line` objects per card; only rebuild on mutation.

2. **`render_draft_card_with_visibility` allocations** (25 KB/frame, 61 allocs/frame)
   Rebuilds the entire draft card UI unconditionally every frame.
   - Fix: Cache the rendered draft card and only rebuild when the draft state
     changes (user input, model selection, etc.).

3. **Ratatui text conversions** (11 KB/frame, 96 allocs/frame)
   Every `String` → `Text`/`Line`/`Span` conversion allocates a new `Vec`.
   These are scattered across rendering functions.
   - Fix: Use `Cow<'static, str>` for static text, pre-allocate `Line`/`Span`
     objects for repeated content.

### Medium Impact

4. **`build_control_box` allocations** (3 KB/frame, 45 allocs/frame)
   Rebuilds keyboard shortcut labels every frame. Keybindings never change
   at runtime.
   - Fix: Compute once at startup and store in `ViewCache`.

5. **`truncate_to_width` allocations** (360 B/frame, 20 allocs/frame)
   Creates new `String` objects for width-truncated text.
   - Fix: Use a pre-allocated scratch buffer or `Cow<str>`.

### Low Impact (No Action Needed)

6. **Text processing** — 118-628 ns per call, negligible.
7. **Scaling** — Sub-linear, no algorithmic issues.
8. **Event-to-render latency** — 0.25-0.28 ms, already excellent.
9. **Viewport size cost** — Dominated by ratatui's buffer management, not
   optimizable from the TUI layer.

## 7. Optimization Results

Optimizations applied in `tui-linux-dashboard-optimization` branch, measured
with `just profile-tui-alloc` (steady-state diff frames).

### Implemented Optimizations

| #   | Optimization                                                                                            | Scope                         |
| --- | ------------------------------------------------------------------------------------------------------- | ----------------------------- |
| 1   | **Event batching** — drain pending `rx_ui` / `rx_ev` events before rendering                            | `dashboard_loop.rs`           |
| 2   | **Single-pass `process_pending_task_events()`** — lock each mutex once, not twice                       | `dashboard_model.rs`          |
| 3   | **`Cow<str>` for `truncate_to_width()`** — borrow when text fits, allocate only on truncation           | `dashboard_view.rs`           |
| 4   | **`Cow<str>` for text_utils** — fast-path `strip_problematic_sequences()` and `strip_common_prefixes()` | `text_utils.rs`               |
| 5   | **Footer cache** — skip rebuild when `(focus_element, modal_state)` unchanged                           | `dashboard_model.rs`          |
| 6   | **Format hero card once** — pre-compute `format_activity_row()`, reuse for height + render              | `agent_session_view.rs`       |
| 7   | **Border/space string cache in ViewCache** — `ensure_strings()` + `get_border()`/`get_spaces()`         | `mod.rs`, `dashboard_view.rs` |
| 9   | **Remove no-op `update_active_task_activities()`** — skip per-tick mutex lock storm                     | `dashboard_model.rs`          |
| 10  | **Move `check_background_loading()` to tick-only** — skip 5 `try_recv()` per keystroke                  | `dashboard_model.rs`          |

Opt 8 (single geometry pass) was skipped — `compute_task_grid_geometry()` is
pure arithmetic with zero allocations; cost/benefit didn't justify the complexity.

### Per-Frame Allocation Counts: Before vs After

| Config                   | Before Allocs | After Allocs | Delta             |
| ------------------------ | ------------: | -----------: | ----------------- |
| Empty (0 cards), 160x40  |           213 |          203 | **-10 (-4.7%)**   |
| 1 card, 160x40           |           272 |          251 | **-21 (-7.7%)**   |
| 4 cards, 160x40          |           450 |          396 | **-54 (-12.0%)**  |
| 8 cards, 160x40          |           687 |          589 | **-98 (-14.3%)**  |
| 4 cards, 188x45 (4K)     |           496 |          396 | **-100 (-20.2%)** |
| 4 cards, 80x24 (minimal) |           361 |          347 | **-14 (-3.9%)**   |

### Cold Start Allocation Counts

| Config          | Before | After | Delta                     |
| --------------- | -----: | ----: | ------------------------- |
| Empty, 160x40   |    686 |   692 | +6 (+0.9%) — within noise |
| 4 cards, 160x40 |    N/A |   418 | —                         |
| 8 cards, 160x40 |    N/A |   612 | —                         |

### Event Loop Improvements (Not Captured by Allocation Counter)

The allocation counter measures only the `render()` path. These optimizations
reduce CPU work per event-loop iteration:

- **Opt 1 (Event batching)**: During rapid typing (10 keys in a burst), renders
  drop from 10 to 1 per burst — 10x reduction in render calls.
- **Opt 5 (Footer cache)**: Footer rebuilds drop from ~62/sec (every tick) to
  ~2-5/sec (only on focus/modal transitions).
- **Opt 9 (No-op removal)**: Eliminates N mutex lock() calls per tick (where N
  = number of task cards), previously running at 62 Hz.
- **Opt 10 (Tick-only background check)**: Saves 5 `try_recv()` calls per
  keystroke/mouse event.

## Reproduction

```bash
# Full benchmark suite (takes ~10 minutes)
just bench-tui

# Per-frame allocation counts
just profile-tui-alloc

# DHAT heap profile (produces dhat-heap.json)
just profile-tui-heap
# View at: https://nnethercote.github.io/dh_view/dh_view.html

# CPU flamegraph (requires perf access)
just flamegraph-tui
```
