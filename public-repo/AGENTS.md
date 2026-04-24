# Agent Harbor — Instructions for AI Agents

This repository is the public-facing component of Agent Harbor. It contains:

- **ah-lib/** — The Agent Harbor standard library (review agent prompts, skill files, agent system prompts, workflow commands)
- **api/** — Machine-readable OpenAPI specification for the REST API
- **packages/rest-client/** — TypeScript REST API client (`@agent-harbor/rest-client`)

## Working with this repository

### ah-lib customization

If you are an agent working on customizing ah-lib for a user:

1. Review agent prompts are in `ah-lib/review-agents/`. Each file defines a specialized code reviewer.
2. Skill files are in `ah-lib/skills/`. These define capabilities like desktop automation.
3. Agent system prompts are in `ah-lib/agents/`. These define the behavior of implementation and manager agents.
4. Workflow commands are in `ah-lib/workflows/`.

To use a customized ah-lib, the user runs:

```bash
ah --ah-lib /path/to/custom/ah-lib <command>
```

Or for selective overrides:

```bash
ah --ah-lib-overlay /path/to/overlay <command>
```

### REST API client

The TypeScript client in `packages/rest-client/` provides typed access to the Agent Harbor REST API. It is published to npm as `@agent-harbor/rest-client`.

### Filing issues

This repository serves as the public issue tracker for Agent Harbor. When filing bugs or feature requests, include:

- Agent Harbor version (`ah --version`)
- Operating system and version
- Steps to reproduce
- Expected vs actual behavior
- Relevant log output (use `ah agent logs <session-id>` to retrieve logs)

## Code quality

- Follow the existing code style in each directory.
- Ensure all TypeScript code passes `tsc --noEmit` type checking.
- Test changes to ah-lib prompts by running `ah review` or `ah agent start` with `--ah-lib-overlay` pointing to your changes.
