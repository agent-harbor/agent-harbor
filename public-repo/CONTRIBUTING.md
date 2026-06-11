# Contributing to Agent Harbor

Thank you for your interest in contributing to Agent Harbor! This repository is the public-facing component of Agent Harbor, and we welcome community feedback, bug reports, and contributions to the standard library.

## How to contribute

### Reporting bugs

1. Search [existing issues](https://github.com/agent-harbor/agent-harbor-public/issues) to check if the bug has already been reported.
2. If not, [open a new issue](https://github.com/agent-harbor/agent-harbor-public/issues/new?template=bug_report.md) with:
   - Agent Harbor version (`ah --version`)
   - Operating system and version
   - Steps to reproduce the issue
   - Expected behavior vs actual behavior
   - Relevant log output (use `ah agent logs <session-id>`)

### Requesting features

1. Search [existing issues](https://github.com/agent-harbor/agent-harbor-public/issues) to see if the feature has been requested.
2. If not, [open a new issue](https://github.com/agent-harbor/agent-harbor-public/issues/new?template=feature_request.md) describing:
   - The problem you are trying to solve
   - Your proposed solution
   - Any alternatives you have considered

### Contributing to ah-lib (Standard Library)

The `ah-lib/` directory contains the Agent Harbor standard library. Contributions to improve review agent prompts, skill files, and workflow commands are especially welcome.

1. Fork this repository.
2. Create a feature branch: `git checkout -b improve-reviewer-prompt`.
3. Make your changes to files in `ah-lib/`.
4. Test your changes locally:

   ```bash
   # Test a modified review agent prompt
   ah review --ah-lib-overlay /path/to/your/fork/ah-lib

   # Test a modified skill file
   ah agent start --ah-lib-overlay /path/to/your/fork/ah-lib --with-desktop
   ```

5. Open a pull request with a clear description of what you changed and why.

### Contributing to the REST API client

The TypeScript REST client in `packages/rest-client/` provides typed access to the Agent Harbor API.

1. Fork this repository.
2. Install dependencies: `npm install` (in `packages/rest-client/`).
3. Make your changes.
4. Run type checking: `npx tsc --noEmit`.
5. Run tests: `npm test`.
6. Open a pull request.

## Content sync process

This public repository receives automated updates from the private development repository. Understanding this process helps contributors work effectively.

### What gets synced

| Content                 | Private repo path              | Public repo path        | Trigger                         |
| ----------------------- | ------------------------------ | ----------------------- | ------------------------------- |
| ah-lib standard library | `ah-lib/`                      | `ah-lib/`               | Changes to `ah-lib/` on main    |
| Docs site content       | `apps/docs.agent-harbor.com/`  | `docs/`                 | Changes to docs on main         |
| OpenAPI spec            | `crates/ah-rest-api-contract/` | `api/openapi.json`      | Changes to API contract on main |
| TypeScript REST client  | `js-libs/rest-client/`         | `packages/rest-client/` | Changes to REST client on main  |
| Release artifacts       | CI build output                | GitHub Releases         | Version tags (v\*)              |

### How sync works

1. **Private to public**: When changes are merged to `main` in the private repo, GitHub Actions workflows detect which paths changed and push the relevant content to this repository. Each sync creates a commit attributed to `agent-harbor-bot`.

2. **Public to private**: A daily scheduled workflow in the private repo checks for new commits in this public repo (e.g., community PRs) and creates a PR to update the submodule pointer.

3. **npm publishing**: When a release tag (`v*`) is pushed to this repo, the `publish-rest-client` workflow publishes `@agent-harbor/rest-client` to npm.

### For contributors

- **ah-lib and REST client changes**: Submit PRs directly to this repo. They will be reviewed and, once merged, pulled into the private repo via the submodule update workflow.
- **Bug reports and feature requests**: Use GitHub Issues. The development team triages from the private repo.
- **OpenAPI spec and docs**: These are generated/synced from the private repo. If you find issues, file a bug report rather than submitting a fix to the generated files.

### For maintainers

The sync workflows in the private repo are:

- `sync-ahlib.yml` -- pushes `ah-lib/` changes
- `sync-docs.yml` -- pushes docs site content
- `sync-openapi.yml` -- rebuilds and pushes `api/openapi.json`
- `sync-rest-client.yml` -- pushes `packages/rest-client/`
- `update-public-submodule.yml` -- pulls public repo changes into private repo

All sync workflows are guarded by the `ENABLE_PUBLIC_RELEASE` repository variable and use the `CROSS_REPO_TOKEN` secret for authentication.

## Branch protection

The `main` branch has the following protection rules:

- Require pull request reviews before merging (1 approval required)
- Require status checks to pass before merging:
  - `Validate OpenAPI spec` (for changes to `api/openapi.json`)
  - `Publish @agent-harbor/rest-client` (for release tags)
- Require linear history (no merge commits)
- Do not allow force pushes
- Do not allow deletions
- Allow the `agent-harbor-bot` user to bypass PR requirements for automated sync commits

## Feedback channels

- **GitHub Issues**: For bugs and feature requests.
- **GitHub Discussions**: For questions, ideas, and general discussion.
- **Discord**: Join our community at [discord.gg/agent-harbor](https://discord.gg/agent-harbor) (link TBD).
- **Email**: [support@agent-harbor.com](mailto:support@agent-harbor.com)

## Code of conduct

We are committed to providing a welcoming and inclusive experience for everyone. Please be respectful and constructive in all interactions.

## License

By contributing to this repository, you agree that your contributions will be licensed under the same terms as the project. See [LICENSE](./LICENSE) for details.

Contributions to `ah-lib/` are licensed under the MIT License to allow free customization and redistribution.
