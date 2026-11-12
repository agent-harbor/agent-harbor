# LU-M5 lab measurements: the idle prompt of codex, grok, opencode and agy

The measurements behind the `idle_prompt` and `prompt_frame` fields of the
per-agent live-upgrade declarations
([Live-Upgrades.md § Per-agent declarations](../../Live-Upgrades.md#per-agent-declarations),
`crates/ah-agent-activity/src/declaration.rs`, `src/screen.rs`). Without a
measured prompt an agent's `ui` is unobservable, and its sessions reach no
checkpoint (`unobservable:ui`, OD-19 (c)).

## Setup (2026-11-08, nixos-ci-bare-004)

Each agent ran in a scratch home and workspace on a private tmux socket
(`tmux -L <name>`, `TMUX` unset, 120×40), against the scenario mock
(`llm-api-proxy test-server --agent-type <agent>`) with a one-turn scenario
whose only answer is `Lab reply.`. Every endpoint is `127.0.0.1` and every
credential a dummy, so nothing reached a provider. The agents were started
directly (not through `ah`): the prompt is the agent's own. The versions are the
declared tested ones: codex 0.165.0, grok 1.0.70, opencode 1.19.4, agy 1.3.5.

Per agent: the idle screen, a turn (`say hi`, with the Enter sent a second
after the text, because codex reads a burst of characters ending in Enter as a
paste), and a menu or picker over the prompt. The screens are the fixtures in
`crates/ah-agent-activity/tests/fixtures/idle-prompts/` (local paths replaced).
The configurations that worked:

- codex: `CODEX_HOME` with `config.toml` (a `mock` provider, `wire_api =
  "responses"`, `approval_policy = "never"`, the work directory trusted). Its
  app-server daemon outlives the TUI and keeps a socket keyed by the home, so a
  scratch home removed while the daemon lives makes the next start fail with
  "app-server control socket is already in use"; end the daemon first.
- grok: `GROK_HOME` with `config.toml` (`[ui] yolo`, `[endpoints]
  models_base_url`, a `[model."grok-4.7"]` entry with the mock as `base_url`).
- opencode: the XDG directories under the lab and a project `opencode.json`
  with an `@ai-sdk/openai-compatible` provider. The first draw takes about 15 s.
- agy: `HOME` with the two placeholder login files, and, to skip the
  onboarding dialogs, `cache/onboarding.json` and `settings.json` as
  `ah-agents` seeds them (`toolPermission`, `trustedWorkspaces`).

## Results

| Agent | `idle_prompt` | Frame | What the idle screen shows |
| ----- | ------------- | ----- | -------------------------- |
| codex 0.165.0 | `›` | `Bare` | `› Ask Codex to do anything` (placeholder) or `›` once empty, at the first column, above a footer. A submitted message is echoed as `› say hi`: the last such row is the input. The `/model` menu uses `› 1. GPT-6.1-Sol` rows, which are numbered options, so a dialog. |
| grok 1.0.70 | `❯` | `Boxed` | A `╭──╮` box, `│ ❯ …│`, and a `╰── grok-4.7 · always-approve ─╯` row directly below. The history echoes `❯ say hi` indented and unboxed. |
| opencode 1.19.4 | `┃` | `BarBlock` | No glyph: a block of `┃` rows (the placeholder `Ask anything…` on the home screen) whose last row, `┃  Build · <model> <provider>`, sits on a `╹▀▀▀` edge. The message bubbles use `┃` too, but no `╹▀` edge below them. |
| agy 1.3.5 | `>` | `Ruled` | `>` at the first column between two full-width `────` rules, above `? for shortcuts`. The history echoes `> say hi`. Its dialogs use the same `>` pointer (the model picker's `> gpt-6-astra (current)`, the settings error's `> Exit and fix manually`) without rules around them. |

## Reproducing

`lab/idle-prompt-lab.sh` and `lab/lab_pids.py` are the harness used (`AH_LLM_API_PROXY_BIN`
names the mock binary; `LAB_ROOT` the scratch directory).

## Limits

- A slash-command picker in grok leaves the input box on screen holding the
  command, so it reads as the idle prompt. The picker is the person's own;
  agent-raised questions come from the recorder's question recognizer, which
  wins over the prompt. The same holds for any overlay that leaves the
  composer visible. opencode's command palette is captured
  (`tests/fixtures/idle-prompts/opencode-command-palette.screen`): it leaves
  the composer and its `╹▀` edge on screen with the palette's rows below, so
  the idle prompt requires at most four rows under that edge, as under the
  closing edge of the other composers.
- Measured 2026-11-09 (the declared versions), with a four-line draft
  (`tests/fixtures/drafts/`): Claude Code and agy draw the composer between two
  rules, so the draft's rows sit between them; grok's box grows with the
  draft; opencode's bar block grows upward of the model row; codex draws
  the continuation rows indented with no edge, directly above its footer.
  Slash popups (`/m`, `@`), codex's queued follow-up messages and Claude
  Code's agent list are drawn **above** the composer in all five, so they
  never add rows below it; the only screens measured with five or more rows
  below the first prompt row were multi-line drafts.
- The drafts (`read_screen_draft`) read only a prompt at the start of a row:
  grok's boxed and opencode's bar block drafts are reported unreadable, which
  is the safe side.
- agy's first-run onboarding (theme, terms) are dialogs without the prompt.
- Permission and question dialogs raised by the agent were driven on
  2026-11-09: see the milestone item "Negative screens" and
  `crates/ah-agent-activity/tests/fixtures/dialogs/`. A dialog that hides the
  composer leaves the echo of the submitted message as the last prompt-like
  row, so the input row must have at most four non-blank rows below it.
- amp stays unmeasured: its mock thread wire is missing
  (`issues/2026-11-08-the-scenario-mock-keeps-no-amp-threads-so-amp-resume-cannot-be-measured.org`).
