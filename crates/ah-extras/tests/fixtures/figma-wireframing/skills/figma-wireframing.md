# Figma Wireframing

> Universal skill for turning a product's **Website-IA** into wireframes in
> Figma, following the iterative visual-design loop (create → render-to-image
> → review → fix → repeat). The wireframe is the Website-IA made visual — no
> new claims. Derived from `ah-lib/skills/Figma-Wireframing.md` as the Extra's
> payload.

## The stack (three jobs)

- **Read** existing copy + design via the official Figma MCP
  (`get_design_context` / `get_metadata` / `get_variable_defs`).
- **Create / modify** frames via the official Figma MCP `use_figma` tool
  (runs Plugin-API JS: frames, text, auto-layout, variables).
- **Render** for the review loop via REST
  `GET /v1/images/:key?ids=<node>&format=png&scale=2` (PAT) → fetch the PNG.

## Setup

- Remote MCP endpoint: `https://mcp.figma.com/mcp` (streamable HTTP,
  `"type": "http"`). No desktop app; OAuth on connect.
- A Figma personal-access token (PAT) supplies REST render access; it is
  injected at launch as `FIGMA_API_KEY` from the vault, never committed.

## The loop

1. Read the prepared copy from the Website-IA.
2. Create/modify the frame with `use_figma`.
3. Render the node to a PNG via REST `/v1/images`.
4. Review the image; fix; repeat until the wireframe matches the IA.
