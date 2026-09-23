## Docs Site — Product Requirements and UX Specification

### Summary

The Docs Site is the primary documentation hub for Agent Harbor and its ecosystem (CLI/TUI, WebUI, AgentHarborFS, Recorder, API, development workflows).

It is implemented as a **static documentation site** using **Next.js 15 + Nextra 4 (Docs theme)** with filesystem-based routing under `apps/docs.agent-harbor.com/app`. Content is authored in Markdown/MDX inside the main repository and presented as a navigable, searchable experience.

- `apps/docs.agent-harbor.com/app/layout.tsx` composes the Nextra `<Layout>` and `<Navbar>` with `getPageMap` to auto-wire sidebar/page navigation.
- `apps/docs.agent-harbor.com/mdx-components.tsx` merges Nextra theme components with custom MDX components, so bespoke blocks can be added without losing defaults.
- Search uses the **built-in Nextra Docs local search**, bundled into the static export without external services.
- `apps/docs.agent-harbor.com/app/page.mdx` is the homepage entrypoint; additional sections should be represented as sibling MDX files/directories (App Router semantics).

Unless noted otherwise, layout, navigation, theming, and search use **Nextra Docs default behavior** with configuration limited to branding, ordering, and content.

The site serves:

- People discovering Agent Harbor for the first time.
- Engineers and operators using TUI, WebUI, and the REST service.
- Contributors working on the codebase and internal specs.

### Goals

- Provide a **single, discoverable entry point** for all Agent Harbor documentation.
- Keep **in-repo markdown as the source of truth**, rendered through the docs site.
- Make it easy to **get started quickly** (Quick Start) and then dive deeper (TUI, WebUI, AgentHarborFS, Recorder, API).
- Offer **fast navigation and search** across all docs.
- Ensure **documentation stays aligned with releases** by tying docs to shipped features.
- Give contributors a **clear, low-friction workflow** for adding and updating docs.

### Non-Goals

- Moving documentation to a separate repository.
- Building a forum, Q&A system, or support desk into the docs site.
- Implementing complex release/version-management workflows in v1 (simple version labeling and links are enough).
- Replacing generated API reference systems (if any) — the docs site can link to them.

### Audience and Key Use Cases

#### Audience

- Engineers using the CLI/TUI/WebUI.
- Operators running Agent Harbor in local or remote/server mode.
- Contributors and maintainers.
- Evaluators landing from GitHub or external links.

#### Key Use Cases

1. **Landing from README**
   - User clicks a “Documentation” link in the repository README.
   - Lands on docs homepage with a clear explanation of Agent Harbor and a visible Quick Start path.

2. **Quick Start**
   - User finds installation and “first successful run” instructions.
   - Can complete an end-to-end minimal workflow on their machine (e.g., local mode).

3. **Feature Deep Dives**
   - User navigates to focused sections:
     - TUI behavior.
     - WebUI concepts and flows.
     - AgentHarborFS and Recorder integration.
     - REST API concepts and example flows.

4. **Operations & Integration**
   - Operator finds deployment and operations notes.
   - Engineer finds how to integrate with the API and existing tools.

5. **Contributing**
   - Potential contributor finds:
     - Repo layout overview.
     - How to run the docs locally.
     - How to add/edit pages.
     - Style guidelines and expectations.

6. **Search & Discovery**
   - User types “AgentHarborFS” or “Recorder” or “local mode” into search.
   - Sees relevant pages, with enough context to pick the right one.

### Information Architecture

The docs site organizes content into a small set of **top-level sections** in the sidebar:

#### Sidebar Navigation Structure

```
Introduction
├── Welcome
└── Overview

Quick Start
├── Installation
└── Your First Task

Core Features
├── Tasks
├── Agents
├── Sandboxes
├── Time Travel & Forking
└── Recording & Replay

TUI
├── Getting Started
└── Terminal Multiplexers

WebUI
└── Getting Started

AgentHarborFS
└── Filesystem Snapshots

CLI Reference
├── Commands
│   ├── ah
│   ├── ah tui
│   ├── ah task
│   ├── ah agent
│   ├── ah config
│   ├── ah credentials
│   ├── ah acp
│   ├── ah health
│   └── ah show-sandbox-execution
└── Configuration

API
├── REST API
└── ACP (Agent Context Protocol)

Configuration
└── Configuration Guide

Guides
├── Best Practices
├── Workflows
│   ├── Spec and Test Driven Development for Long-Horizon Tasks
│   ├── Launching Multiple Agent Instances and Keeping Best Result
│   ├── Multi-OS Validation
│   └── Delegated Tasking
└── Troubleshooting

Development
├── Contributing
└── Architecture
```

#### File Structure Implementation

Based on Nextra's file-based routing:

```
pages/
├── _meta.json                  # Root sidebar config
├── introduction/
│   ├── _meta.json
│   ├── welcome.mdx
│   └── overview.mdx
├── quick-start/
│   ├── _meta.json
│   ├── installation.mdx
│   └── your-first-task.mdx
├── core-features/
│   ├── _meta.json
│   ├── tasks.mdx               # Combined: creating, lifecycle, monitoring, intervention
│   ├── agents.mdx              # Combined: supported agents, configuration, model selection
│   ├── sandboxes.mdx           # Combined: overview, security, snapshots, cross-platform
│   ├── time-travel-forking.mdx # Combined: timeline, forking, branch points, state inspection
│   └── recording-replay.mdx     # Combined: recording, replay, branch points, audit logs
├── tui/
│   ├── _meta.json
│   ├── getting-started.mdx     # Combined: overview, navigation, shortcuts, task management
│   └── terminal-multiplexers.mdx
├── webui/
│   ├── _meta.json
│   └── getting-started.mdx     # Combined: overview, dashboard, task management, settings
├── agentharborfs/
│   ├── _meta.json
│   └── filesystem-snapshots.mdx # Combined: ZFS, Btrfs, AgentHarborFS, CoW, performance
├── cli-reference/
│   ├── _meta.json
│   ├── commands/
│   │   ├── _meta.json
│   │   ├── ah.mdx
│   │   ├── ah-tui.mdx
│   │   ├── ah-task.mdx
│   │   ├── ah-agent.mdx
│   │   ├── ah-config.mdx
│   │   ├── ah-credentials.mdx
│   │   ├── ah-acp.mdx
│   │   ├── ah-health.mdx
│   │   └── ah-show-sandbox-execution.mdx
│   └── configuration.mdx
├── api/
│   ├── _meta.json
│   ├── rest-api.mdx
│   └── acp.mdx
├── configuration/
│   ├── _meta.json
│   └── guide.mdx
├── guides/
│   ├── _meta.json
│   ├── best-practices.mdx
│   ├── workflows.mdx          # Covers: spec/test-driven dev for long-horizon tasks, multiple agent instances, multi-OS validation, delegated tasking
│   └── troubleshooting.mdx
└── development/
    ├── _meta.json
    ├── contributing.mdx
    └── architecture.mdx
```

#### \_meta.json Configuration

Each directory requires a `_meta.json` file that defines sidebar navigation and page ordering.

**Root `pages/_meta.json`:**

```json
{
  "introduction": "Introduction",
  "quick-start": "Quick Start",
  "core-features": "Core Features",
  "tui": "TUI",
  "webui": "WebUI",
  "agentharborfs": "AgentHarborFS",
  "cli-reference": "CLI Reference",
  "api": "API",
  "configuration": "Configuration",
  "guides": "Guides",
  "development": "Development"
}
```

**Section `_meta.json` Examples:**

`pages/core-features/_meta.json`:

```json
{
  "tasks": "Tasks",
  "agents": "Agents",
  "sandboxes": "Sandboxes",
  "time-travel-forking": "Time Travel & Forking",
  "recording-replay": "Recording & Replay"
}
```

`pages/cli-reference/commands/_meta.json`:

```json
{
  "ah": "ah",
  "ah-tui": "ah tui",
  "ah-task": "ah task",
  "ah-agent": "ah agent",
  "ah-config": "ah config",
  "ah-credentials": "ah credentials",
  "ah-acp": "ah acp",
  "ah-health": "ah health",
  "ah-show-sandbox-execution": "ah show-sandbox-execution"
}
```

#### Content Design Principles

1. **Progressive Disclosure**: Start with simple concepts and gradually introduce complexity
2. **Task-Oriented**: Organize content around what users want to accomplish
3. **Quick Wins**: Quick Start section should get users productive in minutes
4. **Reference Material**: CLI Reference and API sections provide comprehensive reference
5. **Contextual Help**: Guides section provides workflows and troubleshooting
6. **Search-Friendly**: Clear headings and structure make content discoverable

### Page Inventory and Layout Details

| Page                       | Layout and content expectations                                                                                                                                                                                                                                                                                                             | Source / notes                                                                                   |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------ |
| Homepage (`app/page.mdx`)  | Hero with 1–2 line value statement, "Get started" CTA, trio of tiles linking to Quick Start, TUI, WebUI. Include a short "What's in this site" list and a surface to recent/featured updates.                                                                                                                                               | Pull messaging from README and Product One Pager; keep tiles in sync with Quick Start / UI docs. |
| Quick Start                | Task-focused walkthrough that gets a user to first successful run (local mode) in ≤5 minutes. Include prerequisites, `just` commands or `yarn dev` where relevant, screenshots or asciinema links when available, and a "Verify success" checklist. Cross-link to TUI/WebUI to continue.                                                    | Based on README and current CLI/TUI/WebUI flows; keep commands tested.                           |
| Core Features              | Pages covering Tasks, Agents, Sandboxes, Time Travel & Forking, Recording & Replay. Each page combines related topics: creating/managing, lifecycle, configuration, best practices.                                                                                                                                                         | Align with actual implemented features from repo.                                                |
| TUI                        | Describe navigation and common workflows. Provide "keyboard first" tips, failure recovery steps, and highlight how to branch to WebUI or API if needed. Include terminal multiplexer support (tmux, zellij, screen) and terminal compatibility (iTerm2, Kitty, WezTerm, Tilix).                                                             | Align with `specs/TUI-PRD.md`.                                                                   |
| WebUI                      | Explain task feed, session details layout, and how IDE launches are wired. Include a "minimum permissions" blurb and note when features require REST service connectivity.                                                                                                                                                                  | Align with `specs/WebUI-PRD.md`.                                                                 |
| AgentHarborFS              | Overview, mounting instructions, examples for reading/writing, and common error handling. Document snapshot providers (ZFS, Btrfs, AgentHarborFS, Git), Copy-on-Write semantics, and overlay materialization modes.                                                                                                                         | Pull from AgentHarborFS runbooks/specs once available.                                           |
| CLI Reference              | Comprehensive command reference for `ah`, `ah tui`, `ah task`, `ah agent`, `ah config`, `ah credentials`, `ah acp`, `ah health`, `ah show-sandbox-execution`. Each command page includes synopsis, description, options/flags table, examples, and related commands.                                                                        | Based on actual CLI implementation in `crates/ah-cli`.                                           |
| Configuration              | Configuration file locations (system, user, repo, repo-user), layered precedence (CLI flags > env vars > config files), key configuration options, environment variables (`AH_*` prefix), examples and best practices.                                                                                                                      | Align with `specs/Configuration.md`.                                                             |
| API                        | Concepts, authentication, example requests, and links to generated reference if present. Cover REST API (tasks, sessions, repositories, drafts) and ACP (Agent Context Protocol). Prefer runnable `curl`/HTTP examples.                                                                                                                     | Align with `specs/REST-Service/API.md`.                                                          |
| Guides                     | Best practices, workflows, and troubleshooting guides. Provide contextual help for common scenarios and integration patterns. The workflows page covers: spec and test driven development for long-horizon tasks, launching multiple instances of agents on a task and keeping the best result, multi-OS validation, and delegated tasking. | Based on common user questions and workflows.                                                    |
| Development / Contributing | Running docs locally, repo layout, how to add/edit pages, style guide, and how to write tests. Include a small "Docs quality checklist" (links, headings, code fences). Link to `docs/AI-Development-Guide.md` and contributor guides.                                                                                                      | Link to `docs/AI-Development-Guide.md` and contributor guides.                                   |

Navigation ordering is guided by filesystem layout (`app/**/page.mdx`) and optional `_meta.json` files for label/order overrides; keep `_meta.json` close to content so contributors can update navigation with the page changes.

### Layout and Navigation

The docs site uses the **Nextra Docs layout**, keeping default behavior for header, sidebar, table of contents, theme toggle, responsive drawer, and navigation. Customizations focus on branding, navigation structure, and optional version text.

- **Persistent header**:
  - Project name / logo for Agent Harbor.
  - Link to the GitHub repository (wired via `docsRepositoryBase` to this repo, not the Nextra example repo).
  - Search trigger using Nextra’s default search UI.
  - Optional static version indicator or dropdown linking to active/archived docs deployments; omit if not configured.

- **Sidebar navigation**:
  - Collapsible groups for the top-level sections above.
  - Highlighted active page using Nextra defaults.
  - Labels sourced from MDX or `_meta.json` where provided.
  - Logical ordering (Intro → Quick Start → TUI/WebUI/etc. → Development) with stable anchors so links remain durable.
  - Theme toggle (light/dark/system) via the Nextra default control.

- **Main content area**:
  - Renders a single documentation page at a time.
  - Shows “Previous” / “Next” navigation at the bottom where appropriate (Nextra default).
  - In-page table of contents on the right for headings `##` and below (Nextra default).
  - Optional banner slot above the navbar for time-sensitive notices (beta warnings, migration alerts).

- **Responsive behavior** (Nextra default):
  - On small screens, the sidebar collapses into a drawer.
  - Navigation remains usable on mobile without horizontal scrolling.

Keyboard behavior:

- Users can navigate header, search, sidebar, and content using Tab / Shift+Tab.
- Focus states are visible and predictable.

### Search

The docs site provides **built-in full-text search** over all published documentation:

- Search is accessible from the header or top of the sidebar.
- Results show:
  - Page title.
  - A short snippet with the query highlighted.
- Keyboard-friendly:
  - Typing in the search input and using arrow keys moves between results.
  - Enter navigates to the selected result.

Search operates entirely on **static data** (no external SaaS dependency) so that:

- Previews and offline builds work.
- Deployments remain portable across hosting providers.
- Static indexes are generated with Pagefind (`yarn build:pagefind`), emitted into `public/_pagefind`, and packaged with the static export so search works on any CDN without server functions.

### Content Source and Authoring Model

- The **source of truth** for docs is markdown/MDX files in the repository. Author pages under `apps/docs.agent-harbor.com/app/**` (App Router) and keep canonical content in the existing in-repo docs (`/docs`, `/specs/Public`) referenced via includes/links rather than duplication.
- The docs site **imports and renders** those files; there is no manual copy/paste of content into a separate system.

#### Nextra Basics

Nextra is a documentation framework built on Next.js. In this project:

- **File-based routing**: Each `.mdx` file in `pages/` becomes a page
- **Sidebar navigation**: Controlled by `_meta.json` files in each directory
- **No imports needed**: Built-in components are automatically available in MDX

#### Authoring Requirements

Each page:

- Begins with a short summary paragraph describing its purpose.
- Declares `title`/`description` where supported by Nextra for better SEO/sidebar labels.
- Uses consistent heading hierarchy (`#`, `##`, `###`).
- Uses fenced code blocks with language hints (` ```bash`, ` ```rust`, etc.) where relevant and includes runnable snippets when possible.
- Incorporates Nextra MDX components for clarity (see Built-In Components below).
- Internal links use docs-relative URLs, not raw GitHub URLs, so navigation stays within the docs site.
- When linking to specs/PRDs, prefer short contextual summaries instead of copying entire sections.

#### Built-In Components

All components are available without imports. Key components for Agent Harbor docs:

**Callout** - Highlight important information:

```mdx
<Callout type="info">Agent Harbor requires Nix with flake support enabled.</Callout>
<Callout type="warning">This operation cannot be undone.</Callout>
<Callout type="tip">Use ZFS snapshots for best performance.</Callout>
<Callout type="error">Invalid API key detected.</Callout>
```

Types: `info` (blue), `warning` (yellow), `tip` (green), `error` (red)

**Steps** - For step-by-step instructions:

````mdx
<Steps>
  <Step>Install Nix: ```bash curl -L https://nixos.org/nix/install | sh ```</Step>
  <Step>
    Install Agent Harbor: ```bash nix profile install github:agent-harbor/agent-harbor ```
  </Step>
  <Step>Launch the TUI: ```bash ah ```</Step>
</Steps>
````

**Tabs** - For platform-specific content:

```mdx
<Tabs items={['macOS', 'Linux', 'Windows']}>
  <Tab>macOS installation instructions</Tab>
  <Tab>Linux installation instructions</Tab>
  <Tab>Windows installation instructions</Tab>
</Tabs>
```

**Cards** - For feature overviews and quick links:

```mdx
<Cards>
  <Card title="TUI Dashboard" icon="🖥️" href="/tui/getting-started">
    Launch and manage agents from your terminal.
  </Card>
</Cards>
```

**Tables** - Use standard markdown tables (Nextra styles them automatically)

**Banner** - For site-wide announcements (use sparingly)

#### Authoring Best Practices

1. **Use Callouts strategically** - Only for truly important information, not normal features
2. **Use Tabs for platform differences** - Agent Harbor supports macOS, Linux, Windows
3. **Use Steps for procedures** - Installation, configuration, workflows
4. **Use Cards for navigation** - Feature overviews, quick links, getting started paths
5. **Include code examples** - Always with language tags, make them copy-pasteable
6. **Link related concepts** - Cross-reference between TUI, WebUI, CLI, and API docs

#### Project-Specific Guidelines

- **Platform support**: Always use Tabs when providing platform-specific instructions (macOS/Linux/Windows)
- **CLI commands**: Reference actual commands from the repo (`ah`, `ah tui`, `ah task`, `ah agent`, etc.)
- **Agents**: Document actual supported agents (Claude Code, Codex, Copilot, Gemini, Cursor)
- **Terminal multiplexers**: Include actual supported ones (tmux, zellij, screen, iTerm2, Kitty, WezTerm, Tilix)
- **Filesystem snapshots**: Document actual providers (ZFS, Btrfs, AgentHarborFS, Git)

#### Contributing to Documentation

There is a **"Contributing to Documentation"** page explaining:

- Where docs live in the repo.
- How to run the local docs dev server.
- How to add new pages and update navigation.
- Style and tone guidelines (short intros, examples, consistent headings).
- Expectations for screenshots/media (alt text, light/dark pairs if necessary).

### Versioning and Releases (Lightweight)

The docs site stays aligned with releases while using Nextra’s default single-version model:

- The **main docs** present the current recommended behavior (matching `main` / latest stable).
- Older documentation is accessible via **clearly labeled links**, for example:
  - A small “Previous versions” area linking to older deployed docs instances.
  - Version labels that correspond to binary / release versions (e.g., “v0.4”, “v0.5”).
- Use the **Nextra versions feature** to surface the active version and provide a version selector that links to prior static builds.
- Previous-version links should point to **permalinked Cloudflare Pages deployments** for those releases, keeping legacy docs reachable without rebuilding new artifacts.

Publishing processes should cover both:

- New major versions of Agent Harbor, keeping prior docs accessible via permalinks for each released version.
- Corrections and amendments to existing pages outside a versioned release cycle, with clear publication steps and expectations (including how previews are reviewed before promotion).

The PRD does **not** mandate a complex version switcher; it only requires:

- Users can tell which version they are reading.
- Users can find older versions from the docs site itself.

### Internationalization (i18n)

- Use Next.js/Nextra built-in i18n routing (locales defined in `next.config.mjs` and Nextra `i18n` entries) rather than bespoke routing.
- Define and document the URL scheme for localized content (e.g., `/en/`, `/fr/` prefix) to keep language variants predictable and linkable.
- Ensure navigation, search, and version/permalink structures are compatible with the chosen i18n URL pattern.
- Avoid runtime translation dependencies; localized pages should be part of the static export with language toggles or links surfaced in the UI.

### Behavior and Quality Requirements

- **All key topics** (Intro, Quick Start, TUI, WebUI, AgentHarborFS, Recorder, API, Development Guides) are represented as pages.
- **Internal cross-links**:
  - Quick Start links to TUI/WebUI where appropriate.
  - TUI/WebUI pages link back to Quick Start and relevant API docs.
  - AgentHarborFS/Recorder pages link to configuration/usage examples.
- **Broken links and obvious formatting issues** are caught before publication via automated checks in the standard development workflow (exact tools are implementation detail).
- The docs site must build as a **static site** suitable for hosting on a generic static hosting provider.

### Deployment and Hosting

- Builds must produce a fully static export (`yarn workspace site build` → `apps/docs.agent-harbor.com/out`) using the Next.js `output: 'export'` setting in `apps/docs.agent-harbor.com/next.config.mjs`; this artifact is the sole deployable for previews and production.
- Avoid server-rendered routes, API routes, or runtime data fetches that require Node.js/Edge execution; everything (including the built-in Pagefind search assets) ships in the static export so the site remains CDN-friendly.
- Treat missing or non-static `apps/docs.agent-harbor.com/out` output as a build failure so previews and production deploys cannot regress to dynamic hosting requirements.
- Hosting uses **Cloudflare Pages** with two flows:
  - **Main branch** deployments publish the static export (`apps/docs.agent-harbor.com/out`) to the primary docs URL.
  - **Pull request previews** upload the same static export to a preview URL tied to the branch/PR for review.
- Deployment automation must rely on the static artifact only: the pipeline should fail if the export is absent or contains non-static features, and it should surface the resulting Pages URL (production or preview) for reviewers.

### Integration with the Main Repository

- The repository **README** contains a prominent link (or badge) to the docs site.
- Internal architecture docs (such as component architecture overviews) reference the docs site where appropriate, and vice versa.
- There is a clear **“Docs entrypoint” URL** that is stable and suitable for use in:
  - README.
  - Release notes.
  - External references.

### Visual Design and Theming

- The docs site follows the **Agent Harbor branding**:
  - Uses Agent Harbor name and logo in the header.
  - Uses a color palette that feels consistent with the TUI/WebUI (without needing pixel-perfect matches).
- The site supports:
  - **Light and dark themes**, selectable by the user and/or following system preference, using the default Nextra theme toggle.
- Typography and layout requirements:
  - Clear visual distinction between headings, body text, and code.
  - Comfortable line length and spacing for long-form reading.
  - Code blocks and inline code are easily distinguishable.
- Use Nextra’s standard components (callouts/notes/warnings) for:
  - Important caveats.
  - Warnings and migration notes.
  - Tips and best practices.

### Accessibility

The docs site should be accessible to a wide range of users:

- **Keyboard-accessible** navigation and search.
- **Visible focus** indicators on interactive elements.
- Use semantic HTML structure:
  - Proper heading levels.
  - Landmarks (main, nav, header).
- Color usage should respect **basic contrast requirements** so text remains readable in both light and dark themes.

### Minimal Functional Acceptance Criteria

From a user’s point of view, the Docs Site is “done” when:

1. There is a **stable public URL** for the docs site.
2. The **homepage**:
   - Explains what Agent Harbor is.
   - Offers a clear Quick Start entry.
3. The **navigation** exposes at least:
   - Intro / Overview
   - Quick Start
   - TUI
   - WebUI
   - AgentHarborFS
   - Recorder
   - API
   - Development / Contributing
4. **Search** works and can find pages by key terms (e.g., “TUI”, “AgentHarborFS”, “local mode”).
5. There is a **documented contributor workflow** for editing and adding docs.
6. The repository README links to the docs, and the docs site can be used as the primary reference for Agent Harbor features and workflows.
