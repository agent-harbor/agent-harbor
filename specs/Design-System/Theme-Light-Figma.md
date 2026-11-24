# Theme: Light (Figma Clean)

**Inherits**: [Design-System.md](Design-System.md)

Clean, minimal light theme derived from Figma designs. White backgrounds, blue accents, no glow effects.

## Figma Source

The canonical design source for this theme lives in the Blocksense Figma workspace:

- **File**: [Agent Harbor](https://figma.com/design/z4M3yYAIgvMtSfCTYALXP7/agent-harbor)
- **File key**: `z4M3yYAIgvMtSfCTYALXP7`
- **Workspace**: Blocksense (team `1450859727070744155`)

### Key Frames (node IDs for MCP/API access)

| Frame          | Node ID  | Dimensions | Description                                    |
| -------------- | -------- | ---------- | ---------------------------------------------- |
| Dashboard ver3 | `12:19`  | 1440×1024  | Primary dashboard design (task feed + sidebar) |
| Dashboard ver2 | `12:182` | 1440×1045  | Earlier dashboard iteration                    |
| Dashboard ver1 | `12:495` | 1292×1045  | First dashboard iteration                      |
| Project page   | `12:738` | 1440×1024  | Project detail view                            |

### Page Structure

| Page    | Node ID | Contents                                 |
| ------- | ------- | ---------------------------------------- |
| Cover   | `0:1`   | Logo mark + dock icon                    |
| Sandbox | `1:2`   | All design frames (primary working page) |

### Extracting Design Context

Use the Figma MCP tools to pull live design data:

```
# Get structure of a frame
mcp__plugin_figma_figma__get_metadata(fileKey="z4M3yYAIgvMtSfCTYALXP7", nodeId="12:19")

# Get screenshot of a frame
mcp__plugin_figma_figma__get_screenshot(fileKey="z4M3yYAIgvMtSfCTYALXP7", nodeId="12:19")

# Get design context with code reference
mcp__plugin_figma_figma__get_design_context(fileKey="z4M3yYAIgvMtSfCTYALXP7", nodeId="12:19")
```

When updating token values, always cross-reference against the live Figma file — it is the source of truth for the light theme.

## Token Values

### Surfaces

| Token               | Value     | Origin                          |
| ------------------- | --------- | ------------------------------- |
| `--surface-page`    | `#ffffff` | White                           |
| `--surface-card`    | `#f3f3f3` | Light gray (Figma sidebar/card) |
| `--surface-overlay` | `#ffffff` | White                           |
| `--surface-hover`   | `#f1f3f5` | Very light gray                 |

### Text

| Token              | Value     | Origin                      |
| ------------------ | --------- | --------------------------- |
| `--text-primary`   | `#111827` | Near-black (Figma headings) |
| `--text-secondary` | `#4b5563` | Gray-600 (Figma body text)  |
| `--text-muted`     | `#7c7c7c` | Mid-gray (Figma metadata)   |
| `--text-heading`   | `#000000` | Black (Figma card titles)   |
| `--text-inverse`   | `#ffffff` | White on dark bg            |

### Borders

| Token              | Value     | Origin                               |
| ------------------ | --------- | ------------------------------------ |
| `--border-default` | `#e2e8f0` | Light border (Figma inputs)          |
| `--border-subtle`  | `#dcdcdc` | Lighter border (Figma separators)    |
| `--border-active`  | `#0044ff` | Blue selection (Figma selected card) |

### Brand

| Token             | Value                   | Origin                              |
| ----------------- | ----------------------- | ----------------------------------- |
| `--brand-primary` | `#2881ff`               | Blue accent (Figma file edit links) |
| `--brand-hover`   | `#0044ff`               | Darker blue                         |
| `--brand-light`   | `rgba(40,129,255,0.08)` | Subtle blue bg                      |
| `--brand-glow`    | `transparent`           | No glow in light theme              |

### Status

The same hues as the dark theme, dark enough for white (see
Theme-Dark-NeonCyan.md → Status for the states):

| Token              | Dot       | `-text`            |
| ------------------ | --------- | ------------------ |
| `--status-active`  | `#0284c7` | `#075985`          |
| `--status-queued`  | `#7c3aed` | `#6d28d9`          |
| `--status-waiting` | `#b98000` | `#855800`          |
| `--status-warning` | `#ea580c` | `#a63c0c`          |
| `--status-error`   | `#dc2626` | `#b91c1c`          |
| `--status-success` | `#15803d` | `#166534`          |
| `--status-paused`  | `#64748b` | `#475569`          |
| `--status-skipped` | `#7b8494` | `#575f6c`          |
| `--status-neutral` | `#7b8494` | `--text-secondary` |

### Scrollbar

| Token                      | Value     |
| -------------------------- | --------- |
| `--scrollbar-track`        | `#f3f4f6` |
| `--scrollbar-thumb`        | `#d1d5db` |
| `--scrollbar-thumb-hover`  | `#9ca3af` |
| `--scrollbar-thumb-active` | `#2881ff` |

## Light-Specific Notes

- **No glow effects**: `--brand-glow` is `transparent`. The `.neon-text` and `.shadow-brand-glow` classes produce no visible effect.
- **No grid background**: The `.bg-grid-pattern` is not used in the light theme.
- **Clean, flat aesthetic**: Cards use subtle borders and light gray backgrounds. No box shadows on hover.
- **Backdrop blur**: Modals still use `backdrop-blur-md` but over a lighter overlay.
