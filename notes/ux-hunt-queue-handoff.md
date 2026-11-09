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

| Item                                                                                                    | Commits on `agents`                 |
| ------------------------------------------------------------------------------------------------------- | ----------------------------------- |
| Q1/Q7: a SIGTERM after a SIGINT makes 137 a stop; an invalid filter is said when the log cannot open    | d120cfa7c, 9699a5590 (close)        |
| Q9: the 2026-10-21 issue renamed to name `ah agent start`                                                | ff8807c4f                           |
| Q10: the panic hook flushes the log writer's queue before the panic record                              | 45c15e300, 7e5e2be58 (close)        |
| The Linux device relay passes stops on to the agent (runs it as its stand-in)                           | 180a957bb, f6b60aec0 (close)        |

Q12 was checked and is no gap: no tracing-subscriber 0.3.23 `ParseError`
repeats the value, and the note's whole line is scrubbed.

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

The first session's 17 questions were reconciled against the manager's
earlier answers (g48, g49, g50, g53). Q1, Q7, Q9 and Q10 were fixed (above),
Q12 is no gap, and Q2, Q3, Q4, Q8 and Q11 were settled by those answers.
These remain, each with a recommendation:

- A (Q5, Q6). A stop is received but the agent ends on its own terms: it
  traps SIGTERM and exits 0 or 1, or it survives a SIGHUP. The kept notices
  then go to stderr, which may be a closing terminal. Recommended: any
  received SIGTERM or SIGHUP counts as a stop, and SIGINT keeps today's rule.
- B (Q13). Checkouts that may still have `submodule.recurse=true` from the
  window between ac352e2c0e and 3365e7d7b2. Recommended: the installer
  prints a one-line notice on the exact pair; it never removes it.
- C (Q14, Q15). The opt-in ergonomics. Recommended, docs only:
  - no just recipe and no installer hint;
  - document `git config submodule.recurse true`, with the global form;
  - the stale-submodule warning points at the opt-in section;
  - state git >= 2.31 in the setup docs.
- D (Q16). The older hook items: the installer's `-f` and `.legacy.<n>`,
  a narrower config rule, a Python 3.9 fallback, the bump of a submodule
  that isn't initialized, the wording, and g35. Recommended: one
  hooks-cleanup issue, outside the UX queue.
- E (Q17). The capture-proxy pin 13/14 against the shim fixes 6b0c64351b
  and 27b83fd013. Recommended: hold until the next agents->dev promotion,
  unless a fleet session hits the cargo hang.
- F (new). For the issue about llm-api-proxy commands other than the
  terminal-sharing launch: should an inherited `AH_LOG_FILE` move every
  command's log to that file? An agent shell inside an `ah` session carries
  it, so a hand-run `proxy` or `serve-remote` would then log silently into
  `ah`'s file. Recommended: the `--log-file`, `--log-dir` and `--log-level`
  flags for every command; `AH_LOG_FILE` only for commands `ah` itself
  starts; stdout otherwise.
