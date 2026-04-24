# Contributing to Agent Harbor

Thank you for your interest in contributing to Agent Harbor! This repository is the public-facing component of Agent Harbor, and we welcome community feedback, bug reports, and contributions to the standard library.

## How to contribute

### Reporting bugs

1. Search [existing issues](https://github.com/agent-harbor/agent-harbor/issues) to check if the bug has already been reported.
2. If not, [open a new issue](https://github.com/agent-harbor/agent-harbor/issues/new?template=bug_report.md) with:
   - Agent Harbor version (`ah --version`)
   - Operating system and version
   - Steps to reproduce the issue
   - Expected behavior vs actual behavior
   - Relevant log output (use `ah agent logs <session-id>`)

### Requesting features

1. Search [existing issues](https://github.com/agent-harbor/agent-harbor/issues) to see if the feature has been requested.
2. If not, [open a new issue](https://github.com/agent-harbor/agent-harbor/issues/new?template=feature_request.md) describing:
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
