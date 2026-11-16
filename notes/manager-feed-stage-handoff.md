# Hand-off: the production Manager feed stage (FM-AREQ36)

Written 2026-11-15 when this work moved off nixos-ci-bare-004 (the host now runs
the landing queue's gate). Step A is landed on `agents`; step B and the live
parity check are next. Authoritative text: `specs/Manager-Agent.md` FM-AREQ36
and `specs/Active-Proxy.md` § "Journal-feed turns (Manager proxy-fed
baseline)".

## The task

Operator decision 2026-11-14: Claude Code's Manager sessions use the proxy-fed
baseline. A baseline Claude Code session runs through the proxy; the proxy
answers every journal-feed turn itself with no model call; each event is a
native fork (`--resume U --fork-session`) of the baseline, on one pinned
account. Steps: (1) the spec, (2) the proxy feed stage in
`crates/llm-api-proxy`, (3) the host side with nixos-ci-bare-003:inbox5,
agreed through agent-upgrades.

## Done (on `agents`)

- `docs(manager)`: FM-AREQ36 in `specs/Manager-Agent.md`; Active-Proxy.md
  § Journal-feed turns made a production requirement.
- `docs(issues)`: `issues/2026-11-15-the-mitm-judges-an-inference-endpoint-on-the-raw-target-so-a-dot-segment-path-skips-shielding.org`
  (open; `POST /v1/messages/.` skips shielding and the spend gate).
- `feat(llm-api-proxy)`: the feed stage (step A).
  - `crates/ah-domain-types/src/manager_feed.rs`: `ManagerFeedSpec` (`role`
    baseline or fork, `baseline_conversation`, `state_dir`,
    `fork_margin_blocks` = 5, `never_warm`), `validated()`, the reply
    constants.
  - `crates/llm-api-proxy/src/manager_feed.rs`: `FeedStage` — header-only
    recognition (resolved upstream path `POST /v1/messages`,
    `X-Claude-Code-Session-Id` == baseline, no `X-Claude-Code-Agent-Id` by
    name), the per-baseline cache record (`<sha256(U)>.json`, 0600), warm-up
    accounting, the fork state file, `warm_body` (max_tokens 1, never with a
    thinking budget), `synthesize_feed_reply` (SSE or JSON).
  - `mitm.rs`: the stage runs after shielding and after the Q119 request
    observation, on HTTP/1.1 and HTTP/2; the warm call goes through
    `send_upstream_with_replays` and is recorded like a forwarded exchange,
    its ids in the ledger. A feed body it cannot read → 400, a turn it cannot record → 500,
    never forwarded.
  - Local placement: `llm-api-proxy raw-tls-mitm-launch --manager-feed <JSON>`
    (conflicts with `--remote-proxy`; an invalid spec fails the launch).
  - Fleet placement: capture-session request field `manager_feed`, persisted in
    `session.json`, records under the proxy's own per-device directory, pruned
    after 24 h; `UpstreamRequestHooks::manager_feed()`.
  - Tests: `crates/llm-api-proxy/tests/manager_feed.rs` (H1 and H2),
    unit tests, two cases in `tests/remote_account_selection.rs` (the fork
    follows the answered baseline's account; the fleet warm call is a recorded
    exchange). Adversarial review: two rounds, all findings fixed; final run
    70/70, six reverts each caught (7 failures), clippy and fmt clean.
  - The PoC (`manager_feed_poc.rs`, feature `manager-feed-poc`) is kept,
    test-only, for the part 4 measurement row.

- Platform pin: ah-domain-types now needs `thiserror` and `uuid`, which
  platform's `Cargo.lock` must list. The gitlink (and its five followers:
  flake.lock, the two contract oracles, OT8's sentences) moved to platform
  `a401f1e` = the previous pin `1e8ea3c` plus those two lines, published as
  platform branch `pin/manager-feed-stage-lock`. Platform `agents` was ahead
  with an oq-core move agent-harbor has not taken yet, so it could not be the
  pin; it carries the same two lines as `8ec8983`. The next platform bump
  moves to platform `agents` and drops the side branch.

## Known gaps (recorded in the spec or here)

- No launcher sets the spec yet (spec: ☐ pending) — step B.1.
- The warm call has no overload absorption beyond `send_upstream_with_replays`.
- `requests.jsonl` lines carry no id, so a ledger warm-call entry links to the
  exchange by request/exchange id only.
- The real Claude Code binary has not yet run against the stage — step B.2.

## Next: step B (one change, failing test first, revert check, reviewer)

1. **`ah agent start --manager-feed <JSON>`** in `AgentStartArgs`
   (`crates/ah-cli/src/agent/start.rs`), validated at launch; an agent other
   than Claude Code is refused (the stage reads Anthropic Messages only).
   - Local: `with_manager_feed_args` beside `with_monitor_bootstrap_args`
     (`crates/ah-cli/src/agent_launchers.rs`) splices the flag before `--`.
     A launch with no capture wrapper must FAIL (not the bootstrap's
     fail-open): a baseline without its stage would make model turns.
   - Fleet: `RemoteLlmProxyLaunch::with_manager_feed` →
     `CaptureSessionParams.manager_feed` (skip if none,
     `crates/ah-cli/src/llm_proxy_client.rs`), set where start.rs calls
     `with_continued_native_session`. The Q119 fallback that retries without
     `continues_native_session` must not drop `manager_feed`; a proxy that
     refuses it fails the launch.
   - `ah claude` (`prepare_recorded_launch`): pass it through if clean,
     otherwise say only `ah agent start` carries it.
2. **Real Claude Code prefix e2e** in
   `tests/e2e-tests/acp-client-runs-scenario/tests/manager_fork.rs`, without
   the PoC feature: `claude` under `raw-tls-mitm-launch --manager-feed`, routed
   to the scenario mock (as `scripts/measure_manager_fork_live.py`'s local path
   does). Baseline `--session-id U`, feeds `--resume U` (answered "Noted.",
   none reach the mock), fork `--resume U --fork-session` (reaches the mock,
   its messages start with the baseline's fed prefix), more feeds, second
   fork; the cache record advanced. Justify the mock in the header; `@tag e2e`.
3. **Measurement mechanism `proxy-fed-baseline-prod`** in
   `scripts/measure_manager_fork_live.py` (paths `local`, `fleet-local`): the
   `proxy-fed-baseline` flow on a stock proxy with `--manager-feed` (one
   state_dir per run); `report` reads warm calls from
   `<call>/mitm/synthesized-turns.jsonl`.
4. **Live parity check** with that mechanism
   (`--path fleet-local --account-file`), compared with the part 4 proxy-fed row in
   specs/Manager-Agent.md § Results (2026-11-14). Never print account names,
   tokens or keys.

## Host interface (proposal for inbox5, via agent-upgrades)

1. Per launch: `ah agent start --manager-feed '<ManagerFeedSpec JSON>'`. Off
   unless given. Local mode hands it to the capture wrapper; fleet mode puts
   it in the capture-session request (the fleet proxy ignores `state_dir`).
2. Baseline: the host picks a UUID U; first feed `--session-id U`, later feeds
   `--resume U`, role baseline. Each journal entry is a user turn. Every
   matching request is answered "Noted." (zero usage, `msg_agentharbor_feed_`
   id, `x-agent-harbor-synthesized: manager-feed`). The decision never reads
   content.
3. Fork per event: `--resume U --fork-session`, role fork, same U and
   state_dir. Every request is forwarded; its first turn tells the proxy how
   much of the baseline the provider cached.
4. Account: in fleet mode the baseline's capture session records U on its
   account before its turns are answered (Q119), and forks send
   `continues_native_session = U`. `--account` still forces one.
5. Warm-up is automatic: when more than 20 − margin blocks are uncached since
   the last fork or warm call, that feed goes upstream first with max_tokens 1.
6. Failures the host should handle: a feed turn the proxy cannot read is
   refused 400, one it cannot record 500 (never forwarded); an invalid spec
   fails the launch.

### What landed on the host side meanwhile

`1ce00e3c70 feat(manager): the managerFeed launch of the proxy-fed baseline`
(inbox-manager-session) answers the open question: the Manager host launches
each process as an ordinary task whose `agents[]` entry carries the setting
`managerFeed` = `{conversation, launch: start | resume | fork, stateDir}`
(`crates/ah-domain-types/src/manager_feed_launch.rs`). The REST executor
(`manager_feed_cli_args` in `crates/ah-rest-server/src/executor.rs`) checks
it is the Manager's own launch, of Claude Code, and passes `--session-id S`,
`--resume S` or `--resume S --fork-session` after `ah agent start`'s `--`.

It does not yet reach the proxy, so no launch has the feed stage. Step B.1
therefore becomes: `ManagerFeedLaunch` maps to a `ManagerFeedSpec` (`start`
and `resume` → role baseline, `fork` → role fork; `conversation` →
`baseline_conversation`; `stateDir` → `state_dir`), probably as a function in
`ah-domain-types` beside both types, and the executor passes it as
`ah agent start --manager-feed <JSON>` alongside the Claude Code arguments;
`ah agent start` then hands it to the capture wrapper or the capture session
as planned above. Agree that mapping with inbox5 through agent-upgrades
before building it; inbox5's interface review goes to this work's successor.

## Working notes

- Build memory-capped on shared hosts:
  `systemd-run --user --scope -p MemoryMax=10G -- env ...` with
  `CARGO_BUILD_JOBS=4 NEXTEST_TEST_THREADS=4` and `direnv exec . <cmd>`;
  never above 8 jobs or threads.
- The pre-push gate runs whole-workspace clippy (~20 min) and fails fast when
  `agents` moved (#688): fetch, rebase, retry.

## Step B.1 landed (2026-11-16, feed-stage2)

`ce4918ec7f` (on `agents`): the `managerFeed` launch reaches the proxy.
inbox5 confirmed the mapping (start/resume => baseline, fork => fork; a resume
is always a feed turn; one stateDir per conversation, forks included; margin
fixed at 5; `--strict-mcp-config` is inbox5's, to add after the `--` once this
is on `agents`).

- `ManagerFeedLaunch::to_feed_spec` and `ManagerFeedSpec::from_json`
  (`ah-domain-types`); one state-directory rule, `is_normal_state_dir`
  (absolute, no `.` or `..` segment, read from the text because
  `Path::components` hides `.`), shared by the spec and `from_settings`.
- `manager_feed_cli_args` renders `--manager-feed <JSON>` before the `--`; the
  flag is hidden on `CommonAgentFlags` and `AgentStartArgs`
  (`ah claude ... <prompt> --manager-feed J -- --resume S` parses).
- `ah-cli`: refused for any agent but Claude Code, for `--server` or
  `--api-base-url`, and for a devcontainer or VM sandbox. Local: spliced into
  the capture wrapper, and the launch fails with no wrapper
  (`with_manager_feed_args`). Fleet: `CaptureSessionParams.manager_feed`; the
  Q119 retry without the conversation is never taken for such a launch
  (`retries_without_continuation`); a launch that opens no capture session
  fails; a launch that joins a recorder's session opened without the spec
  fails (`joined_session_carries_manager_feed`); `prepare_recorded_launch`
  takes a `RecordedContinuation`.
- The executor refuses to relaunch a dormant session that carries `managerFeed`
  (`resumed_launch_inputs`): that relaunch is a plain native `--resume`.
- Review: one adversarial round; its findings (recorded launcher, `--server`,
  dormant relaunch, devcontainer/VM, `.` segment, bail cleanup) are fixed, and
  each fix's revert is caught by a test.

Not covered by a test of its own: the wiring in `agent/start.rs` (the three
local bails and their host-home release, the `with_manager_feed_args` call, the
fleet `.with_manager_feed`, the no-capture-session bail) and the
`prepare_recorded_launch` call site in `agent_launchers.rs`. The helpers they
call are tested; deleting a call leaves the tests green. Step B.2's e2e
(`manager_fork.rs`, through `ah claude`) is the natural place to cover it.

Landing: the queue pilot was not open to this session (no record store), so it
pushed `HEAD:agents` through the pre-push gate; two attempts lost the race
(`agents` moved during the 39-minute gate), the third passed.

Still to do: B.2 (real Claude Code 2.1.322 prefix e2e against the scenario
mock), B.3 (`proxy-fed-baseline-prod` in `scripts/measure_manager_fork_live.py`),
B.4 (live parity check, `--path fleet-local --account-file`, account pinned).
Working notes: run shell commands through a bash script file when a variable
holds a command (zsh does not word-split `$VAR`), read the full log of any
revert check before counting it, and read clippy output in full, not its tail.

## Steps B.2-B.4 landed (2026-11-16, feed-stage2's successor)

`b0f2c34bd1` (with a merge of `origin/agents`). Steps B.2 to B.4 are done, and
FM-AREQ36's observation is ☑.

- B.2: `tests/e2e-tests/acp-client-runs-scenario/tests/manager_fork.rs`, three
  tests driving the real Claude Code through `ah claude … --manager-feed <spec>
<prompt> -- <args>`. This is the inner command of the executor's
  `ah agent record -- ah claude …`; `ah agent start` takes no args after `--`.
  The spec and the args come from `ManagerFeedLaunch::to_feed_spec` and
  `cli_args`. The tests run on `claude-sonnet-5-5`, the Manager's model, which
  Claude Code sends with adaptive thinking.
  - Production shape: feeds are answered and warmed only when due. The fork
    carries exactly the fed journal; the reminders and the `system`-role
    environment entry are left out of the comparison. Fork 2 starts with
    fork 1's prefix.
  - Smallest margin (19, budget 1): each fork reproduces the last warmed feed
    request part for part. A string `content` is read as its one text block:
    Claude Code replays a turn as a string after sending it as blocks, and the
    provider caches across the two (seen live).
  - Refusals: capture off with `ANTHROPIC_BASE_URL` at the mock, and
    `ah codex`.
- The tests refuse any Claude Code but 2.1.322, which the dev shell now pins
  (see the next section), so no override is needed. Use fresh `ah` and `llm-api-proxy`:
  `test-rust-package-focused` runs whatever `target/debug` holds, so either
  build them first or use `just test-rust-package`.
- Bug found and fixed: an uncaptured, unsandboxed `--manager-feed` launch took
  the raw-exec path in `exec_agent_with_optional_request_capture`, past the
  capture check, so its feeds went to the provider. Also guarded: the
  unsupported-platform sandbox exec. Four reverts each fail a test (wrapper
  splice, exec-path guard, agent check, capture check).
- B.3: `proxy-fed-baseline-prod` in `scripts/measure_manager_fork_live.py`
  (local, fleet-local), tested by `just test-measure-manager-fork-live`.
- B.4: § Results (2026-11-16) in `specs/Manager-Agent.md`. The production stage
  gives 87.1% read share and 1,949 per event in steady state; the PoC gave 87%
  and 1,951. Continue forward gave 95.5% and 4,273. Each mechanism ran 3 times,
  12 entries, on one pinned account.
- Not covered: fleet mode end to end (`CaptureSessionParams.manager_feed` on
  the hub's proxy), and a warm call against the real provider: at 12 entries
  no feed came due.
- Adversarial review: one round. Its findings were fixed: the
  unsupported-platform exec, the refusal test reaching the mock, the full-text
  conversation comparison, and the `fed_locally` semantics.
- Working notes: on this host the session's command relay moves long commands
  to the background and reports exit 130. That is not a failure: watch the PID
  or a sentinel line written by the command itself, not the relay's echo of
  it.

## Dev shell pinned to Claude Code 2.1.322 (2026-11-16, approved by agent-upgrades)

`cffd334524`, preceded by `7ba0b90587`. The `claude-code-default` in
`nix/agent-versions.nix` is 2.1.322, the version the fleet runs (m4,
nixos-ci-bare-001, home-pc). 2.1.322 was added to the window with the vendor
manifest's sha256s, including the Windows mirror; nothing else rolled.

- Checked: `nix develop` puts 2.1.322 on PATH. The
  `claude-code-default-floor` and `claude-agent-acp-pinned-claude-code` checks
  build. In a plain dev shell, without `AH_TEST_CLAUDE`, the three
  manager-feed e2e tests pass.
- The commit hook `credential-switch-coverage` requires a credential-switch
  measurement for every pinned version. 2.1.322 was measured (fake accounts,
  loopback only) and behaves like 2.1.140-2.1.316, so the claude row of
  `agent-credential-switching/strategy.toml` now ends at 2.1.322. The range
  edges in `ah-credentials` and the `Claude-Code.md` table moved with it.
- `7ba0b90587` fixes the probe, not the product. 2.1.322 draws its
  folder-trust menu ("❯ No, exit" first) before it accepts keys. The probe's
  Down was dropped and its Enter quit the TUI, which recorded a bogus
  "no-model-request". Now it sends Down until the cursor moves.
- Next: fleet mode end to end, in a new session that agent-upgrades launches
  once pin 23 is on the hub.
