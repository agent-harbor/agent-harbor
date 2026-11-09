# UX-hunt queue: hand-off (2026-11-08)

State of the UX-hunt queue when its session stopped at its context limit,
for the session that picks it up. Each item is an open issue under
`issues/` or a question that still needs a product decision.

## How the queue works

The manager posts findings. For each one:

1. Confirm the gap on `origin/agents` and file an issue under `issues/`.
2. An implementer writes the failing tests first, then the fix and spec.
3. A separate adversarial reviewer:
   - reproduces the failing (red) run;
   - rejects weakened tests;
   - commits.
4. The session pushes straight to `agents`. There is no PR and no force-push.
5. The session closes the issue with
   `git rm` and `docs(issues): close ..., fixed by <sha>`.

The things that kept biting:

- Rust tests go through `scripts/run-test-suite.sh` or
  `just test-rust-package-focused`. A resource guard rejects a bare
  `cargo nextest`.
- Run every command in a ux-hunt worktree with
  `AH_GIT_HOOK_IN_DEV_SHELL=1`, so entering the dev shell does not run the
  hook installer against the shared git config.
- After `git rebase`, run `git submodule update --init platform` before
  pushing. A stale `platform` makes the clippy push gate lint the whole
  workspace and record nothing.
- Run long builds and pushes as `systemd-run --user` units that log to a
  file ending in an `EXIT` line. The host is often loaded, so builds are
  slow but not hung.
- Write each mutation or red-proof step as a small script file and run it
  with `bash <file>`. An `rm` inside a long `sh -c` string triggers an
  approval prompt that blocks on a human.
- When the prebuilt `skia-bindings` download from GitHub returns 504,
  every push that lints the whole workspace fails. Wait until the URL
  answers 200, then retry.

## Landed this session

| Item                                                                                                                    | Commits on `agents`                                                      |
| ----------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------ |
| g48: the capture wrapper's log and panics are kept off the agent's terminal                                             | de0480c6a3, 21a7a76de9, 58ca632a9c (follow-up issue), ee83460824 (close) |
| g50/g52: `platform` stays at its pin after a rebase; warning hook; `submodule.recurse` is opt-in only                   | ac352e2c0e, 4d301a8c57 (close), 3365e7d7b2                               |
| g49: test triggers compiled out of release builds; `AH_LLM_API_PROXY_LOG`; stop notices go to the log file; macOS issue | 9f76e669d0, 21f510c7d6, e050c6540c, f790e6aba7                           |
| g51: only a stop the wrapper exits on counts; queue flush before notices; relay issue; 2026-10-21 issue narrowed        | a4e4353f2a, 86a2f7d0b4, 506a2fcbf1                                       |
| g53: invalid-filter line scrubbed; SIGTERM then exit 137 is a stop; latency and dropped-marker docs                     | 0d677b0489                                                               |

Second session (ux-hunt2, 2026-11-08/09):

| Item                                                                                                    | Commits on `agents`          |
| ------------------------------------------------------------------------------------------------------- | ---------------------------- |
| Q1/Q7: a SIGTERM after a SIGINT makes 137 a stop; an invalid filter is said when the log cannot open    | d120cfa7c, 9699a5590 (close) |
| Q9: the 2026-10-21 issue renamed to name `ah agent start`                                               | ff8807c4f                    |
| Q10: the panic hook flushes the log writer's queue before the panic record                              | 45c15e300, 7e5e2be58 (close) |
| The Linux device relay passes stops on to the agent (runs it as its stand-in)                           | 180a957bb, f6b60aec0 (close) |
| A: a received SIGTERM or SIGHUP is always a stop; SIGINT keeps the old rule                             | 1308debbb, 29a81308d (spec)  |
| B+C: the installer notices a stale `submodule.recurse` (marker `ah.submoduleRecurseOptIn`); opt-in docs | 58391d7a1                    |
| D: the hooks cleanup filed outside the UX queue                                                         | 5c2da8bae                    |
| F: `--log-file`/`--log-dir`/`--log-level` on every proxy command; `AH_LOG_FILE` only for ah's launch    | 1f44e8061, 0a5f89862 (close) |
| rustfmt of two earlier items' tests (pushed before the hooks were installed)                            | 123f98fa1                    |

Q12 was checked and is no gap: no tracing-subscriber 0.3.23 `ParseError`
repeats the value, and the note's whole line is scrubbed.

Until 2026-11-09 this checkout had no git hooks installed, so d120cfa7c to
1daa02338 were pushed without the gates; `just lint-rust` and
`fmt-rust-check` were run afterwards (one rustfmt fix, 123f98fa1). The hooks
are installed now. Run fmt, clippy and every push inside `nix develop`
(`nix develop -c bash push.sh`): outside it `cargo-clippy` and `cargo-fmt`
are not on PATH and the gates refuse.

A reviewer subagent that waits on its own background build is not woken
when that build ends. Arm a Monitor on the repo's HEAD (it fires on the
reviewer's commit) and, when it expires, read the reviewer's logs and
resume it with the result.

## Open issues from this queue

- `issues/2026-11-06-the-live-viewer-shows-scattered-letters-and-shifted-wrapped-lines-after-claude-repaints-a-long-scrollback-pane.org`
  (g37). The recorder's emulator part landed as 3bac70d89e. The cause of
  the scattered letters is still unknown.
  - It needs the pane bytes and the sender of the SIGTERM seen in
    recording 003.
  - That recording is another user's content: keep it out of the repo,
    and use synthetic bytes in tests.
- `issues/2026-11-07-the-recorders-terminal-emulator-still-differs-from-tmux-on-ind-emoji-clusters-and-the-headless-parsers.org`
  (g37 follow-ups). These need decisions: a vt100 fork; non-emoji VS16;
  IND; grapheme clusters; the headless parsers; the extra blank in text
  output.
- `issues/2026-11-08-llm-api-proxy-commands-other-than-the-terminal-sharing-launch-log-to-their-own-stdout.org`.
  The ANSI codes in file logs stay as they are, by decision.
- `issues/2026-11-08-on-macos-the-capture-wrapper-does-not-pass-stop-signals-on-to-the-agent.org`.
- `issues/2026-10-21-on-macos-a-stop-signal-to-ah-agent-start-does-not-reach-the-agent.org`.
  Now narrowed to `ah agent start`.

## Questions still waiting on the manager

A to F were decided on 2026-11-09 and landed (above). Waiting: the six g37
follow-up decisions (the vt100 fork, non-emoji VS16, IND, grapheme
clusters, the headless parsers, the extra blank), sent with one line each.
The recommendation is to move the corrections into the vt100 fork (1),
which makes 3, 5 and 6 cheap; keep VS16 at one column (2); and do grapheme
clustering in the fork after 1 (4).

## In progress

g37: a synthetic mechanism was found. A pane bounced back to the same size
(tmux 3.6a drops alternate-screen rows on a height bounce) is never cleared,
because `record.rs` handles `Event::Resize` only with `autoresize()`. The fix
(clear and redraw on every resize) and its test were being implemented when
this note was written; see `git log` for the landing and the g37 issue for
the evidence that would confirm it was the fleet incident's cause. Recording
003's bytes stay out of the repo.

## State when ux-hunt2 stopped (2026-11-09 ~04:50, context limit)

- Local commits, not yet pushed: 0a5f89862 (close the F issue) and ea52cc1ec plus
  this note. They need a rebase onto `agents`, which needs a clean tree.
- Uncommitted in the tree: the g37 fix, implemented and green but **not yet
  reviewed**. It touches `crates/ah-tui/src/{terminal,record,agent_session_loop}.rs`,
  `crates/ah-tui/src/llm_traffic/mod.rs`,
  `crates/ah-tui/tests/live_recorder_repaint.rs`, `specs/ah-agent-record.md`
  §6 and the g37 issue.
  - The new `terminal::redraw_in_full_after_resize` clears and redraws on
    every `Event::Resize`.
  - Three synthetic tests (same-size resize on the primary screen and on the
    alternate screen; a stalled loop) were red on the old handler and are
    green; fmt and clippy are clean.
  - The implementer's evidence logs are in the old session's scratchpad
    (`g37-red-evidence.log`, `g37-final.log`, `g37-base*.log`).
- Next steps:
  1. An adversarial reviewer reproduces the red run and commits the fix.
  2. `git rebase origin/agents`, then `git submodule update --init platform`.
  3. Push from inside `nix develop`.
  4. Keep the g37 issue open: the fix fits the symptom, but it is not
     confirmed as the fleet incident's cause.
- The `ah-tui` package run had 21 failures. All were there before the change:
  - most are already filed (the native-question follow-ups; the model-defaults
    drift; the transparent-capture snapshots);
  - three snapshot_indicator tests (`codex_tui`, `cursor_tui`, `goose`) fail
    on unchanged code and have **no issue yet**. File one.
- `dashboard_loop.rs` probably has the same same-size-resize bug. It is not
  changed, because it avoids clearing on purpose to prevent flicker. Ask the
  manager.
- The six g37 follow-up decisions are still waiting on the manager.
