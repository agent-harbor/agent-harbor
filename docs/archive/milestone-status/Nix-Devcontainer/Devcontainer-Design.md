### Overview

This document tracks the implementation plan and status for the Devcontainer functionality described across the files in `specs/Nix Devcontainer/`.

Goals:

- Deliver layered images (Nix Base → Agents Base → Project) that provide a consistent developer experience across Linux, macOS (Docker Desktop), and Windows (WSL2/Hyper‑V).
- Implement credential propagation, host↔guest cache sharing, and time‑travel hooks as specified in [Devcontainer-Design.md](../../../../specs/Nix-Devcontainer/Devcontainer-Design.md).
- Provide a standard `.devcontainer/ah-healthcheck` contract invoked by `ah repo check`.
- Ship a robust, automated test matrix validating cache behavior, credentials, health, and hooks per [Devcontainer-Test-Suite.md](../../../../specs/Nix-Devcontainer/Devcontainer-Test-Suite.md).

References:

- [Devcontainer Design.md](../../../../specs/Nix-Devcontainer/Devcontainer-Design.md)
- [Devcontainer Cache Guidelines.md](../../../../specs/Nix-Devcontainer/Devcontainer-Cache-Guidelines.md)
- [Devcontainer Test Suite.md](../../../../specs/Nix-Devcontainer/Devcontainer-Test-Suite.md)
- [Devcontainer User Setup.md](../../../../specs/Nix-Devcontainer/Devcontainer-User-Setup.md)

### Deliverables

1. Layer-2 base image — **two flavours shipped (SC28)**

   The SC11 single hybrid base was split in SC28 into two parallel
   flavours plus a deprecation alias for the original hybrid:
   - **Family A (NixOS)** — `agent-harbor-nixos-devcontainer-base`.
     Flake-built OCI image produced by
     `packages.<system>.ah-devcontainer-nixos-base` via
     `pkgs.dockerTools.buildLayeredImage`. `/bin/ah` resolves
     against the image's own Nix store. Location:
     `packaging/devcontainers/nixos-base/`. Status: **shipped
     (SC28 Commit 1, SHA `9a2968695`)**.
   - **Family B (Ubuntu)** — `agent-harbor-ubuntu-devcontainer-base`.
     Dockerfile that runs `install/install.sh --native` against
     `apt.agent-harbor.com`; carries a static-musl `/usr/bin/ah`
     with no `/nix/store` references. Location:
     `packaging/devcontainers/ubuntu-base/`. Status: **shipped
     (SC28 Commit 2, SHA `753314e0d`)**.
   - **Hybrid (deprecated alias)** — `agent-harbor-nix-on-ubuntu-base`,
     renamed from the SC11 `agent-harbor-nix-base`. Ubuntu 24.04
     with Nix installed on top. Kept for one release window for
     existing consumers. Location:
     `packaging/devcontainers/nix-on-ubuntu-base/` (with
     `nix-base/` as a compat symlink). Status: **deprecated alias
     (SC28 Commit 5, SHA `db925112d`)**.

   GHCR publication: TODO (CI pipeline, deliverable 5 below).

2. `agent-harbor-agents-base` image (GHCR) — **flavour-aware (SC28 Commit 3, SHA `7a3187b02`)**

- Three Dockerfile variants under `packaging/devcontainers/agents-base/`:
  `Dockerfile.nixos` (Family A; agentic CLIs from the flake's
  `pkgs.ai-coding-agents`), `Dockerfile.ubuntu` (Family B; agentic
  CLIs installed via npm/pip/curl in `scripts/install-agents-ubuntu.sh`),
  and `Dockerfile.legacy-hybrid` (renamed from the SC11 single
  Dockerfile; FROM `agent-harbor-nix-on-ubuntu-base:latest`).
- All three variants align with `aiCodingAgents` in
  `nix/package-sets/tools.nix` (the canonical agent list).
- Integrations with agent‑provided hook mechanisms (e.g., Claude
  Code hooks) to emit SessionMoments and trigger FsSnapshots.
  Shell‑level hooks are out of scope. **SC25 commit `737edbf93`
  promoted the SC11 stub into real per-agent hook scripts that
  POST `SessionMoment` events to the in-VM recorder UDS**;
  per-agent hook directories + `ah-emit-session-moment` helper
  now back a working SessionMoment emission path. Recorder-side
  `/v1/session-moments` ingestion endpoint is the remaining piece
  (AHR Event Fusion follow-up).
- Credential bridges via env pass‑through and read‑only mounts;
  no secrets in layers.

3. Reference project devcontainer — **shipped (SC11 Commit 3 + Commit 5; flavor-aware in SC28 Commit 4, SHA `03816082d`)**

- `devcontainer.json` consuming Agents Base via `build.dockerfile` + `AGENTS_BASE_IMAGE` arg; named volumes for npm/yarn/pnpm/pip/go-build/go-mod (plus the pre-existing nix-store + cargo cache); `postCreateCommand` calls `ah-devshell-warmup` (single source of truth shared with the in-container bootstrap stage).
- `.devcontainer/ah-healthcheck` implementing the health contract with `--json` output (Commit 5). Probes nix + flakes, devshell, task-runner (just/make), git, disk free space, and an optional `ah` check. Exit codes: 0 (passed), 1 (failed), 2 (misconfiguration).
- Layer-3 recipe at `.ah/devcontainer-recipe.toml` (sibling to `.ah/vm-recipe.toml`); `ah vm build` auto-detects the right one by host platform (Tart on macOS, devcontainer on Linux), with `--recipe PATH` override.
- **SC28**: `.devcontainer/Dockerfile` now accepts `--build-arg BASE_FLAVOR={nixos,ubuntu,hybrid}` (default `nixos`) to flip between the SC28 Family A / Family B / SC11 hybrid Layer-2.5 chains in one step. A sibling recipe `.ah/devcontainer-recipe-ubuntu.toml` carries `flavor = "ubuntu"` pre-set for operators that prefer a dedicated file.
- Layer-4 clean starting-point materialization via `ah vm starting-point --clean [--ref REF]` (Commit 4); driven by `scripts/dev-vm/stages/agent-harbor-starting-point.sh` and tagged `<recipe>-startingpoint-<sha>`. Dirty VM/container starting points are gated on `ah-workspace-delta` application inside the target environment before image materialization.

4. AH CLI integration — **shipped (SC11 Commit 5; `ah health --caches` shipped in SC25)**

- `ah repo check` invokes `.devcontainer/ah-healthcheck` via Dev Containers CLI when available; falls back to `just health`/`make health` on host. With `--host`, runs the script directly on the host (useful for iterating without rebuilding the container).
- `ah health --caches` prints configured cache mounts and sizes per the Devcontainer-Cache-Guidelines.md inventory. **Shipped in SC25 commit `eb7d967ae`** (closes C4b).

5. CI pipeline — **deferred**

- Image builds, cache benchmarks (cold vs warm), credential probes, hook smoke tests, and cross‑platform matrix. The SC11 work landed the buildable Dockerfiles + recipes; CI orchestration (build + publish + scan) is the next milestone.
- → See [../Linux-Build-Host-Required-Work.md §4 + §5](../../../../specs/Linux-Build-Host-Required-Work.md) for the SC28 Family A/B base-image build commands, the GHCR push-permission requirements, and the `apt.agent-harbor.com` APT-repo dependency the Family B chain inherits from SC27.

### Success criteria (acceptance)

- Cross‑platform: Linux, macOS (Docker Desktop), Windows (WSL2) flows work without manual fixes.
- Caches persist across rebuilds and speed up builds measurably; offline warm builds succeed where expected.
- Credential propagation makes common agent tools usable without re‑auth inside the container.
- `.devcontainer/ah-healthcheck --json` passes and is stable/parseable; `ah repo check` reports clear diagnostics on failure.
- Built‑in agent hooks emit SessionMoments reliably at tool boundaries; are opt‑out via agent configuration.

### Milestones and tasks (with automated tests)

M0. Bootstrap and scaffolding (1–2d)

- Create image build structure (Nix flake + Dockerfile if needed), GHCR workflows, and CI skeleton.
- Smoke test: build base image; `nix --version` prints; minimal `devcontainer.json` opens a shell.

M1. Nix base image (2–3d)

- Install Nix with flakes; configure substituters/cachix.
- Declare volumes: `/nix`, `~/.cache` subset as needed; user UID/GID alignment.
- Tests: cold/warm Nix store reuse; permission sanity for shared volumes.

M2. Agents base image (3–4d)

- Install agent CLIs via Nix; align with repo’s package list.
- Add common setup scripts (`common-pre-setup`, `common-post-setup`) and ensure agent hook locations are mounted/available.
- Tests: `gh --version`, agent CLI probe commands available; no secrets in image layers.

M3. Credential propagation (2–3d)

- Env allowlist for conventional in-container credential names
  (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`,
  `HUGGING_FACE_HUB_TOKEN`, `GITHUB_TOKEN`, etc.) sourced from explicit
  `AH_DEVCONTAINER_*` host variables in elevated project devcontainers,
  rather than same-named host token variables.
- Read‑only mounts for `~/.netrc`, `~/.config/gh/hosts.yml`, SSH agent forwarding (`SSH_AUTH_SOCK`), and known hosts.
- Tests: `gh auth status` when host authenticated; short API probes when keys are present (non‑destructive).

M4. Cache sharing mounts (3–4d)

- Named volumes for cargo/go/npm/pnpm/yarn/pip/maven/gradle; optional sccache/ccache.
- Documented in [Devcontainer-Cache-Guidelines.md](../../../../specs/Nix-Devcontainer/Devcontainer-Cache-Guidelines.md); mount defaults and opt‑ins implemented.
- Tests: per‑manager cold→warm speedups; lockfile change invalidation; concurrent builds; offline warm builds.

M5. Healthcheck contract and AH integration (2–3d)

- Provide `.devcontainer/ah-healthcheck` with `--json`; checks for nix, devshell, task‑runner, git, disk, optionally network.
- Implement `ah repo check` flow that prefers devcontainer exec, with fallbacks as documented.
- Tests: golden JSON output, exit codes (0/1/2) behavior, CLI fallback paths.

M6. Time‑travel hooks via agent integrations (2–3d)

- Configure Claude Code (and other supported tools) hooks to emit structured events to FIFO/log; provide sample hook scripts under `.claude/hooks/`.
- Ensure hooks are packaged or generated in the devcontainer workspace and enabled by default (agent‑specific opt‑out supported).
- Tests: run a representative tool action and verify event emission; verify opt‑out disables emission.

M7. Cross‑platform validation (3–5d)

- macOS and Windows host runs with Docker Desktop/WSL2; volume/permission adjustments.
- Tests: healthcheck passes; caches function; known Windows/macOS path quirks handled.

M8. Publish and versioning (1–2d)

- Publish images to GHCR with content digests; pin downstream by digest.
- SBOM generation and vulnerability scanning as part of publish.

M9. Documentation and examples (1–2d)

- Update user setup docs; provide a reference `devcontainer.json` snippet and sample project.
- How‑to for adding project‑specific devshells; troubleshooting guide.

### Test strategy & automation

- Follow scenarios and measurements in [Devcontainer Test Suite.md](../../../../specs/Nix-Devcontainer/Devcontainer-Test-Suite.md).
- CI matrix: Linux (ubuntu‑latest), macOS runners, Windows runners using WSL2 for Dev Containers CLI where possible.
- Cache metrics collection; golden JSON for healthcheck; artifact upload of logs and timing tables.
- Security hygiene checks that ensure no secrets are present in cache volumes or images.

### Risks & mitigations

- Host/OS divergence (permissions, line endings, UID/GID): prefer named Docker volumes; align `remoteUser` UID when feasible.
- Windows credential managers: rely on `GH_TOKEN`/env where mounts are unreliable; document limitations.
- Performance regressions with hooks: keep hook commands lightweight; allow opt‑out; benchmark in CI.

### Status tracking

- M0: shipped (SC11 — layered image scaffolding lands at packaging/devcontainers/)
- M1: shipped (SC11 Commit 1 — `agent-harbor-nix-base` Dockerfile + recipe + Docker dispatch in ah-vm-recipe)
- M2: shipped (SC11 Commit 2 — `agent-harbor-agents-base` Dockerfile + recipe; agentic CLIs installed via Nix from `aiCodingAgents`)
- M3: shipped (SC11 Commit 3 — `containerEnv` allowlist expanded in devcontainer.json: OPENAI/ANTHROPIC/OPENROUTER/HUGGING_FACE_HUB_TOKEN + GITHUB/GITLAB/BITBUCKET tokens)
- M4: shipped (SC11 Commit 3 — per-language cache volumes added: npm/yarn/pnpm/pip/go-build/go-mod, on top of the pre-existing nix-store + cargo caches)
- M5: shipped (SC11 Commit 5 — `.devcontainer/ah-healthcheck` + `ah repo check` with `--json` and `--host` fallback paths)
- M6: partial (SC11 Commit 2 — hook directories + `ah-emit-session-moment` helper; SC25 commit `737edbf93` — per-agent hook scripts emit `SessionMoment` events via a UDS POST to the in-VM recorder. **Recorder-side ingestion endpoint (`/v1/session-moments`) is the remaining piece** — tracked as a follow-up under the AHR Event Fusion spec.)
- M7: pending (cross-platform CI matrix)
- M8: pending (GHCR publication + SBOM)
- M9: pending (docs site updates)

### Change log

- 2026-06-15: SC11 Commits 1–5 land the four-layer base image set (Layer-2 nix-base, Layer-2.5 agents-base, Layer-3 project, Layer-4 starting-point) plus the `ah vm starting-point` and `ah repo check` CLI integrations.
- 2026-06-15 (SC25): commit `eb7d967ae` ships `ah health --caches` (closes C4b — Devcontainer-Cache-Guidelines cache-mount inventory).
- 2026-06-15 (SC25): commit `737edbf93` promotes M6 from STUB to PARTIAL — per-agent hook scripts emit `SessionMoment` events via UDS POST to the in-VM recorder; recorder-side ingestion endpoint remains as the only follow-up gap.
- 2026-06-15 (SC25): commit `22d7a7e8e` closes C3 — `DockerOrchestrator` now properly implements the `VmOrchestrator` trait (was a stub in earlier SC10–SC11 commits).


---

Archived milestone status record. See the [Org successor](../../../../milestones/AH-Server-Consolidation.plan.org) and the [migration inventory](../README.md).
