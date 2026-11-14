---
title: Model Selection
status: Draft
last_updated: 2026-10-31
---

# Model Selection

> **Status:** ✓ Implemented for the launchers that start a local agent CLI or
> an ACP bridge, for `ah ask`, and for the agent catalog and TUI/REST fallback
> agents, which list the agent's own `default`. Requested by the operator on 2026-10-31
> ("Change Agent Harbor, so it doesn't override the default when the user hasn't
> explicitly requested a model"); replaces the "Quality-first model defaults"
> policy.

## Rule

Agent Harbor selects a model for an agent only when the user asked for one.

When no model was requested, a launch carries no model argument and no model
setting. The agent then resolves the model itself, in the order its own
documentation gives: its configuration files, its environment variables, then
its built-in or account-dependent default. Agent Harbor never substitutes a
model of its own choosing for that resolution.

## What counts as a request

A model is requested when any of the following names one:

- an Agent Harbor model option (`--model`, or an agent-specific one such as
  `--claude-model`, `--codex-model`);
- Agent Harbor configuration that names a model for the launch;
- a custom LLM endpoint whose configuration names a model;
- the agent's own arguments after `--`
  ([Direct Launchers](CLI/direct-launchers.md) §"Arguments after `--`"). In that
  case Agent Harbor adds no model argument of its own, so two model arguments
  never meet on one command line.

The value `default`, and an empty value, mean no request.

## Where the rule applies

| Route                                                              | Without a request                                     |
| ------------------------------------------------------------------ | ----------------------------------------------------- |
| `ah <agent>` direct launchers and `ah agent start`                 | no `--model`; the agent chooses (one exception below) |
| ACP bridges (`--acp`, TUI ACP client)                              | no model selection call after handshake               |
| `ah ask` and the commands built on it (planning, research, review) | no `--model`; the CLI chooses                         |

A requested model that the agent or bridge cannot select fails visibly. It is
never replaced by another model.

## Exception: remote-proxy OpenCode

One launch still names a model without being asked. In remote mode, the LLM
proxy presents the selected account only on that account's own provider hosts
and refuses every other. OpenCode's own default on a fresh configuration is an
OpenCode Zen model, which the proxy would refuse, so the launch would fail
rather than use the agent's default. For that launch only, Agent Harbor passes
`<provider>/<built-in model>` for the account's provider, unless OpenCode's own
configured or remembered choice already belongs to that provider
(`ah-agents::opencode_model_for_provider`; decision Q106 of
[Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md)). An explicit
request, including `--model` after `--`, always wins.

## What remains of `model_defaults`

`ah-domain-types::model_defaults` still names models for the places where Agent
Harbor itself calls a provider or must display a name, and no agent CLI is
there to choose: the LLM API proxy's translation fallbacks, the voice and REST
fallbacks, and the labels in the agent catalog. These values do not reach a
native agent launch. `AH_MODEL_DEFAULT_<PROVIDER>` overrides them as before.

## Rationale

Users pick their default model in the agent itself (for example Claude Code's
`/model`, a settings file, or their subscription's default). A launcher that
adds its own `--model` makes that choice unreachable and can select a model the
account has no access to, or one the user did not want to spend on. Agent
Harbor is a wrapper around the agent, so it stays out of the choice unless told
otherwise.

## Amendments

- 2026-10-31: replaces [Configuration.md](Configuration.md) §"Quality-first model
  defaults", which had Agent Harbor inject a built-in model (`fable` for Claude
  Code) when neither Agent Harbor nor the agent's configuration chose one.
