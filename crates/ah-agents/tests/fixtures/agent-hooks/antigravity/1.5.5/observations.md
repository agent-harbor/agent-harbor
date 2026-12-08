# Antigravity CLI (`agy`) 1.5.5 — plugin hook registration observations (negative)

<!-- cspell:words ahprobe misrouted -->

Recorded 2026-12-06 on a Linux workstation. **Real `agy` binary**
(`google-antigravity-cli-1.5.5-6740358537805824`), **scripted backend**:
`llm-api-proxy test-server --agent-type agy` (agent-harbor-cli 0.6.20 build)
behind `llm-api-proxy raw-tls-mitm` as agy's `HTTPS_PROXY`, trusted through
`SSL_CERT_FILE` (a CA made for the run), routes as in
`tests/e2e-tests/acp-client-runs-scenario/tests/resume_from_ahr_matrix.rs`
(`AgyMock`): the three Cloud Code hosts with `backend=`, and
`antigravity-unleash.goog`, `oauth2.googleapis.com`, `www.googleapis.com`,
`play.googleapis.com` forwarded to the mock. Login: the synthetic token file
of `write_agy_login` (`~/.gemini/antigravity-cli/antigravity-oauth-token` plus
`cache/antigravity-keyring-unavailable`). `HOME`, `USERPROFILE` and `XDG_*`
pointed into a fresh temp directory; the agent's environment carried
`AH_AGENT_HOOK_SESSION=probe-session`. No real `~/.gemini` was read or written.

## Setup

- Plugin `$HOME/.gemini/config/plugins/ahprobe/` with `plugin.json` and
  `hooks.json` at the plugin root (`registration.plugin/`): `SessionStart`,
  `PreToolUse` (`matcher: "*"`), `PostToolUse` (`matcher: "*"`), `Stop`, each
  running `capture.sh <event>`, which saves stdin and the environment and
  answers `{"decision":"deny","reason":…}` for a `PreToolUse` whose payload
  contains `ah-deny-me`, else `{}`.
- Run 6 also had the user-level `$HOME/.gemini/config/hooks.json`
  (`registration.user-hooks.json`: `SessionStart`, `PreInvocation`,
  `PreToolUse`, `Stop`).
- `agy [--dangerously-skip-permissions] -p 'Run the two probe commands.'` in
  a git repository, scenario `scenario.yaml`: a title answer, then two
  `run_command` calls, `echo ah-deny-me && touch <out>/ran-deny-marker` and
  `echo ah-allowed && touch <out>/ran-allow-marker`.

## Runs (6 `agy` runs)

1. Backend misrouted (harness error): `Eligibility check failed … CANCEL`.
2. Scenario `runCmd` → the 0.6.20 mock sent `run_command` with `command`;
   agy refused it in tool validation ("missing properties 'CommandLine',
   'toolSummary', 'WaitMsBeforeAsync'"). No hook ran.
3. Native `run_command` args with `Cwd`: refused ("additional properties
   'Cwd' not allowed"). No hook ran.
4. Native args `CommandLine`, `WaitMsBeforeAsync`, `toolSummary`, with
   `--dangerously-skip-permissions`: exit 0, **both commands ran**
   (`ran-deny-marker` and `ran-allow-marker` created). **No hook ran**: no
   capture file, nothing in `env.log`.
5. Same without `--dangerously-skip-permissions`: exit 0 after the first
   call; agy's log shows `toolPermission=request-review` and
   `Tool confirmation … approved=false`, so the call was refused by agy's own
   permission flow in `-p` mode. **No hook ran** (not even `PreToolUse`
   before the confirmation).
6. As 4, plus the user-level `~/.gemini/config/hooks.json`: exit 0, both
   commands ran, **no hook ran** from either file.

In every run agy's log (`~/.gemini/antigravity-cli/log/cli-*.log`) says
`hooks_manager.go:53] loaded 1 named hooks from 1 hooks.json file(s)` (run 6:
`loaded 2 named hooks from 2 hooks.json file(s)`), and nothing else about
hooks: the plugin's `hooks.json` **is discovered**, but no handler of any
event (`SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `Stop`)
was executed in `agy -p`.

Side effect: agy recorded the discovered plugin as enabled in
`$HOME/.gemini/config/config.json` (`{"plugins": {"ahprobe": {"enabled":
true}, …}}`, `config.json.after-run`).

## Not measured (nothing fired)

- The payload shape (`hookEventName`, `conversationId`, `toolCall{id,name,args}`,
  `cwd`) — no payload was captured.
- The deny answer (`{"decision":"deny","reason"}`), the `{}` allow, exit
  status 2, and environment inheritance (`AH_AGENT_HOOK_SESSION`).
- Whether hooks fire in the interactive TUI (only `-p` was run).
