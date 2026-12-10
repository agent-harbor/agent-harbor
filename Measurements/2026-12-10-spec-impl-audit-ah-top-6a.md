# Spec-vs-implementation audit: `specs/M*.md` (area ah-top-6a), 2026-12-10

Session `xps-nixos:audit-ah-top-6a@audit-mgr`. These are the top-level `specs/M*.md` files
of agent-harbor, audited against the code and tests at `origin/agents` @
`180492580f716245a328e52dc36e073875986312` (`18049258`). The other half of this area,
`specs/[N-O]*.md`, is ah-top-6b.

Method: read-only (`rg`, path-scoped `git log`, `git blame -L`). No builds or test
runs. Requirements marked Proposed/☐/Planned count as PLANNED and are not filed when
they are missing. Each finding was de-duplicated against `issues/`, milestone KNOWN GAPs
and audit-mgr's `audit-claim` ledger before it was filed.

Classes: OK (as specified) · DIFFERS · MISSING · UNSPECIFIED · CONTRADICTS.

## Sections

| Spec | Lines | Status | D | M | U | C | Issues |
|---|---|---|---|---|---|---|---|
| Model-Selection.md | 86 | done | 1 | 0 | 0 | 0 | 1 |

## Findings

### Model-Selection.md

- OK: no `--model` without a request (`ah-cli/src/agent/start.rs`, the `explicit_model`
  filter and `remote_proxy_model` exception); the remote-proxy OpenCode exception
  (`ah-agents/src/native_model_policy.rs::opencode_model_for_provider`); passthrough
  after `--` suppresses AH's model (`passthrough_selects_model`); the Codex adapter adds
  `--model` only when one is requested; `AH_MODEL_DEFAULT_<PROVIDER>` overrides
  (`ah-domain-types/src/model_defaults.rs`).
- DIFFERS (low): an agent-specific option set to `default` or empty shadows the general
  `--model` request instead of meaning "no request" →
  `issues/2026-12-10-an-agent-specific-model-option-set-to-default-discards-the-general-model-request.org`.
- Already claimed by 3p-a: `ah amp --model X` is ignored silently instead of failing
  visibly (Model-Selection.md:47).

## Could not check

