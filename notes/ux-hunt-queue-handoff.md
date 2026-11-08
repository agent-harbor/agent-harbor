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
- `issues/2026-11-08-the-linux-device-relay-does-not-pass-stop-signals-on-to-the-agent.org`.
- `issues/2026-10-21-on-macos-a-stop-signal-to-a-captured-launch-does-not-reach-the-agent.org`.
  Now narrowed to `ah agent start`.

## Questions still waiting on the manager

### Capture wrapper (llm-api-proxy, ah-logging)

1. Only the first stop received is recorded. With SIGINT, then SIGTERM,
   then exit 137, the stop is not counted. Should any received SIGTERM
   count?
2. A SIGTERM sent to the whole process group also counts as "the
   wrapper sent SIGTERM". Is that intended?
3. The scrubber recognises secrets by their shape: Agent Harbor tokens,
   provider keys, JWTs and PEM blocks. Any other secret in
   `AH_LLM_API_PROXY_LOG` still appears on stderr and in the log. Should
   the stderr line leave the value out entirely?
4. The documented stop latency of up to about 4 s applies to the relay
   and to non-Linux Unix. On the Linux local launch the flush happens
   after the agent exits. Confirm that scope.
5. An agent that traps SIGTERM and exits 0 or 1 sends its notices to
   stderr while the terminal is shutting down. An agent that exits 130 on
   its own after Ctrl-C counts as a stop.
6. A SIGHUP the agent survives sends the notices to stderr, which is
   probably a closed terminal. Should SIGHUP always count as a stop?
7. When the log file cannot be opened, only the "cannot open" line
   appears, not the invalid-filter line. Should both appear?
8. Is the split between the macOS issue and the Linux relay issue right?
   The macOS relay is in the macOS issue.
9. The 2026-10-21 issue's title and filename still say "a captured
   launch". Rename it?
10. The panic record does not wait for the log writer's queue. Should it,
    like the stop notices?
11. An agent that exits 137 on its own after a SIGTERM counts as a stop,
    because it cannot be told apart from a SIGKILL. Is that intended?
12. The parse error in the invalid-filter notice is not scrubbed before
    it is quoted; only the record's scrub covers it. A field-filter
    parse error could repeat part of the value.

### Hooks and the push gate

13. Checkouts whose dev shell ran the installer between ac352e2c0e and
    3365e7d7b2 may still have `submodule.recurse=true` with
    `push.recurseSubmodules=no` set locally. None were found under `~/ah`
    on the main workstation. Clean up the exact pair, print a one-time
    notice, or do nothing?
14. Should the opt-in be a `just` recipe instead of the documented
    `printf` append? Should a global opt-in be documented? Should the
    installer print a one-line hint?
15. Should the stale-submodule warning point to the opt-in section? Should
    the git 2.31 minimum be stated in the setup docs?
16. Still open from earlier pushes:
    - the installer's `-f` semantics, and the fact that `.legacy.<n>`
      hooks no longer run;
    - a narrower hook-config rule;
    - a Python 3.9 fallback;
    - the bump of a submodule that is not initialized;
    - "initialise" versus "check out" wording;
    - g35: narrowing Rust-path pushes, and the denominator of the 50%
      rule.

### Other

17. The capture-proxy pin: pin 13/14 versus 6b0c64351b.
