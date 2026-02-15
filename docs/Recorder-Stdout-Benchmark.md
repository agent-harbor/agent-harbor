# Recorder Stdout Benchmark

This benchmark measures heavy stdout throughput and memory usage for:

- `ah agent record --headless`

It is intended to baseline the current implementation before stdout-path optimizations
(such as reducing copies/allocations in the PTY event pipeline).

## Workload

Default workload (Claude Bash-style stress shape):

- 1 GiB to stdout per iteration
- 10 iterations
- 10 GiB total

Producer command inside the recorder:

```bash
bash -lc 'for i in $(seq 1 10); do dd if=/dev/zero bs=1M count=1024 status=none; done'
```

## Command

```bash
just bench-record-stdout
```

Optional smaller/faster run while iterating:

```bash
just bench-record-stdout --runs 1 --iterations 2 --chunk-mb 256
```

## Output Artifacts

The benchmark writes artifacts to:

- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/suite.json`
- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/run-XX/rss_samples.tsv`
- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/run-XX/stderr.log` (only when non-empty)
- `.checkpoint/logs/record-stdout-bench/<date>-<time>-<pid>/run-XX/run.sh`

Metrics reported:

- wall-clock elapsed time
- throughput (GiB/s)
- peak RSS of the `ah` process (sampled from `/proc/<pid>/status`)
- last observed RSS before process exit (closer to a `ps -o rss` snapshot)

Optional flag:

- `--post-work-sleep-s <seconds>`: keeps the benchmarked process alive briefly after
  writing stdout so RSS can be sampled in a quasi-steady state before exit.

## Current Baseline (2026-02-15)

Commit: `62699bcd4`

Command:

```bash
just bench-record-stdout --runs 5 --iterations 10 --chunk-mb 1024 --timeout-s 1800
```

Artifact root:

- `.checkpoint/logs/record-stdout-bench/2026-02-15-2026-02-15-082637-1594498/`

Summary (5 runs, 10 GiB each):

- elapsed mean/median: `12.15s / 12.05s`
- throughput mean/median: `0.82 GiB/s / 0.83 GiB/s`
- peak RSS mean/median: `18.8 MB / 18.6 MB`
- last RSS mean/median: `18.8 MB / 18.6 MB`

Per-run:

| Run | Elapsed (s) | Throughput (GiB/s) | Peak RSS (MB) | Last RSS (MB) |
| --- | ----------: | -----------------: | ------------: | ------------: |
| 1   |       12.75 |               0.78 |         18.57 |         18.57 |
| 2   |       11.75 |               0.85 |         18.59 |         18.59 |
| 3   |       12.05 |               0.83 |         19.30 |         19.30 |
| 4   |       11.84 |               0.84 |         18.65 |         18.65 |
| 5   |       12.36 |               0.81 |         18.70 |         18.70 |
