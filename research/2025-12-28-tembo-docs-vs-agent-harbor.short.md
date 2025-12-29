# TL;DR — Tembo Docs vs Agent Harbor

<!-- cspell:ignore Tembo tembo -->

- Tembo is a **PR-centric agent automation platform**: detect (Sentry/DB/issues) → run agent in sandbox → open PR/MR → iterate via `@tembo` PR comments.
- Notable primitives: **PR template support**, **AI commit messages**, **signed commits**, multi-repo tasks, and explicit mention-gating to avoid accidental triggers.
- Sandbox: Docker default + optional **QEMU VM isolation**; publishes a toolchain manifest and supports **Nix flake devShell auto-detection** (`devShells.x86_64-linux.default`).
- Extensibility: repo-level **rule files** (compatibility list, pick-first), repo-level **hooks** via `.tembo.json` (`postClone`, `prePush`, optional `autoFix`), and first-class **MCP servers** (built-in + integrations + custom; ships `@tembo-io/mcp`).
- AH takeaways: add PR-comment feedback loops, compatibility-first rule-file discovery, user-defined lifecycle hooks with auto-fix/retry, Nix devshell auto-use, and ship an AH MCP server package; AH still differentiates via local-first security, time-travel/forking, and multi-OS orchestration.
