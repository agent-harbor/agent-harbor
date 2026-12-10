# Spec-vs-implementation audit: ah-top-6b (top-level `specs/N*.md`, `specs/O*.md`)

Session `xps-nixos:audit-ah-top-6b@audit-mgr`, 2026-12-10. Read-only audit of the
specs against the code and tests at `origin/agents` =
`180492580f716245a328e52dc36e073875986312` (cited `@1804925`). Nothing was built or run.
Every finding was checked against `issues/` and the shared claim ledger
(`audit-claim`) before it was filed.

Classes: OK, DIFFERS, MISSING, UNSPECIFIED, CONTRADICTS.

## Sections

| Spec | Lines | Status |
| ---- | ----- | ------ |
| Output-Modes.md | 54 | audited |
| One-Shot-LLM-Calls.md | 369 | audited |
| Notification-Routing.md | 1809 | pending |
| One-Click-Cloud-Launchers.md | 1318 | pending |
| OpenTelemetry-Observability-Export.md | 1322 | pending |
| Native-Session-Migration.md | 840 | pending |
| Named-Starting-Points.md | 496 | pending |
| Organizational-Context.md | 749 | pending |
| Organizations-and-Teams.md | 559 | pending |
| Negotiated-Access-Standard.md | 593 | pending |
| Outbound-Secret-Shielding.md | 432 | pending |

## Output-Modes.md

- OK: the four formats and two flavors, their CLI flags and defaults
  (`ah-domain-types/src/task.rs:446-605`); `nonInteractive` (CLI `--non-interactive`, REST
  `output.nonInteractive`); global `--json` sets `--output-format json` for `ah agent start`
  (`ah-cli/src/main.rs:1036-1039`). Without an ACP command, `flavor: ah` falls back to the native
  agent (`ah-core/src/agent_executor.rs:1008`).
- DIFFERS (medium): REST `output.strict` does not exist and is dropped silently →
  `issues/2026-12-10-post-api-v1-tasks-has-no-output-strict-field-so-a-strict-request-silently-falls-back.org`
- DIFFERS (low): REST `output.format` and `output.flavor` are required, with no serde default →
  `issues/2026-12-10-rest-output-format-and-flavor-are-required-though-output-modes-gives-them-defaults.org`
- DIFFERS (low): `--agent-ui-style` is case-sensitive and has no `"agent harbor"` alias →
  `issues/2026-12-10-agent-ui-style-rejects-the-case-insensitive-and-spaced-agent-harbor-aliases-the-spec-promises.org`
- Skipped as already claimed: the CLI `--strict-output-spec` is parsed and never read
  (ah-3p-b, `GitHub-Copilot-CLI.md:319`, `ah-cli/src/agent/start.rs:3935`).
- Not checked in depth: whether the direct launchers (`ah claude` …) honour global `--json` on a
  local launch. `agent_launchers.rs:3849` sets it only with a server target.

## One-Shot-LLM-Calls.md

Implementation: `crates/ah-llm-oneshot`, `ah-lib/agent-config/one-shot.toml`.

- OK: the inputs (other than `provider`), the typed failures and their codes (`failure.rs`), the
  tier → model lookup with `no_fast_model`/`no_tier_model` and no substitute, `no_one_shot_mode`
  for an agent with no row or below every row's version, the fresh scratch directory removed after
  the call, a closed stdin, its own process group killed at the deadline (SIGTERM, then SIGKILL),
  JSON answers validated against the schema and the raw text kept on `invalid_answer`, the schema
  file inside the work directory, Claude's `--safe-mode`, `--no-session-persistence` and
  `--tools ""`, the hold-out of Codex, Gemini CLI and agy, and the warm-session defaults
  (300 s idle, 20 turns) with `/clear` as the fresh-thread command.
- DIFFERS (medium): the spec's OpenCode, Grok and Cursor rows are not shipped and have no
  output reader →
  `issues/2026-12-10-the-shipped-one-shot-table-leaves-out-opencode-grok-and-cursor-which-the-spec-lists-as-first-rows.org`
- MISSING (low): no per-call `provider` input →
  `issues/2026-12-10-a-one-shot-request-has-no-provider-input.org`
- DIFFERS (low, latent): the warm-session key is not per user and purpose →
  `issues/2026-12-10-a-warm-one-shot-session-is-shared-across-users-and-purposes.org`
- Already recorded, not refiled:
  - the account is not reported (`OneShotAnswer.account` is always `None`), and there is no
    `auxiliary` role, `purpose` or `context` on the usage record →
    `issues/2026-12-09-a-one-shot-ah-launch-tells-its-caller-neither-the-serving-account-nor-why-it-found-none-and-cannot-be-tagged-auxiliary.org`;
  - warm sessions run `--no-record` →
    `issues/2026-12-09-a-recorded-launch-gives-the-agent-no-input-from-a-pipe.org`;
  - the provider's type is lost →
    `issues/2026-12-09-a-launch-pinned-to-an-llm-provider-drops-its-api-style-so-the-proxy-cannot-convert-for-it.org`;
  - instruction files leak through Codex, Gemini CLI and agy →
    `issues/2026-12-09-a-one-shot-call-through-codex-gemini-cli-or-agy-carries-the-users-own-instruction-files.org`.
- In progress per plan, not counted MISSING: no crate links `ah-llm-oneshot` yet (the voice
  strategy 4 and router callers belong to VUC-T7b, `milestones/2026-11-21-Voice-Use-Cases.milestones.org`).
  The WebUI "Auxiliary calls" list in the LLM Request Viewer does not exist; it depends on the
  `auxiliary` tag above.
- Could not check: anything that needs a run (latency figures, the real harness behaviour).
