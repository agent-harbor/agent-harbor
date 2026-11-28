# Screen-context runs on m4 (VMP-M6)

Single-stage runs of `../bench.py`. Each `.json` is the file the bench
wrote (`--out`), unchanged. Each `.txt` is the bench's console output from
its table on. The dev-shell output printed before the table was removed, and
the `wrote` line names the file here instead of the scratch path it was
written to. `../check_results.py` checks both against each other
(`../README.md`, "Running it").

Both runs were taken on m4 (Apple M4 Max, 16 cores, macOS 26.5.1) on
2026-11-03, under the m4 heavy lock, with the screen unlocked, 5
repetitions per stage. **m4 was not idle in either run.** Its 1-minute load
average was above the 4.0 bar the latency benches use. The operator asked
for the runs then, while the screen was unlocked. Wall times are upper
bounds. CPU time, OCR recall and token counts are the numbers to rely on.

| File                                                     | Command (in `screen-context/`)           | Time (UTC)        | 1-minute load                                                       | Operator step                                                                                                  |
| -------------------------------------------------------- | ---------------------------------------- | ----------------- | ------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| [`2026-11-03-m4-chrome.json`](2026-11-03-m4-chrome.json) | `bash run.sh --only chrome --out <file>` | 14:50:51–14:51:01 | 5.61 before (`uptime`); bench meta 5.6 at start, 5.3 at end         | screen unlocked                                                                                                |
| [`2026-11-03-m4-ax.json`](2026-11-03-m4-ax.json)         | `bash run.sh --only ax --out <file>`     | 14:53:05–14:53:08 | 4.75 before, 5.09 after (`uptime`); bench meta 5.1 at start and end | consent to read the focused windows of the running terminal, editor and browser; Accessibility already granted |

The bench reads its load after entering the dev shell, a few seconds after
`uptime` ran, so the two differ slightly.

What is stored. The Chrome run captures only a Chrome window the bench
opens itself, with a temporary profile, on a local page drawn from
`../../conductor/screen.py`. Its `example_summary` is that page's summary.
The AX run reads the operator's own focused windows. Its file holds only
timings, node and character counts, token counts, the app names, the AX
error and the focused element's role. It holds none of the text it read.
