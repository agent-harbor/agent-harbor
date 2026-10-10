# Loop-mode e2e agents read the developer's `~/.claude/CLAUDE.md` through the test root's ancestor directories

|             |                                                                                                           |
| ----------- | --------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                      |
| Recorded    | 2026-10-10                                                                                                |
| Observed in | agent-harbor `agents`, design-first M5 working tree (2026-10-09; the harness is unchanged at `a8ebf94ea`) |
| Area        | `tests/e2e-tests/loop-modes` (`hermetic_agent_env`), `scripts/run-test-suite.sh` (test temp root)         |

## Observed

The loop-mode harness runs the real `claude` CLI against `llm-api-proxy
test-server`, and the proxy records every request the agent sends. In the
capture of `speculative_research::test_a_real_fan_out_prunes_to_the_answered_direction_and_releases_the_rest`
(run under `just test-loop-modes` on 2026-10-09), the system prompt of all 12
recorded requests carries the developer's own global instructions:

```text
Contents of /home/zahary/.claude/CLAUDE.md (project instructions, checked into the codebase):

# User Environment

- macOS and Linux workstations, both managed by Nix (home-manager).
- Configuration files under `~/.config/` are often read-only symlinks
  into the Nix store. Do not attempt to write to them directly.
- Dotfiles source repo: `~/dotfiles` ...
```

The same requests show the agent's environment _was_ fenced as designed:

```text
Primary working directory: /home/zahary/.aht-15a866d7/run-149490/.tmp0PkVYF/agent-home/.cache/ah/git-worktrees/ah_151590_1791574922948580218_0_main
.../.tmp0PkVYF/agent-home/.claude/projects/-home-zahary--aht-15a866d7-run-149490--tmp0PkVYF-workspace/memory/
```

So `HOME` / `CLAUDE_CONFIG_DIR` point into the test's `agent-home`, and the
agent still read `/home/zahary/.claude/CLAUDE.md` — labelled as _project_
instructions, not user memory.

Skills did not visibly leak in this capture: the host's synced skills
(`~/.claude/skills/synced/.../{pdf,docx,pptx,xlsx,deep-research,...}`) appear
nowhere in it; the listed skills are ones Claude Code ships with.

## Expected

`tests/e2e-tests/loop-modes/src/lib.rs`, `hermetic_agent_env`, states the
contract: it is the one definition of "what it takes to run a real agent
against a mocked provider and touch nothing of the developer's", and its
comment names reading "whatever credentials and settings live there" as the
hole the fence exists to close. `docs/contributors/Designing-Automated-Tests.md`
§ "Core Principles", item 4 ("Deterministic by default") asks the same of
third-party agents. An agent under test must not receive instructions that
exist only on the developer's machine: they change what the agent does (here
they tell it about Nix and dotfiles), and they make a run on CI and a run on a
workstation different tests.

## Evidence

- The capture: `claude-.tmp0PkVYF.jsonl` from the run above (proxy request
  log; the strings quoted are from its request bodies). Not committed — it is a
  developer-machine artifact and carries the developer's instructions.
- `scripts/run-test-suite.sh` puts the per-worktree test temp root at
  `$HOME/.aht-<hash>` on non-Windows hosts unless `AH_TEST_TMPDIR_BASE` says
  otherwise (its header: "`$HOME/.aht-<hash>` elsewhere (`/var/tmp/.aht-<hash>`
  on Linux when HOME is too long for AF_UNIX socket paths)"),
  so every per-test directory — including the agent's workspace and its
  `agent-home` — is a descendant of the developer's home.
- Inferred, not instrumented: Claude Code loads memory files by walking from
  the working directory up towards `/` and reading `CLAUDE.md` /
  `.claude/CLAUDE.md` in each ancestor
  (<https://docs.claude.com/en/docs/claude-code/memory>). `/home/zahary` is an
  ancestor of the workspace, so its
  `.claude/CLAUDE.md` is read as a project file. Moving `HOME` does not move
  the ancestor chain, which is why the fence did not hold. The "project
  instructions" label in the capture is consistent with this and not with a
  `HOME` lookup.

## Suggested direction

Either root the agent's working directory outside the developer's home (a
temp root under `/var/tmp` for the loop-mode suite, which the wrapper already
falls back to for socket-path length; why `$HOME` is the default was not
investigated), or
find a supported way to stop the walk inside the test tree (none was looked
for). A regression test can assert that no recorded request contains the
text of a sentinel `.claude/CLAUDE.md` planted in an ancestor of the test root.

## Related

- `issues/2026-09-30-recorded-agent-request-fixtures-carry-personal-files.org`
  — the same class of leak in committed fixtures.
- `milestones/2026-10-01-design-first-product-development.milestones.org` M5,
  whose e2e produced the capture.
