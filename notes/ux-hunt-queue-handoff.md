# UX-hunt queue: hand-off (2026-11-08, updated 2026-11-10 twice, 2026-11-12, 2026-11-13 and 2026-11-14 twice)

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

Third and fourth sessions (ux-hunt4, ux-hunt5, 2026-11-09/10):

| Item                                                                                           | Commits                                                           |
| ---------------------------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| 1: one-row screen / wide-line panic                                                            | fork fb1bf65; def985f24, 0d30bdcea, fc9cabe97 (close)             |
| 2: DCH-moved VS16 cell closed as matching tmux's client (manager decision)                     | 50d2c07c3 (record), ab8c0ce23 (close)                             |
| 3: emoji cells written apart stay apart on replay                                              | fork 2f692e5; 134b09402, 7f3a85172 (new issue), 238b0b5ef (close) |
| 4: plugin frames draw a wide cell whole; spec rule first, shared `cell_symbol` with the viewer | a8374c055 (spec), 644effcff, 7d0adf8d7 (close)                    |

Item 3's fork change: the formatter never prints a joinable cell right
after the cell it would join (erase, print, reprint). A pair ending in the
last column defers its other cells until after all rows, and a pending
cursor there is reached by line feeds from a row above. Saving and restoring the cursor is only
the fallback, because tmux 3.6a restores a saved cursor into the last
column (found by the reviewer replaying output into tmux).

Fifth session (ux-hunt6, 2026-11-10):

| Item                                                                                           | Commits on `agents`                                    |
| ---------------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| 5: snapshots cut a frame line wider than the terminal now; one `snapshot_formatted`; SGR reset | 0607bcca3, 7ad7b218d (close)                           |
| 6: the cargo registry contract tells the shim's variables from inherited ones                  | 362c15aee, d5721d999 (close)                           |
| 7: a cluster completed in the last column of a wrapped row is replayed                         | fork 93f3159; 697a4ef01 (bump), d268a38db (close)      |
| 8: a row formatted on its own moves back with CHA, so snapshot lines keep their rows           | fork bdca3e6; 697a4ef01 (same bump), 78468c692 (close) |

Item 8 was found by item 5's reviewer. 697a4ef01 moves Cargo.lock, the
vt100 gitDeps rev and hash in `nix/packages.nix` and the copy in
`tests/cargo_registry_contract.py` together; `nix build .#ah` passed.
`nix flake prefetch --json "git+https://github.com/blocksense-network/vt100-rust?rev=<rev>"`
gives the gitDeps hash directly (it reproduced 2f692e5's hash exactly).

Known, not filed (recorded in the close messages): `Screen::rows_diff`
positions a row whose wrap state changes with an absolute move (upstream's
end-of-row redraw); nothing in agent-harbor calls it. A held last-column
cell moved mid-row by DCH cannot be rebuilt (the closed DCH-moved VS16
case). With no row above to reach a cursor waiting on a held cell's row,
the replay saves and restores the cursor, and tmux
restores it into the last column.

## Open issues from this queue

- `issues/2026-11-06-the-live-viewer-shows-scattered-letters-and-shifted-wrapped-lines-after-claude-repaints-a-long-scrollback-pane.org`
  (g37). Two parts have landed: the emulator part (3bac70d89e) and the
  redraw on every resize (7ed68b465). Keep it open: the fix fits the
  symptom, but it is not confirmed as the cause of the fleet incident.
  Recording 003 is another user's content; keep its bytes out of the repo.
- `issues/2026-11-09-snapshot-indicator-tests-for-codex-tui-cursor-tui-and-goose-record-no-snapshots-on-unchanged-code.org`.
- `issues/2026-11-08-llm-api-proxy-commands-other-than-the-terminal-sharing-launch-log-to-their-own-stdout.org`.
  The ANSI codes in file logs stay as they are, by decision.
- `issues/2026-10-21-on-macos-a-stop-signal-to-ah-agent-start-does-not-reach-the-agent.org`.
  Now narrowed to `ah agent start`.

## The g37 follow-ups (decided 2026-11-09, all landed)

Each landing went: issue, failing test, fix, separate reviewer, push. The
vt100 fork is blocksense-network/vt100-rust, branch `agent-harbor`, and is
pushed directly; it has no CI. To change it: commit in a clone, push, then
`cargo update -p vt100 --precise <rev>` in agent-harbor, **and** update
the vt100 entry of the cargo `outputHashes` in `nix/packages.nix` and its
copy in `tests/cargo_registry_contract.py`. Landings 1, 3 and 4 missed
that, and every Nix build of the CLI failed with a hash mismatch until
48a07b0ca fixed it. While testing, use
a temporary `[patch]` pointing at the clone, inside a script that restores
the tree. The spec for all of this is `specs/ah-agent-record.md` §7.2,
"Where the parser follows xterm".

1. Corrections moved into the fork; VS16 makes a real wide cell. Fork
   b6f1208, agent-harbor 7255edc55.
2. A non-emoji VS16 keeps one column; the spec records the difference
   from tmux. a8fa94b2b.
3. IND and NEL. VPR and HPR stay ignored, as tmux does. Fork 3c3986d,
   agent-harbor 963f6fe2e.
4. Emoji ZWJ, modifier and flag clusters in one cell. Fork 449605d (it
   adds `unicode-segmentation`, pinned at 1.12.0 for the fork's MSRV),
   agent-harbor 8dfc372d3.
5. The headless mirror, the follower snapshot and the attach repaint are
   tested against tmux. cadb09e81.
6. The viewer's dead narrow-VS16 heuristic is removed. ba4547a9a.

The umbrella issue (2026-11-07) is closed. The dashboard has no
same-size-resize bug: its full-area RGB background repaints every cell
(recorded in the g37 issue).

## Notes for the next session

- Most of the agent-harbor test run's time is spent in ah-cli. Its whole
  package takes more than 3 hours, mostly on unrelated server tests that
  each hit a 180 s readiness timeout. Use `-E` filters.
- For the crates that use vt100, these fail on unchanged code: ah-recorder
  `every_enumerated_settings_source_is_still_in_the_pinned_claude_code` and
  `test_enforcement_self_test_reports_veto_live`; in ah-tui, the
  model-default tests, `native_question_answer_followups` and the
  snapshot_indicator tests.
- Commit inside `nix develop` (`AH_GIT_HOOK_IN_DEV_SHELL=1 nix develop -c
git commit ...`). Outside the dev shell the clippy hook fails with
  "cargo-clippy is not on PATH". The hook runs clippy for about 5 minutes.
- Pushes race with other agents on `agents`. On a rejection, rebase (no
  conflicts so far) and amend the close commit's "fixed by" hash.
- Next in the queue: the open issues above, in the order listed.

### For the session after ux-hunt6 (2026-11-10)

- Next: the open issues above, from the g37 issue down. The snapshot,
  cargo-contract and last-column items are landed (table above).
- The vt100 fork's own tests run through agent-harbor's wrapper from the
  agent-harbor checkout:
  `nix develop -c env CARGO_TARGET_DIR=<own> scripts/run-test-suite.sh cargo nextest run --manifest-path <fork clone>/Cargo.toml`
  (`cargo test` is disabled in the dev shell, and the dev shell refuses to
  start outside the checkout).
- The pre-commit `cargo fmt` hook rewrites unformatted test code and
  refuses the commit; a script that commits several times in a row must
  stop at the first refusal.
- To compare against a second checkout of the vt100 fork, give it its own
  `CARGO_TARGET_DIR`. The shared one hands it the other tree's artifacts:
  cargo hashes both as root package `vt100 0.16.2` at `.`.
- More tests fail on unchanged code, checked at the old pin on 2026-11-10:
  - in ah-tui, `dashboard_integration_tests` (ds011_draft_card_text_entry,
    e2e_tui_analytics_screen_from_dashboard, settings_dialog_via_options_click,
    shift_enter_multiline_pty), `prd_input_tests`
    mouse::deselect_agent_enter_preserves_remaining_selection and
    `test_grok_monitoring_capability_full`;
  - in ah-cli,
    `direct_launch_is_listed_shown_logged_diffed_and_attached_through_the_hub`.
- A plugin PTY test in a git worktree needs `node_modules` linked in, or
  the plugin host cannot start.
- Shell waits: the anti-halt wrapper detaches a foreground `until` loop
  that runs too long. Wait on a Monitor instead.

Sixth session (ux-hunt7, 2026-11-10):

| Item                                                                                             | Commits on `agents` |
| ------------------------------------------------------------------------------------------------ | ------------------- |
| snapshot-indicator issue: three causes found; the Goose cause filed apart, fix awaits a decision | 04e5bd74f (issues)  |
| the scenario proxy's request log is kept on a snapshot-indicator failure                         | 0fcb21758           |

- **The queue's state.** The llm-api-proxy stdout-logging issue in the
  list above was already closed (b50a38729). g37 stays parked: its last
  step needs the fleet host's tmux settings and attach history, and the
  host is not named in the issue. On 2026-11-11 the manager answered that
  g37 stays parked until the incident recurs, as the operator decided.
- **Goose (issue 2026-11-10, the recorder does not find the agent's
  commands)** is a real recorder bug, and is now decided (the issue's
  "Decision (2026-11-11)"): snapshots follow the anti-halting monitor's
  definition of a command (a command-string shell the agent starts).
  Next: amend `specs/AHR-Event-Fusion.md` in its own commit, then the fix
  with its failing test and a review. This is the next item. A name-based classifier
  (`AgentProcessTree`) was written, made the cell pass, and was rejected
  by its reviewer: it misreads the command supervisor as the launcher, and
  it misses the stdin-prompt wrapper, `.ah-wrapped` and the capture
  wrapper under the supervisor. The fix should reuse the anti-halting
  monitor's specified agent-side rule (`AH_AGENT_LAUNCHED_BY`).
- **Cursor TUI** is still open in the 2026-11-09 issue: the scenario
  proxy's Cursor mock cannot parse cursor-agent 2026.09.28's BidiAppend
  (`unsupported protobuf wire type 7`) and decodes every shell result as
  `Failed { reason: "tool_result failure field 2" }`. It follows Goose.
- **Codex TUI is not a defect:** it fails only without
  `__NIXOS_SET_ENVIRONMENT_DONE` in the environment.
- **Run tests in a systemd unit with
  `--setenv=__NIXOS_SET_ENVIRONMENT_DONE=1`.** A `systemd-run --user` unit
  lacks that variable, so NixOS's `/etc/zshenv` resets an agent shell's
  PATH under the harness's isolated HOME. That fails any test whose agent
  runs a dev-shell tool (`python3`). Background Bash runs were interrupted
  with exit 130 mid-build, so units remain the way to run.
- **Cells that spawn `ah` need `just test-rust-package <crate> -E ...`.**
  `just test-rust-package-focused` does not rebuild the helper binaries, so
  such a cell runs a stale `ah`, whatever the tree says.
- **Getting the proxy's own log for one run:** add
  `--log-file <path> --log-level debug` to the harness's proxy spawn, in a
  script that restores the file. The proxy's stderr is discarded.

Seventh session (ux-hunt8, 2026-11-11 to 2026-11-12):

| Item                                                                                           | Commits on `agents`                                                     |
| ---------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| Goose: snapshots and spans follow the anti-halting definition of a command (operator decision) | 43aa1523c (spec), 06e0339e7 (fix), 73ccf53f6 (issue closed)             |
| #684: a takeover keeps a command inside its cgroup's caps (GitHub issue closed)                | 2a243a7d8                                                               |
| four crash-recovery tests expect orphans at pid 1 (filed, not fixed)                           | f4505e530                                                               |
| snapshot-indicator issue: the Cursor TUI cause re-examined                                     | f3665c57b                                                               |
| Cursor TUI: `--initial-input` waits for the agent's prompt (never-submitted prompt)            | `fix(recorder): type the initial input once the agent's prompt listens` |
| the PTY resource gate flags the attach-viewer test helper (filed, not fixed)                   | this commit                                                             |

- **The queue's state.** Next, on m1 (the operator's choice: 10 cores,
  build with 6 jobs; not m1-mini, m4 or m3): #686 (`ah ask` looks for
  `AgentHarbor.app`, the bundle is `Agent Harbor.app`; the name is in
  `electron-app/electron-builder.yml` and `nix/macos-app.nix`), the macOS
  capture-wrapper stop signals, then the 2026-10-21 macOS `ah agent
start` stop. g37 stays parked. The orphan-at-pid-1 issue (f4505e530)
  and the PTY-gate issue (2026-11-12) are not in the queue's order yet.
- **Cursor TUI: fixed.** The prompt was typed before Cursor read keys
  itself (the terminal echoed it and made its Enter a line feed) or
  before its composer listened. `--initial-input` now waits for a raw
  terminal and bracketed paste on (the composer turns it on when it
  mounts). The harness's fallback Enter fires after 15 s and can fire on
  an agent still on its first turn; it prints the screen when it does.
  The Claude config's 10 s submit delay and welcome-screen resubmit look
  like workarounds for the same cause and were left alone.
- **#686, read but not started.** The Electron bundle is `Agent
Harbor.app/Contents/MacOS/Agent Harbor` (electron-builder's default:
  `productName: Agent Harbor` in `electron-app/electron-builder.yml`,
  repeated in `nix/macos-app.nix`). The old `AgentHarbor.app` is still
  produced, but by `apps/macos/AgentHarbor`, the native Swift host of the
  FSKit extension: its `Contents/MacOS/AgentHarbor` is not Electron, so
  `ah ask` must not use it, though the issue suggests keeping the old
  name. The Windows candidates in `crates/ah-core/src/nodejs_interpreter.rs`
  drift the same way: `nsis.perMachine: true` installs `Program
Files\Agent Harbor\Agent Harbor.exe`, and the code looks for
  `AgentHarbor\AgentHarbor.exe`. Suggested shape: one product-name
  constant checked against the builder config by a test, and a pure
  candidate function over a list of Applications directories, so the
  issue's temporary-directory tests run on any host. m1 has 39 GB free
  (2026-11-12), not 60.
- **On this host the ah-tui test binary takes 30 to 45 minutes to build**
  at load 60 to 130, and the cargo-target prune after a run often removes
  enough that the next run rebuilds it: batch every run into one unit.
- **Goose fix's shape:** the placement the anti-halting monitor did
  (`LiveCommands`) is now `command_trace_bridge::command_placement`,
  shared by the monitor and the recorder's `AgentCommands` feed. A fork
  is recognised by its argv fingerprint only (all of a pid's reports are
  kept), because a process's reports spell its image differently.
- **#684's shape:** `AdoptedCgroup::adopt` nests the takeover's cgroup
  under the root's own cgroup and moves only processes in that cgroup; a
  root already inside an earlier takeover's cgroup gets none.
- **`systemd-run` expands `$` in its command line**: a test that runs
  `perl -e '<script>'` under it gets a rewritten script. Pass a script
  file.
- **Under a `systemd-run --user` unit, four ah-background-proc tests
  fail on unchanged code** (orphans go to the user manager, not pid 1):
  f4505e530.
- **`crates/ah-tui/src/record.rs` is close to the 1 MiB
  `check-added-large-files` limit.** Move a test module into `record/`
  when it grows (the OTel tests are in `record/passthrough_otel_tests.rs`).
- **The pre-push gate takes about ten minutes**, and `agents` moves in
  that time: push from a script that fetches, rebases and retries.
- **`fleet-campaign send` to agent-upgrades failed all session** with "a
  dialog or menu is open on agent-upgrades"; reports were left in the
  session's own pane.

Eighth session (ux-hunt9, on m1, 2026-11-12 to 2026-11-13):

| Item                                                                                            | Commits on `agents`                         |
| ----------------------------------------------------------------------------------------------- | ------------------------------------------- |
| #686: `ah ask` finds `Agent Harbor.app` / `Agent Harbor\Agent Harbor.exe` (product name pinned) | 42fb9c3076 (fix), f55fd1ac6a (docs)         |
| ah-agents failed clippy on macOS (`unused_mut` off Linux), refusing every macOS push            | 5a3067785f                                  |
| macOS capture wrapper passes stops on; `forward_signals` ported to macOS (watchdog)             | 346db36834 (fix), 52e7e5ef88 (issue closed) |
| Darwin's siginfo for a tty Ctrl-C and hangup measured (2026-10-24 issue)                        | 7b70acaf96                                  |

- **#686** is commented on GitHub, not closed (the manager decides when).
  Once a deployed pin carries 42fb9c3076, the `~/Applications/AgentHarbor.app`
  trampoline in m4's dotfiles (`ai-agents.nix`) can go.
- **Next: the 2026-10-21 issue (`ah agent start` on macOS).** Its code is
  written but not committed or compiled (m1 cannot build `ah-cli`, below).
  It is the patch `~/ah-cli-stops.patch` on m1 (sha256 `498cd746…`), made
  against 346db36834 (`git apply` it there). The change:
  - captures `AH_TREE_SIGNAL_SENDER` before the env scrub
    (`launch_tree_signal_sender`);
  - names it to the capture wrapper only
    (`name_tree_signal_sender_to_capture_wrapper`);
  - runs both stand-in sites on macOS through `run_as_stand_in_under`;
  - makes `launch_wait.rs` read the sender through the same accessor. Before,
    it read it after the scrub, so it never saw it.

  Tests: two unit tests in `start_tests.rs`, and
  `crates/ah-cli/tests/agent_start_stops.rs`. That file drives an interactive
  `ah agent start` with capture forced on: a SIGTERM to `ah` reaches the
  agent once, and a SIGKILL takes the wrapper and the agent. It needs `just
test-rust-package ah-cli -E 'binary(agent_start_stops) |
test(tree_signal_sender)'`: the full recipe, since the test needs
  `llm-api-proxy` and the shim next to `ah`. Nobody has run it yet. The
  interactive launch with stdin null is an assumption to confirm. Then a red
  run on the old code, a review, and closing the 2026-10-21 issue. Until it
  lands, `specs/LLM-Request-Capture.md` already says "On Linux and macOS each
  of them" for `ah agent start` too.

- **m1 cannot build `ah-cli`** within a 15 GB target: `cargo check -p
ah-cli --tests` alone passed 15.9 GB. Build it on a Linux host or a Mac
  with room. `llm-api-proxy` and `ah-proc-contain` fit (about 14 GB with
  both).
- **Darwin signal facts** (measured, recorded in the 2026-10-24 issue):
  - a `kill(2)`, a tty Ctrl-C and a tty hangup all arrive with `si_code`
    0 and `si_pid` set;
  - a hangup goes to the session leader alone while it lives.

  So on macOS only the supervisor's stop can be told apart, by its pid.
  `kill -INT <launcher pid>` with the command in the launcher's group is
  read as a Ctrl-C and not passed on (spec'd trade-off).

- **The watchdog's known limits** (reviewer, not fixed):
  - it holds copies of the launcher's file descriptors until the command
    exits. Closing them all risks EXC_GUARD on macOS;
  - the handshake's `pre_exec` stays on the caller's `Command`, so do not
    re-spawn one;
  - some test doc comments in `terminal_reservation.rs` still describe
    Linux's SIGINT forwarding.
- **Pushing from a macOS host:**
  - the dev shell's repro 0.2.17 refuses a divergent record store after
    the long clippy (issue db2b65744f). Push with the workaround in that
    issue: reset `.repro/records` `--keep` to `origin/latest` when its
    local-only commits are only this workspace's own lock records, then
    `repro ws lock`, then push. The scratchpad script did that in a loop;
  - a new `repro branch` workspace has no git hooks and no `.repro/records`.
    Run `nix develop -c bash scripts/install-git-hooks.sh`, `repro hooks
ensure --vcs`, and clone the record store;
  - `repro branch --unstable` fails in `~/ah/dev` on m1: the shared clones
    cache has stale commit-graphs for third-party codex, goose and cline,
    and the cline checkout's remote is named `cline`. Use `repro branch
<path> --unpublished=declared` from HEAD instead.

Ninth session (ux-hunt10, on m1, 2026-11-13):

| Item                                                                                     | Commits on `agents`                         |
| ---------------------------------------------------------------------------------------- | ------------------------------------------- |
| 2026-10-21: `ah agent start` passes stops on on macOS; supervisor pid survives the scrub | eb4e391ce9 (fix), abb555716c (issue closed) |

- **The fix** is ux-hunt9's patch, rebased, with rustfmt and two comment
  fixes from its reviewer. `tests/agent_start_stops.rs` failed on the old
  code (the agent got no SIGTERM; the wrapper outlived a SIGKILLed `ah`)
  and passes with the fix. Its interactive launch with stdin null works:
  the agent runs behind `llm-api-proxy`, not the stdin wrapper.
- **Left open**, recorded in the 2026-10-24 `si_code` issue: the
  adopted-row wait's read of the supervisor's pid has no test, because the
  macOS signal-origin reading never consults the sender while that issue
  stands.
- **Building `ah-cli` on m1 does fit**, if the build is narrow. The target dir is
  `~/.cache/ah/cargo-target/<hash>`, not `./target`. `just
test-rust-package` builds the workspace and all ~400 ah-cli test
  binaries, so instead run `cargo build -p ah-cli --bin ah -p llm-api-proxy
--bin llm-api-proxy`, then a separate `cargo build -p
ah-command-trace-shim` (a `--bin` filter drops the shim's cdylib), then
  `just test-rust-package-focused ah-cli --lib --test <name> -E ...`.
  That build adds about 8 GB. `ah-cli` clippy `--all-targets` takes the
  target to about 24 GB; shrink it afterwards with
  `scripts/prune-cargo-target-units.sh --target=<dir> --cap=12G
--min-age-minutes=30`.
- **The push** caught up by merge, as the db2b65744f issue advises, and the
  record-store race did not occur.
- **Then, on the manager's order (2026-11-14):**
  - **Snapshot-indicator issue closed:** b6c123e42e.
  - **PTY-gate issue closed:** 28c4f2aca4. It was already fixed by
    8e58d63d66, which left the issue file behind.
  - **Orphan-at-pid-1, fixed at the root:** a587f079bf (spec), c59aa508ce
    (fix), 91a45bbed0 (close). The tag sweep itself looked only at pid 1's
    children, so under any child subreaper (`systemd --user`, a container
    init) it never found an orphan. It now takes every same-user process
    whose environment names the session and whose parent's does not.
  - **The orphan fix's safeguards:** the scan stops with the sweep's budget,
    because an unbounded scan of every process's environment measured up
    to 5 s against the 250 ms startup budget. A sweep whose lease was
    rewritten mid-scan (a resume) signals nothing. These came from
    measuring and from the reviewer.
- **Linux red runs from m1:** use nixos-ci-bare-001 (the manager's choice,
  not home-pc). Put a fresh `repro branch <path> --unstable
--projects=agent-harbor` workspace in `~/ah/fixes/`, `git apply` the
  diff there, and run under `systemd-run --user --wait --pipe` for the
  subreaper case. Remove the workspace and its
  `~/.cache/ah/cargo-target/<hash>` (named in its `.ah-checkout`)
  afterwards.
- **Pushing from m1 needs 42 GiB free** (the cargo disk guard), and a
  clippy commit hook leaves the target at over 20 GB. Prune with
  `--cap=18G --min-age-minutes=0`, which removes least-recently-used
  units first.
- **`--account` label issue (2026-11-14, filed by mgr-fork-poc), fixed:**
  141650eed3, pushed as e7138669cd. A label `<agent>:<name>` (what
  `ah accounts list` prints) now names exactly that agent's account in
  every path:
  - the launchers check it and keep it, and send only the bare name to a
    capture session;
  - `ah agent start` narrows the lookup to it;
  - placed sessions check it and project that account;
  - `ah review` checks it in `resolve()`, before the detach decision.

  Another agent's label is refused before any side effect, saying why. The
  hub's capture-session refusal now carries its reason, cleaned of control characters. It took
  three reviewer passes, each of which found real gaps. Red and green ran on
  m1 and on nixos-ci-bare-001 (the Linux e2e in `remote_llm_proxy_e2e`).

  Left open, pre-existing: `ah review`'s policy check matches names only, so
  a permitted account named by its alias is refused.

- **m1 moved to pin 21 (repro 0.2.24)** while that fix was in flight. This
  checkout's git hooks had been written by repro 0.2.19, so every pre-push
  was refused as a contract mismatch, even inside `nix develop`. `repro
hooks ensure --vcs <checkout>` re-anchored them; any other m1 checkout
  made before the switch needs the same.
- **A fresh `repro branch` workspace on nixos-ci-bare-001 has no `platform`
  submodule.** Run `git submodule update --init platform` before building,
  or cargo fails to load the workspace manifests.
- **The queue's state.** The manager's next order is a macOS UX hunt on pin
  21 (m1 is switched):
  - launch each agent through `ai --ah-lite` (claude, codex, agy, cursor,
    grok, opencode);
  - use the Electron app's inbox Prev/Next and the status row;
  - file each rough edge as an issue, then fix them in queue order.

  It has not started; ux-hunt10 stopped at its context limit after the
  `--account` push. g37 stays parked.

Tenth session (ux-hunt11, on m1, pin 21, 2026-11-14): the macOS UX hunt

| Item                                                                                    | Commits on `agents`                                  |
| --------------------------------------------------------------------------------------- | ---------------------------------------------------- |
| the sessions sidebar's stale note quotes a 5xx's problem `detail` ("The server says: ") | 48aca0948d (fix), issue closed in 070fdf4c99's range |
| the dashboard paints its shell while the task list loads (Suspense + lazy accessors)    | 4f042b9399 (fix), issue closed after it              |

- **Hunt results.** `ai --ah-lite` launched claude, codex, agy, grok and
  opencode and each ran a task. `ai` has **no cursor launcher** ("Unknown
  agent: cursor", its list is agy amp claude codex gemini grok muse
  opencode) although `ah cursor` exists; it lives in `~/dotfiles/bin/ai`,
  so it is for the dotfiles owner. `ah cursor` stops at "Press any key to
  log in..." on m1 (not logged in; left alone).
- **Filed, not fixed.**
  - `issues/2026-11-14-get-api-v1-tasks-projects-every-task-before-it-takes-the-page.org`:
    `GET /api/v1/tasks?limit=50` took 5 to 9 s (sessions: 69 ms) because
    `list_tasks` projects the whole tenant history before `offset`/`limit`.
    Measure first. It is the cause of the slow dashboard.
  - Addendum to `2026-11-13-most-short-remote-proxy-launches-...`: a long
    interactive remote-relay claude session (7 min, ~20 requests) also has
    no `llm_usage` event, and the status row stays `$0.00` / `0% ctx` on
    every agent. The row cannot tell "silent source" from zero.
- **Not done.** The Electron app's inbox Prev/Next was not driven (only the
  WebUI's, which has the same buttons; Next opened a task page). Cards on the
  dashboard all read "ah claude: claude session", so sessions of one agent
  are indistinguishable there (not filed).
- **The WebUI chat-history routes return 503 on m1**: the macOS Keychain has
  not been asked to approve this ah build (`ah chat-history status` in a
  terminal, "Always Allow"). That is the operator's step; I did not run it.
- **How to run WebUI unit tests here:** `yarn install --immutable` once
  (30 s, inside `nix develop`), `just webui-build-libs`, then
  `nix develop -c bash -c "cd webui/app && yarn vitest run <file>"`. macOS
  `sed -i` needs `''`; use the Edit tool. `local-mode-shell.test.tsx` fails
  on unchanged code.
- **Pushes** went through `$TMPDIR/push.sh` (fetch, merge, platform
  submodule update, push, retry) under `nix develop`; no record-store trouble
  this time. The tmux session I used is gone.
- **Then (same day, the manager's order):**
  - **Tasks listing, landed:** f6c24ed0b7 (fix), ec9c39a855 (close).
    An unfiltered `GET /api/v1/tasks` pages before projecting. Left:
    `session_records_by_task` and `list_sessions_for_team` still read
    every session row of the tenant (rows only, no events or recordings).
  - **macOS clippy:** 28a82fc004 gates a Linux-only test import
    (`context_breakdown_counting.rs`). It had refused every macOS push.
  - **Usage-feed gap, device side, root cause found:**
    `issues/2026-11-14-a-held-recorder-lease-that-never-names-its-agent-...`.
    A recorder that holds the workspace's Claude lease and never names its
    agent (here an `ah claude` running since 2026-11-13) makes
    `other_recordings` report `unknown` forever. Every other recording of
    the checkout then reads its own sessions as `Unmapped`, follows no
    transcript, and gets no transcript usage, so the row shows `$0.00` and
    `0% ctx`. The fix gives an unnamed held lease a 30 s grace
    (`AGENTLESS_LEASE_GRACE`). **It did not land.** It is the patch
    `~/ah-lease-grace.patch` on m1 (sha256 `e8afd48ce00d…`, against
    28a82fc004). It adds the fix and the test
    `test_a_lease_that_never_names_its_agent_stops_blocking_others_after_the_grace`
    (red with the decision reverted, green with it, 13 nearby tests green).
    Its reviewer found two safety defects to fix first:
    1. First-seen times are keyed by path and never cleared. A later
       recording at the same lease path, or the empty instant inside
       `record_agent`'s truncate-then-write, is passed over without a
       grace. Clear the entry when the lease reads unheld or named, or key
       it by (path, inode).
    2. After the grace, an outer recording takes the sessions of a nested
       recording whose lease never names its agent. Before, it refused.
       The better shape: write the recorder's own pid into the lease when
       taking it. An unnamed lease whose recorder is not a descendant of
       this recording's agent can then be passed over at once; one whose
       recorder is a descendant stays `unknown`. Keep the grace only for
       leases that name nothing.
       Also: make the grace injectable (not `cfg!(test)`), add a negative
       nested test and a "nothing before the grace" check, and amend
       `specs/AHR-Event-Fusion.md` rule 3 in its own commit first (the
       reviewer's suggested text: "...for at most 30 s after this recording
       first sees that lease unnamed; past that, the lease is taken to belong
       to a recording that will never name its agent ... a recording that
       later holds the same lease gets a fresh grace"). The hub side of the gap (the proxy sent only an auxiliary
       record) stays in the 2026-11-13 issue.
  - **Lessons:**
    - `just test-rust-package-focused <crate> <filter>` builds every test
      binary of the crate and filled the disk (60 GB). Pass
      `--test <binary>` or `--lib`.
    - Never signal a process without walking the ppid chain from `$$`
      first. I SIGTERMed my own `ah claude` wrapper. Report leftover
      sessions to the manager instead.
  - **Leftover sessions to report, not touched:** many `ah claude`
    processes from 2026-11-07/08 and one from 2026-11-13 (it holds the
    empty lease) still run on m1.
- **The manager's decisions (2026-11-14):**
  - The empty lease was the finished ux-hunt10 session (pids 79103/81458),
    and the manager closed it. After that the lease had no holder, and a
    fresh `ai --ah-lite claude` showed `~$0.08 • ~$4.80/h` and `5% ctx`
    after one turn: the transcript fallback works.
  - **Keep the lease-grace fix with both reviewer points:**
    - clear the first-seen-unnamed time;
    - never let an outer recording take a nested recording's sessions.
  - An unnamed lease can still come from any session.
  - The Nov 7 and 8 `ah claude` processes are the manager's to handle;
    leave them alone.
- **2026-11-15 (ux-hunt12, m1):**
  - **Lease fix, landed** (spec 2c3d12d61e-equivalent commit "place sessions
    past a lease that names no agent", then the fix, pushed with
    `dd15510b26`): leases carry `recorder=<pid>` from acquire. An unnamed
    lease of a recorder inside this recording's agent stays `unknown`; any
    other recorder is passed over at once; a lease naming nothing gets an
    injectable 30 s grace, cleared when the lease reads unheld or named.
    Revert check: three positive tests red. A reviewer found no blocker; its
    torn-read point (stale `agent=` tail) is fixed by padding the write.
    Known, accepted: an older recorder's reader reads wrongly the new lease text
    as "names no agent" (mixed builds only); a recorder reparented out of
    its agent's tree reads as not nested.
  - **`ah session cost <id>`, landed:** a bare word that is no existing file
    resolves through `find_recording_for_session`; an unknown id says so.
  - **Disk:** my cargo target hit 29 GB and tripped the 42 GiB free-disk
    guard; I ran `just free-disk-space` on this checkout's own target only.
  - **Leftover `ah claude` sessions from Nov 7/8/13** are still the
    manager's to handle; I touched none.
- **Next:** the queue has nothing else open. g37 stays parked; the hub side
  of the usage-feed gap stays in the 2026-11-13 issue.
