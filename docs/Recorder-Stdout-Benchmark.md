# Recorder Stdout Benchmark

This benchmark measures heavy stdout throughput and process RSS for two drivers:

- `ah-record`: `ah agent record --headless`
- `codex-sandbox-linux`: `codex sandbox linux`

## Tweet-Equivalent Workload Spec

Workload (exact command string):

```bash
for i in $(seq 1 10); do dd if=/dev/zero bs=1M count=1024 status=none; done
```

Spec details:

- 10 iterations
- 1024 MiB per iteration (1 GiB)
- 10 GiB total bytes written to stdout per run

## Commands

Agent Harbor:

```bash
just bench-record-stdout --runs 4 --iterations 10 --chunk-mb 1024 --timeout-s 1800
```

Pure Codex (same stdout producer workload):

```bash
just bench-codex-stdout --runs 4 --iterations 10 --chunk-mb 1024 --timeout-s 1800
```

Optional smaller/faster smoke run:

```bash
just bench-record-stdout --runs 1 --iterations 2 --chunk-mb 256
just bench-codex-stdout --runs 1 --iterations 2 --chunk-mb 256
```

## Output Artifacts

Each run writes:

- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/suite.json`
- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/run-XX/rss_samples.tsv`
- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/run-XX/stderr.log` (only when non-empty)
- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/run-XX/run.sh`

Check fidelity in `suite.json`:

- `params.iterations == 10`
- `params.chunk_mb == 1024`
- `results[*].bytes_total == 10737418240`
- `results[*].command` contains the exact loop above

Metrics reported:

- wall-clock elapsed time
- throughput (GiB/s)
- peak RSS of the benchmarked process (sampled from `/proc/<pid>/status`)
- last observed RSS before process exit

Optional flag:

- `--post-work-sleep-s <seconds>`: keeps the process alive after writing stdout so RSS can be sampled before exit.

## Latest Results (2026-02-17)

Commit benchmarked: `ede4bedd5`

### Agent Harbor (`ah-record`)

Command:

```bash
just bench-record-stdout --runs 4 --iterations 10 --chunk-mb 1024 --timeout-s 1800
```

Artifacts:

- `.checkpoint/logs/record-stdout-bench/2026-02-17-2026-02-17-082437-2156045/`

Summary (4 runs):

- elapsed mean/median: `17.76s / 18.81s`
- throughput mean/median: `0.58 GiB/s / 0.53 GiB/s`
- peak RSS mean/median: `27.8 MB / 27.3 MB`
- last RSS mean/median: `21.7 MB / 21.7 MB`

### Pure Codex (`codex-sandbox-linux`)

Command:

```bash
just bench-codex-stdout --runs 4 --iterations 10 --chunk-mb 1024 --timeout-s 1800
```

Artifacts:

- `.checkpoint/logs/record-stdout-bench/2026-02-17-2026-02-17-082554-2177836/`

Summary (4 runs):

- elapsed mean/median: `0.24s / 0.25s`
- throughput mean/median: `42.06 GiB/s / 39.67 GiB/s`
- peak RSS mean/median: `9.9 MB / 9.9 MB`
- last RSS mean/median: `9.9 MB / 9.9 MB`

Interpretation note:

- `codex-sandbox-linux` measures the Codex sandbox command path, not the interactive Codex TUI render loop.
