# Figma Wireframing

> Universal skill for turning a product's **Website-IA** into wireframes
> in Figma, following the iterative visual-design loop in
> `guides/Visual-Design-Iteration.md` (create → render-to-image → review
> sub-agent → fix → repeat). The wireframe is the Website-IA made
> visual — no new claims (Claims firewall). Uses the product's
> `Marketing/Website-IA.md` + `specs/**/Design-System/` (tokens, briefs).
>
> **Research-grounded (2026-07-13).** The 2026 reality changed the
> tooling: **Figma's official Dev Mode MCP server now WRITES to the
> canvas**, not just reads — so the whole loop runs on vendor-maintained
> official tooling and the fragile community "talk-to-figma" socket
> bridges are now a fallback, not the default.
>
> **Packaging note.** This file is the skill payload of the
> `figma-wireframing` Extension (see `../extra.toml`). It is a distributable
> copy of `ah-lib/skills/Figma-Wireframing.md` — `ah`'s own skill catalog
> keeps the standalone file, while the Extension bundle carries this
> self-contained copy so it can be installed and shipped as one unit.

## 1. The recommended stack (three jobs)

| Job                             | Primary tool                                                                                                                              | Notes                                                                                                                                                                                                                      |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Read** existing copy + design | Official MCP `get_design_context` / `get_metadata` / `get_variable_defs`, or **Framelink `figma-developer-mcp`** (`get_figma_data`)       | Framelink is read-only, healthiest OSS (15k★), PAT-only — lowest friction for pulling prepared copy                                                                                                                        |
| **Create / modify** frames      | Official Figma MCP **`use_figma`** (runs Plugin-API JS: frames, text, auto-layout, variables), `create_new_file`, `generate_figma_design` | Vendor-maintained; **needs a paid Dev/Full seat**; Claude Code is in Figma's MCP catalog; write free during beta, credit-metered later                                                                                     |
| **Render for the review loop**  | **REST `GET /v1/images/:key?ids=<node>&format=png&scale=2`** (PAT) → fetch the PNG                                                        | The load-bearing piece. Deterministic, headless, scriptable, plugin-independent. URLs expire in 30 days → cache locally; honor `Retry-After` (Tier-1 limits ~10–20/min). MCP `get_screenshot` is a convenience alternative |

**Do NOT rely on a community bridge's `export_node_as_image`** — it round-trips base64 over a WebSocket and is documented as flaky. Use REST `/v1/images`.

## 2. Setup runbook

### 2a. Official Figma MCP (read + write) — the primary

- **Remote (recommended):** endpoint `https://mcp.figma.com/mcp`
  (streamable HTTP; `"type": "http"` in `.mcp.json`). No desktop app;
  broadest features; OAuth on connect.
- **Local desktop (org/enterprise):** Figma desktop → Preferences →
  Enable Dev Mode MCP server → `http://127.0.0.1:3845/mcp` (the old
  `/sse` is deprecated). Requires the desktop app.
- **Seat:** write (`use_figma`) needs a **Dev or Full seat on a paid
  plan** (View/Collab seats are capped ~6 tool calls/mo). Only
  MCP-Catalog-listed clients (Claude Code qualifies) can connect.

### 2b. Read complement + render — a Figma personal-access token (PAT)

- Create a PAT with **`file_content:read`** scope.
- **Vault-backed (Agent Harbor):** seal the PAT into the encrypted vault
  with `ah credentials add --service figma --credential figma-pat --kind
bearer_token`; the `figma-wireframing` Extension injects it at launch as
  the `FIGMA_API_KEY` env var — never a plaintext value in the repo.
- **Framelink read MCP** (optional, lowest-friction read):
  `npx -y figma-developer-mcp@<version> --stdio` with `FIGMA_API_KEY` in env.
  Pin a version the operator has reviewed: whatever package `npx` runs reads
  the PAT from its environment.
- **REST render:** the agent calls `GET /v1/images/:file_key?ids=…`
  with the PAT (via Bash/curl or WebFetch) to get frame PNGs for review.

### 2c. OSS write-bridge fallback (only if NOT on a paid Dev/Full seat)

Community plugin+socket+MCP bridges create frames on free accounts, at
the cost of setup friction and reliability:

- **gethopp/figma-mcp-bridge** — freshest (v0.0.17, Jul 2026); or
- **arinspunk/claude-talk-to-figma-mcp** — best Claude packaging (`.dxt`
  one-click, multi-agent queue, `set_auto_layout`/`set_typography`); PIN
  the version (open string-coercion schema bug #84).
  Setup: `bun run socket`, import the plugin manifest in Figma, then
  `join_channel` before issuing commands. Render still via REST `/images`.

### 2d. Effect

MCP servers load at **session start** — after editing `.mcp.json`,
**restart/re-approve** the session; the remote server prompts OAuth.
Confirm with a read call before writing.

## 3. The honest efficiency note — the HTML-first hybrid

For the _iterative loop itself_, a Figma write path is **not** the
fastest cycle. Generating semantic **HTML/CSS with design tokens +
Playwright screenshots** (Playwright MCP is already available:
`browser_navigate` → `browser_take_screenshot`) gives a sub-second,
deterministic, git-versioned create→render→review→fix loop where the
agent both edits and _sees_ first-class screenshots — versus the
multi-hop render round-trip. **Pragmatic hybrid (default recommendation
when speed matters):** iterate the wireframe in HTML/CSS+tokens, then do
a one-shot import into editable Figma layers via
**`@builder.io/html-to-figma`** (OSS, runs locally) or **html.to.design**
(a third-party plugin: give it only pages the operator has cleared to leave
the workspace). Reserve
pure Figma-native write for when edits must land back in a shared file,
operate on existing components/variants, or Figma itself is the
deliverable. (Since Figma is the chosen system of record, expect to end
in Figma either way — the question is only where the _iteration_ happens.)

## 4. The wireframing workflow (per product)

1. **Source the copy.** Prepared copy in Figma wins (e.g. CodeTracer), within the guardrails of § 5:
   pull it via the official read tools / Framelink. Otherwise derive from
   `Marketing/Website-IA.md` + `Product-One-Pagers.md` — never invent claims.
2. **Map page → frame.** One frame per Website-IA page, in
   conversion-spine order; frame name = page slug. Each frame: the _one
   job_ header, the _lead wedge_, the proof/artifact block, primary+
   secondary CTA, only traceable claims.
3. **Apply the design system** (tokens/theme e.g. `Theme-Light-Figma.md`,
   the relevant `*-Design-Brief.md`). Wireframe fidelity: layout +
   hierarchy + real copy first; polish second.
4. **Doctrine:** lead with the differentiated wedge; trust/pricing/proof
   are first-class frames; honest maturity labelled; Do-Not-Say holds.
5. **Iterate (the loop):** after each mutation, **render the frame(s) to
   PNG via REST `/v1/images`** → hand the images + the design brief +
   Website-IA to a **review sub-agent** → act on its text summary → fix
   at the token/component level → repeat. Batch all frames periodically
   for cross-screen consistency. Keep raw images out of the main context.

## 5. Guardrails

- The wireframe **arranges approved copy; it writes no new claim** (Claims
  firewall). Prepared Figma copy wins over re-derivation, but not over the
  approved sources: a prepared claim that `Marketing/Website-IA.md` no longer
  supports, or that Do-Not-Say forbids, takes the approved wording and is
  flagged in the review.
- One primary conversion per frame; segment per Website-IA; never delete a
  sibling page's load-bearing fact.
- Render via REST `/images`, not the bridge exporter. Cache PNGs (30-day
  URL expiry); honor rate limits.
- Community bridges move fast and break — pin versions; note grab's socket
  is unauthenticated (issue #163) — use a bridge only on files the operator
  has cleared for it, never on unreleased or private work.

## 6. Per-product starting point

Start with **CodeTracer** (prepared copy already in Figma): read the copy,
reconcile against `codetracer-specs/Marketing/Website-IA.md`, build the
frames, then iterate via the render→review loop. Then the other products
from their Website-IA page maps.
