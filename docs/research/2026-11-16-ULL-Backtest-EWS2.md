# ULL Backtest over the EWS2 Recording (LOSS-X1)

<!-- cspell:ignore backtest rollover -->

Replay of Unspent Limits Loss ([LOSS-AREQ1](../../specs/Loss-Metrics.md#loss-areq1))
over the recorded proxy series 2026-11-02 08:50 to 2026-11-14 09:00 UTC
(`crates/ah-credentials/tests/fixtures/ews/proxy-account-series-2026-11-02.jsonl.gz`),
by the production detector (`ah_credentials::unspent_loss::detect_windows`) driven
by `ah_credentials::loss_backtest::replay_ull`. Regenerate with:

```sh
cargo run -p ah-credentials --features test-support --example ull_backtest
```

Account labels are the fixture's own opaque ids (`acct-NNN`). Cells: `NN%` unspent
share of a window that was not a loss, `_NN%_` a loss window, `L` limited, `?`
unknown (no reading that holds to the window's end), `U` unreachable. Weeks are
the two 7-day buckets of window ends, counted from the first end in the recording.

## Result

- Completed weekly windows (ended inside the recording, observed at least a day):
  **47**, as the recorded baseline.
- Loss windows at the 5% threshold: **4** of 47 (the recorded baseline since the
  manager's amendment LD-7, 2026-11-16; the spec first said 7). The baseline's 7
  are the windows that ended _below 100% and were never limited_ (end utilization
  0.69 to 0.99, 0.84 account-weeks unspent in all); three of those seven ended at
  96%, 97% and 99% used, so they leave 4%, 3% and 1% unspent, under the threshold.
  The four loss windows leave 0.31, 0.22, 0.15 and 0.08 unspent (0.76 account-weeks);
  0.76 + 0.08 = 0.84 is the baseline's total. The recording and the baseline agree:
  7 of 47 ended below 100% and never limited (any unspent share), 4 of 47 at the 5%
  threshold.
- Unreachable windows: **0**. The recording carries no account standing and no 403
  fault; its only health evidence is the `healthy` gauge, which has no 0 sample for any account. The figure without the unreachable windows therefore
  equals the figure with them (4 of 47), and no window was invented as unreachable.
- Limited windows: **40**, as in the baseline, and no window is `unknown`. One of the 40
  (acct-011) was last read more than six hours before its end; a limit recorded in the
  window holds to its end without a fresh reading ([LOSS-AREQ1](../../specs/Loss-Metrics.md#loss-areq1),
  decision LD-12 of 2026-12-24). Until then the detector applied the freshness rule first
  and reported 39 limited and 1 `unknown`.

Unspent in loss windows: 0.7600 account-weeks.

| account         | week 1 | week 2 | loss |
| --------------- | -----: | -----: | ---: |
| claude:acct-025 |      L |  _31%_ | 0.31 |
| claude:acct-009 |      L |  _22%_ | 0.22 |
| claude:acct-015 |  _15%_ |      L | 0.15 |
| claude:acct-010 |      L |   _8%_ | 0.08 |
| claude:acct-001 |      L |        | 0.00 |
| claude:acct-002 |      L |      L | 0.00 |
| claude:acct-004 |      L |      L | 0.00 |
| claude:acct-005 |      L |        | 0.00 |
| claude:acct-006 |      L |      L | 0.00 |
| claude:acct-007 |      L |      L | 0.00 |
| claude:acct-011 |      L |        | 0.00 |
| claude:acct-013 |      L |     4% | 0.00 |
| claude:acct-014 |      L |        | 0.00 |
| claude:acct-016 |      L |        | 0.00 |
| claude:acct-017 |      L |        | 0.00 |
| claude:acct-018 |      L |      L | 0.00 |
| claude:acct-019 |      L |        | 0.00 |
| claude:acct-020 |      L |        | 0.00 |
| claude:acct-021 |      L |      L | 0.00 |
| claude:acct-022 |      L |        | 0.00 |
| claude:acct-024 |      L |      L | 0.00 |
| claude:acct-027 |      L |      L | 0.00 |
| claude:acct-028 |        |      L | 0.00 |
| claude:acct-029 |      L |      L | 0.00 |
| claude:acct-030 |      L |      L | 0.00 |
| claude:acct-031 |      L |      L | 0.00 |
| claude:acct-032 |      L |        | 0.00 |
| claude:acct-034 |      L |     1% | 0.00 |
| claude:acct-035 |      L |     3% | 0.00 |
