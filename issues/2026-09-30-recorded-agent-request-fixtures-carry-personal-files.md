# Recorded agent-request fixtures carry the capturing developer's personal files

|             |                                                                  |
| ----------- | ---------------------------------------------------------------- |
| Status      | open                                                             |
| Recorded    | 2026-09-30                                                       |
| Observed in | agent-harbor `051cf9020` (`agents-to-dev-2026-09-30`)            |
| Area        | `llm-api-proxy` request recorder; agent-archive capture workflow |

## Observed

`crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/<tool>/<version>/request.json`
is one recorded request per agent release, committed so the mocked proxy can be
tested against the exact wire shape each version sends.

26 of the 49 committed fixtures — every `claude-code` capture and three `codex`
ones — contain content recorded from the capturing developer's machine:

- absolute `$HOME` paths (`/home/<user>/...`), in all 26;
- in 22 of them, the **complete text** of the developer's personal
  `~/.claude/CLAUDE.md` and of the `CLAUDE.md` of the private checkout the
  capture ran in, quoted into the captured first user message as
  `Contents of /home/<user>/.claude/CLAUDE.md (project instructions, checked into the codebase):`
  — their workstation setup, configuration-management choices, the path of
  their dotfiles repository, and the names of private local workspaces.

The leaked content sits in the recorded `system` blocks and `messages`. The
`tools` array — the only part of the body the committed
`agent-requests/<tool>/<version>/tools.json` archive is derived from — carries
none of it, so the archives the corpus exists to produce are unaffected.

Nobody wrote this content and nobody reviewed it: the capture is a recording,
and the recording is the artifact. What leaks is whatever the capturing machine
happened to hold, so the same capture on another machine leaks something else.

The corpus is not mirrored into `public-repo/` (`scripts/sync-to-public-repo.sh`
copies `ah-lib`, the docs site, the TypeScript REST client and the OpenAPI
spec, and nothing under `crates/`), so this is not currently a public leak. It
grows on a schedule: the agent version pins are refreshed regularly, and each
refresh can add captures.

## Expected

A committed test fixture contains only what the project intends to publish.
A recorder that writes fixtures must not carry personal content from the
machine that ran it.

**Not decided by any spec.** `specs/LLM-Request-Capture.md` and the capture
tool's own documentation specify what is captured and how it is canonicalized,
not what must not survive into a committed artifact. **Proposed**: the request
recorder refuses to write a fixture whose body carries an absolute home path or
a quoted instruction-file body; captures run outside `$HOME` so an agent's
ancestor walk cannot reach personal configuration in the first place; and a
test scans the committed corpus so the next capture cannot reintroduce it.

## Reproduction

```sh
# 22 fixtures quote an instruction file's body.
git grep -l -E '(CLAUDE|AGENTS|GEMINI)\.md \(project instructions' -- \
  crates/llm-api-proxy/tests/fixtures/recorded-agent-requests | wc -l

# 26 carry an absolute path into the capturing developer's home directory.
# (A broader `/home/[a-z]+` also matches the documentation placeholders
# `/home/user/project/file.txt` and `/Users/name` that two qwen and nine
# opencode fixtures legitimately quote from their own tool descriptions, so
# the scan has to distinguish a real account name from a placeholder.)
git grep -l -E '/home/zahary|/Users/zahary' -- \
  crates/llm-api-proxy/tests/fixtures/recorded-agent-requests | wc -l
```

## Investigation

The live capture is a manual step: a real agent is run against the scenario
mock backend, and the runtime capture path writes the request through
`llm_api_proxy::request_recorder`. The agent walks its ancestor directories for
instruction files — which is correct agent behavior — and sends their contents
to the model. The proxy records the request faithfully, and the recording is
committed.

Two routes put the agent somewhere it can see personal files:

- The documented manual recipe
  (`docs/contributors/recording-agent-archives.md`, "Capturing a fresh request
  body from a newly-installed CLI") does not say where to run the agent, and
  the committed `claude-code` captures were taken with its working directory
  set to a real checkout under `$HOME` — the recorded system prompt names
  `/home/<user>/ah/<workspace>/agent-harbor` as the primary working directory.
- The harness-driven path puts the workspace under `$TMPDIR`, and on Linux the
  shared test-suite wrapper `scripts/run-test-suite.sh` roots `AH_TEST_TMPDIR`
  at `$HOME/.aht-<hash>/run-<pid>` (it only falls back to `/var/tmp` when
  `$HOME` is long enough to overflow the 108-byte `sockaddr_un` limit). The
  harness fakes `HOME` for the agent, so today the walk from that workspace
  finds nothing — but only because this machine happens to have no
  `~/CLAUDE.md`. An ancestor chain that runs through a developer's home
  directory is one `~/AGENTS.md` away from the same leak.

`request_recorder` is the single funnel for every capture path, including
`just record-agent-archive` and `just capture-agent-request-fixtures`, which
makes it the one place a refusal rule covers all of them.

Two halves, and the second is what makes the first durable:

1. **The committed history.** Scrubbing it is a history rewrite, tracked in
   `codetracer-specs` `Planned-Work/Cleanup-Information-Leaks.md` §
   "Machine-Captured Personal Content", which records this instance as the
   motivating case for a new leak class.
2. **The recorder.** Without a harness fix a rewrite buys one clean window and
   nothing more, because the next capture reintroduces the leak. Refuse at the
   recorder, run captures outside `$HOME`, and gate the committed corpus with a
   test.

Open issues and the deleted-issue history were searched (`fixtures`, `capture`,
`CLAUDE.md`, `leak`, `personal`) after fetching `origin/agents`; no prior record
exists.
