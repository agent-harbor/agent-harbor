# Agent Harbor

[![Docs](https://img.shields.io/badge/Docs-Nextra-blue?style=for-the-badge&logo=nextra)](https://docs.agent-harbor.com)
[![License](https://img.shields.io/badge/License-Proprietary-red.svg?style=for-the-badge)](#license)

**Instantly spawn dozens of YOLO agents in the most advanced local sandbox for macOS and Linux. Steer them with precision with agent session forking.**

## What is Agent Harbor?

Agent Harbor is a **sandboxed execution environment and orchestration layer for AI coding agents**.

It lets you:

### Launch many agents in parallel

Each in its own isolated workspace — so they can autonomously refactor, test, and ship changes while you stay focused on higher-level work. Agent Harbor can drive **Claude Code**, **Codex** and most other agent types and acts as a bridge that makes them **accessible remotely** from mobile and Web UIs.

### Start tasks instantly

Tasks start in milliseconds by using **copy-on-write filesystem** snapshots (ZFS, Btrfs or own cross-platform **AgentHarborFS**). Agents get fast **incremental builds** with much **lower disk usage** and **zero configuration hassles** caused by path differences in git worktrees.

### Enjoy secure YOLO mode that can keep going for hours

The Agent Harbor sandbox ensures that the **agents cannot harm your computer or access your sensitive files**, while making sure that all common developer activities are still possible in the worldview of the agent — installing dependencies, launching containers and VMs, working with low-level diagnostic tools and debuggers.

Our sandbox is able to emulate the **strong isolation** of Linux namespaces on all major operating systems, ensuring that concurrent agents don't run into issues like **port conflicts** or **cross-session process killing**.

We detect common agent halting patterns, such as launching processes that never return or wait for user input. We mitigate them by delivering precise feedback to the agent that avoids repeating the same mistake. This extends to **automatic analysis and diagnosis of stuck processes** that help the agent overcome conditions like deadlocks, infinite loops and connection failures in test suites.

Given the right development plan, our **supervisor agent** can drive the completion of multiple milestones by **taking the place of the developer** in demanding quality, helping the agent overcome difficulties through **targeted web research** and providing simple "Please continue" prompts when they are necessary.

### Time-travel and fork sessions

Rewind any agent's timeline, inspect the exact filesystem state, and branch off with new instructions when it goes off-course. These actions are non-destructive — a supervisor agent can examine all created alternatives to arrive at the best possible solution.

### Test cross-platform code effectively

Let agents run the project test suite on all targeted operating systems in parallel through our advanced leader/follower orchestration that redefines the role of the CI in the agentic world.

### Keep everything auditable

Every task, command, and transcript can be recorded for later review, debugging, and compliance. This enables everyone in your organization to learn from the tricks and practices of your best engineers.

---

You can run Agent Harbor fully locally or connect it to an **on-prem execution cluster**. You can also use our unified UI to launch tasks with your favorite cloud agents (Codex, Claude, Cursor, etc.) via browser and API automations.

## Getting Started

### Install Agent Harbor

#### macOS

```bash
# Via Homebrew
brew install agent-harbor/tap/agent-harbor
```

#### Nix-enabled OS (macOS, Linux)

Install [Nix](https://nixos.org/download) on your system and install the application:

```bash
nix profile install github:agent-harbor/agent-harbor
```

> **Note:** Make sure you have enabled [flake support](https://wiki.nixos.org/wiki/Flakes#Setup).

#### Docker

```bash
# Pull the image
docker pull ghcr.io/agent-harbor/agent-harbor-public:latest

# Run ah --version
docker run --rm ghcr.io/agent-harbor/agent-harbor-public --version

# Start the WebUI on port 3000
docker run -d -p 3000:3000 ghcr.io/agent-harbor/agent-harbor-public webui --host 0.0.0.0
```

### Launch the TUI Dashboard

```bash
ah
```

This opens a dashboard where you can write a new task prompt, select your agent, and launch it.

### Run a Task (CLI)

```bash
# Example: Have Claude create a new file
ah task --agent claude --prompt "Create a new file 'hello.py' that prints 'Hello, Agent Harbor!'"
```

## Documentation

- **[User Documentation](https://docs.agent-harbor.com)**: Comprehensive guides on every feature.
- **[REST API Reference](./api/openapi.json)**: Machine-readable OpenAPI specification.
- **[TypeScript REST Client](./packages/rest-client/)**: `@agent-harbor/rest-client` npm package.

## Supported Agents and TUI environments

| Supported Agents           | Supported Terminal Environments |
| -------------------------- | ------------------------------- |
| Claude Code (CLI)          | Tmux                            |
| OpenAI Codex (CLI / Cloud) | Zellij                          |
| GitHub Copilot (CLI)       | iTerm2                          |
| Google Gemini (CLI)        | Kitty                           |
| Cursor (CLI / IDE / Cloud) | WezTerm                         |
| Jules Cloud (Cloud, async) | Tilix                           |

## ah-lib (Standard Library)

The [`ah-lib/`](./ah-lib/) directory contains the Agent Harbor standard library: review agent prompts, skill files, agent system prompts, and workflow commands. You can fork this repository and customize these files, then point `--ah-lib` at your fork.

See the [ah-lib README](./ah-lib/README.md) for details.

## REST API

The [`api/openapi.json`](./api/openapi.json) file contains the machine-readable OpenAPI 3.x specification for the Agent Harbor REST API. This is regenerated on each release from the Rust type definitions in `ah-rest-api-contract`.

## Contributing

We welcome contributions! Please see [CONTRIBUTING.md](./CONTRIBUTING.md) for details on how to submit issues, feature requests, and feedback.

## License

Copyright (c) 2025-2026 Schelling Point Labs Inc.

Agent Harbor uses a split licensing model:

- **The Agent Harbor product** (binaries, server, and everything covered by the root
  [LICENSE](./LICENSE)) is **proprietary and confidential**. All rights reserved.
- **The integration surface is licensed under [Apache-2.0](http://www.apache.org/licenses/LICENSE-2.0)**
  so third parties can freely build against it:
  - the machine-readable OpenAPI spec (`api/openapi.json`),
  - the TypeScript REST client SDK (`packages/rest-client/`, see its `LICENSE`), and
  - the `ah-lib` standard library of agent prompts and skills (`ah-lib/`, see `ah-lib/LICENSE`).
