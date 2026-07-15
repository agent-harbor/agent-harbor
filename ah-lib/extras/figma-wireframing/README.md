# figma-wireframing — Agent Harbor Extra

The first-class, AH-provided **Extra** that bundles the Figma wireframing
setup: the official Figma Dev Mode MCP server, a `figma-pat` credential,
and the `figma-wireframing` skill. It is the motivating worked example of
the [Extras](../../../specs/Public/Extras.md) initiative — the setup a
user once wired by hand (an MCP entry, a token, a skill file, per agent
and per machine) collapses into one declaration.

## Contents

- `extra.toml` — the source-format-neutral Extra manifest.
- `skills/figma-wireframing.md` — the skill payload (a distributable copy
  of `ah-lib/skills/Figma-Wireframing.md`).

## Install

```sh
# 1. Seal the Figma personal-access token into the encrypted vault
#    (the repo never holds the token).
ah credentials add --service figma --credential figma-pat --kind bearer_token

# 2. Add this Extra to your default set (installable from the shipped dir).
ah extras add figma-wireframing --from ah-lib/extras/figma-wireframing
```

At launch `ah` translates the Extra into each agent's native format
(Claude Code `.mcp.json` + skills, Codex `config.toml`, …) and injects
the sealed `figma-pat` as the `FIGMA_API_KEY` env var — replacing the
plaintext `${FIGMA_API_KEY}` env reference the repo-root `.mcp.json` used
to carry. See _Migrating the Figma setup_ in
[specs/Public/Extras.md](../../../specs/Public/Extras.md).
