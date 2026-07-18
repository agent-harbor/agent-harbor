# Cursor GUI — Integration Notes

## Overview

- Website: <https://cursor.sh>
- Version tested: 3.11.19
- Short description: Cursor is an AI-powered code editor fork of VS Code. The GUI launcher (`ah cursor`) opens the editor natively bound to the current branch workspace.

### Task start-up commands

Canonical invocations for starting tasks with the Cursor GUI launcher:

- Direct prompt:
  ```bash
  ah cursor "Refactor the database queries"
  ```

### Window Isolation and Project Routing

Agent Harbor guarantees workspace isolation for Cursor GUI sessions by:

- Spawning Cursor with the `-n` (new-window) flag pointing to the absolute path of the branch workspace directory.
- Bypassing pre-existing open windows.
- Wait-asserting focus on the new workspace window by querying the OS accessibility tree (`ah desktop`).

### Prompt Handover & Automation

The starting prompt is prefills via the official deep link schema:
`cursor://anysphere.cursor-deeplink/prompt?text=...&workspace=...`
If content filtering blocks the deeplink prefill, Agent Harbor falls back to typing the prompt into Cursor's composer panel via accessibility desktop-automation (`ah desktop`) and submits it.

### Extras Compatibility

- **MCP**: Merged into the workspace-local `.cursor/mcp.json` file.
- **Rules**: Translated as prompt instructions into the workspace `.cursorrules` and `.cursor/rules/` directory.
