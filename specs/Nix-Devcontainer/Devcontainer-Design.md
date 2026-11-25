## Devcontainer Design — Requirements, Rationale, Implementation

### Scope

Define a layered devcontainer architecture for Agent Harbor:

- A lower‑level Nix devcontainer base that standardizes Nix, caches, and host↔guest cache sharing.
- An Agents Base Image that builds on the Nix base and ships all supported agentic CLIs plus the framework glue for task execution, recording, and credential propagation.
- Downstream project images that extend the Agents Base Image by adding a project‑specific Nix devshell for building/testing that codebase.

This document describes requirements, rationale, and implementation details. Nix base specifications live under `docs/nix-devcontainer/`.

### Requirements

- Provide a consistent developer experience across Linux, macOS, and Windows (Docker Desktop/WSL) with minimal host prerequisites.
- Support all agentic CLIs integrated by agents‑workflow (see per‑agent docs under `docs/agents/`).
- Implement credential propagation: when host is authenticated to a provider, the guest resolves the same credentials without re‑login.
- Provide persistent build caches and Nix store layers across container rebuilds; enable optional host↔guest cache sharing for language package managers.
- Integrate execution hooks needed by Agent Time‑Travel (timeline SessionMoments, FsSnapshot triggers) without interfering with normal shell use.
- Keep secrets out of images; use runtime env/secrets and read‑only mounts; be auditable.

### Design Rationale

- Layering separates concerns:
  - The base image (e.g., Nix or other supported systems) focuses on reproducibility and performant builds via shared caches.
  - Agents base concentrates agent tools, shell setup, recording hooks, and credential bridges.
  - Projects remain small: typically just a `devcontainer.json` and a project-specific devshell or environment definition.
- While Nix is very well supported and is a common choice for project dependencies and toolchains, derived projects are not required to use Nix. Other systems that offer efficient cache sharing and reproducibility, such as SPack, may also be supported to a high degree.
- Cache sharing is opt-in and explicit per package manager to avoid accidental leakage and permission issues.
- Credential propagation prioritizes agent-approved mechanisms (env vars, config files, OS agents) and relies on read-only host mounts or forwarded sockets where feasible.

### Layered Images

1. Nix Devcontainer Base (see `docs/nix-devcontainer/`)
   - Installs Nix (flakes enabled), configures substituters/cachix.
   - Declares persistent volumes for `/nix`, Nix DB, and general caches.
   - Provides optional shared cache mounts for common package managers (npm/pnpm/yarn, pip/pipx, cargo, go, maven/gradle, etc.).
   - Exposes a thin entrypoint that sources project devshell when present.

> **SC27/SC28 — Layer 2 flavors (two-flavour devcontainer split).**
> The Layer-2 AH base image ships in **two parallel flavors** for
> both the VM substrate (SC27) and the devcontainer substrate
> (SC28):
>
> | Substrate    | Family A (NixOS)                       | Family B (Ubuntu)                       |
> | ------------ | -------------------------------------- | --------------------------------------- |
> | VM (SC27)    | `ah-linux-nixos-base`                  | `ah-linux-ubuntu-base`                  |
> |              | `packaging/sc27-base-images/nixos/`    | `packaging/sc27-base-images/ubuntu/`    |
> | Devcontainer | `agent-harbor-nixos-devcontainer-base` | `agent-harbor-ubuntu-devcontainer-base` |
> |              | `packaging/devcontainers/nixos-base/`  | `packaging/devcontainers/ubuntu-base/`  |
>
> - **Family A** — built from this repo's flake. The VM artifact is
>   a full NixOS system (`nixosConfigurations.ah-linux-nixos-base-<arch>`);
>   the devcontainer artifact is an OCI image produced by
>   `pkgs.dockerTools.buildLayeredImage` (`packages.<system>.ah-devcontainer-nixos-base`).
>   Both ship the flake-built `pkgs.ah` derivation; the binary
>   resolves against the image's own Nix store, so it works on any
>   host without the cross-store interpreter mismatch SC26
>   documented.
> - **Family B** — built via a Dockerfile that runs
>   `install/install.sh --native`. The VM artifact is a full Ubuntu
>   24.04 disk image; the devcontainer artifact is an OCI image
>   layered on `mcr.microsoft.com/vscode/devcontainers/base:ubuntu-24.04`.
>   Both carry a static-musl `ah` binary from
>   `apt.agent-harbor.com` (no `/nix/store` references; no Nix
>   installed).
>
> Both flavors expose the same Layer-2 surface (`ah` CLI,
> `ah-enrollment-daemon` systemd unit, `ah-enroll` (UID 602) /
> `agent` (UID 605) users, the SC17 MITM CA + trace-shim install
> paths, tini + `ah-container-entrypoint.sh` as PID-1).
>
> The agents-base image (Layer 2.5) and the project image (Layer 3)
> work on top of either flavor — the recipe's `[base]` block
> expresses the choice via the `flavor = "nixos" | "ubuntu" | "hybrid"`
> field (see [`Project-VM-Recipes.md`](../Project-VM-Recipes.md)).
> Layer 2.5 ships three Dockerfile variants under
> `packaging/devcontainers/agents-base/` —
> `Dockerfile.nixos`, `Dockerfile.ubuntu`, and `Dockerfile.legacy-hybrid`
> — and Layer 3 (`.devcontainer/Dockerfile`) honours a
> `BASE_FLAVOR` build arg that flips the whole chain in one step.
>
> **Hybrid alias (deprecated).** The SC11 `agent-harbor-nix-base`
> image was renamed to `agent-harbor-nix-on-ubuntu-base` in SC28
> (Ubuntu with Nix installed; **not** NixOS). It is kept as a
> deprecation alias for one release window so existing consumers
> continue to work; new consumers should pick Family A or Family B.
> It carries neither `ah` nor `agentharborfs-daemon`; both arrive in the
> project's Layer 3, so the bare image refuses to start (§ Requirements on
> a devcontainer definition, item 5; W2 (a), approved by Zahary Karadjov,
> 2026-11-23).
> See `packaging/devcontainers/nix-on-ubuntu-base/README.md`.
>
> **Live build / publish.** → See
> [`Linux-Build-Host-Required-Work.md §3` + `§4`](../Linux-Build-Host-Required-Work.md)
> for the per-family build commands and the blockers that gate them
> on a macOS dev host (no native aarch64-linux closure builder; no
> public `apt.agent-harbor.com` yet).

2. Agents Base Image
   - FROM: Nix Devcontainer Base.
   - Installs all supported agentic CLIs using Nix. The list of agents is shared with the agent-harbor Nix package, defined at the root of this repository, ensuring consistency between the devcontainer and the Nix package set.
   - Prepares integration with agent‑provided hook mechanisms (e.g., Claude Code hooks) to emit SessionMoments and trigger FsSnapshots.
   - Prepares netrc/SSH/gh credential bridges (runtime only; nothing baked into the image).

3. Project Image
   - FROM: Agents Base Image.
   - Adds project `flake.nix`/`devshell` and any extra tools.
   - Optionally extends cache mounts for project‑specific package managers.

### devcontainer.json (reference)

Downstream projects consume the base like this (illustrative). The example
follows § Requirements on a devcontainer definition: the user is `agent`, the
image's entrypoint stays PID 1, the marker is set, and no `runArgs` are added.

<!-- Amended by D11′; approved by Zahary Karadjov, 2026-11-21 (G6 v5). -->

```json
{
  "name": "agent-harbor-dev",
  "image": "ghcr.io/blocksense/agent-harbor-agents-base:latest",
  "features": {},
  "remoteUser": "agent",
  "overrideCommand": false,
  "updateRemoteUserUID": true,
  "containerEnv": {
    "AH_EXECUTION_ENVIRONMENT": "devcontainer",
    "NIX_CONFIG": "experimental-features = nix-command flakes"
  },
  "mounts": [
    "source=ah-nix-store,target=/nix,type=volume",
    "source=ah-cache-home,target=/home/agent/.cache,type=volume",
    "source=ah-cargo,target=/home/agent/.cargo,type=volume",
    "source=ah-go-cache,target=/home/agent/.cache/go-build,type=volume",
    "source=ah-go-mod,target=/home/agent/go/pkg/mod,type=volume"
  ],
  "customizations": {
    "vscode": {
      "settings": {
        "terminal.integrated.defaultProfile.linux": "zsh"
      },
      "extensions": ["ms-vscode-remote.remote-containers"]
    }
  },
  "postCreateCommand": "./codex-setup || true"
}
```

### Credential Propagation Framework

Principles:

- Never bake secrets into images. Use runtime environment variables, forwarded agents/sockets, and read‑only mounts of host config where safe.
- Normalize through the shell setup scripts so agent CLIs find credentials predictably.

Mechanisms:

- Env pass-through: Allowlist known in-container credential names
  (examples: `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`,
  `OPENROUTER_API_KEY`, `HUGGING_FACE_HUB_TOKEN`, `GITHUB_TOKEN`,
  `GITLAB_TOKEN`, `BITBUCKET_TOKEN`), but project devcontainer
  configs with elevated capabilities MUST NOT map those names directly
  from same-named host variables. Use explicit opt-in host variables
  such as `AH_DEVCONTAINER_OPENAI_API_KEY` and
  `AH_DEVCONTAINER_GITHUB_TOKEN`, forwarded to the conventional
  in-container names only at runtime.
- Git hosting: generate `~/.netrc` from `GITHUB_TOKEN`/`GITLAB_TOKEN`/`BITBUCKET_TOKEN` (as in `codex-setup`).
- GitHub CLI and Copilot CLI: prefer `gh auth` state by mounting `~/.config/gh/hosts.yml` read‑only or exporting `GH_TOKEN` if org policy allows.
- SSH agent forwarding: mount `SSH_AUTH_SOCK` and pass through `~/.ssh/known_hosts` read‑only; avoid copying private keys.
- Cloud SDKs: allow optional read‑only mounts of provider config (e.g., `~/.aws`, `~/.config/gcloud`) when required by a specific agent; otherwise rely on env‑based credentials.

Each agent’s exact mapping is captured in `docs/agents/<tool>.md` and validated in CI with probe commands (e.g., `gh auth status`, minimal API ping for OpenAI/Anthropic).

### Time‑Travel Event Emission in Devcontainer

- Use agent tool built‑in hooks (e.g., Claude Code hooks) to emit SessionMoment events at tool boundaries and important milestones. Shell‑level hooks are not used.
- Projects may ship hook scripts under `.claude/hooks/` or equivalent per‑agent location. The devcontainer ensures these paths are available and executable.

### Snapshot Providers in a Devcontainer

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (D7″ of the G6 v5 draft, as drafted).

The container's filesystem already isolates the agent from the user's machine,
so a session in a devcontainer prepares its workspace without a snapshot
provider unless fs-snapshots are requested. It works in place in the
container's checkout. Branching always works: every devcontainer runs
AgentHarborFS over the interpose transport from container start, and
`ah branch create` uses it. The rule, the detection and what "requested" means
are in
[CLI-FS-Snapshot-Provider-Selection.md § Inside a devcontainer](../CLI-FS-Snapshot-Provider-Selection.md#inside-a-devcontainer).
What a definition must provide for this, and for running both under Agent
Harbor and in VS Code, is in § Requirements on a devcontainer definition.
Forking a session into a new container of its own is specified in
[Devcontainer-Forking.md](../Devcontainer-Forking.md).
`ah health` in a devcontainer reports:

- the environment it detected and its source (marker or fallback);
- that the session workspace uses no provider by default;
- whether the AgentHarborFS daemon is running, its socket and its store;
- when the daemon is not running, the reason the entrypoint recorded.

### Requirements on a devcontainer definition

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (D11′ and P1 (no) of the G6 v5 draft;
item 5 amended by P6: the daemon runs as `agent`, not root). Item 5 amended
by W1 (the store is `0700`), W2 (a) (the bare nix-on-ubuntu hybrid refuses to
start) and W3 (a) (no-new-privileges on the daemon), approved by Zahary
Karadjov, 2026-11-23.

A **devcontainer definition** is an image together with the start-up options
that whoever starts it applies. Agent Harbor starts it when `--sandbox` selects
a container (`--sandbox-type devcontainer`). It builds the image from the
project's `.ah/devcontainer-recipe.toml` and applies its own `docker run`
options. It reads no `devcontainer.json`. VS Code (and the Dev Containers CLI)
start it from `.devcontainer/devcontainer.json`. One definition serves both
when the image meets the requirements below and each tool's start-up options
follow them. The Agent Harbor base images (Family A, Family B and the
agents-base layer) meet the image requirements, so a project image built `FROM`
them inherits that. A project that brings its own image meets them itself.

1. **The checkout.**
   - Under `--sandbox`, Agent Harbor puts a copy of the session's starting
     point into the project image, at the recipe's
     `[layer3_source].destination`. It bind-mounts nothing from the host. The
     destination MUST be inside the session identity's home (`/home/agent`),
     which is the directory the in-container executor serves
     ([Executor-Enrollment.md § 6.9](../Executor-Enrollment.md#69-hosted-workspace-operations)).
     The image MUST NOT declare a `VOLUME` at or above that path.
   - In VS Code, `workspaceMount` and `workspaceFolder` provide the checkout.
     By default that is a bind mount of the host folder at
     `/workspaces/<folder>`. `workspaceFolder` MUST NOT be the recipe's
     destination path.
   - Nothing in the image (entrypoint, profile scripts, lifecycle commands)
     may assume either path. A command that needs the checkout takes it from
     its working directory or from `${containerWorkspaceFolder}`.
2. **The execution-environment marker.**
   - The image sets `AH_EXECUTION_ENVIRONMENT=devcontainer` in its `ENV`.
   - The Agent Harbor launcher passes it again with `--env`.
   - A `devcontainer.json` whose image does not inherit it from an Agent
     Harbor base sets it in `containerEnv`.
   - A definition MUST NOT set `host` there.
3. **Requesting fs-snapshots for sessions.**
   - `AH_FS_SNAPSHOTS` naming a provider in the container's environment
     requests fs-snapshots for every session the container serves.
   - The Agent Harbor launcher sets it to the launch's named provider, and
     sets nothing for `auto` or `disable`.
   - In VS Code, a definition that wants every session snapshotted sets it in
     `containerEnv`.
   - The request governs how sessions prepare their workspaces. It does not
     start or stop the AgentHarborFS daemon, which runs in every container
     (item 5).
4. **The entrypoint.**
   - The image's `ENTRYPOINT` is `tini --` followed by the image's
     `ah-container-entrypoint`. A definition opened in VS Code sets
     `"overrideCommand": false`, so that this entrypoint is PID 1 under both
     tools.
   - <!-- Amended in WA3f (D11′, approved by Zahary Karadjov, 2026-11-21):
     without this the "given none" cases below never occur. -->
     The image declares no `CMD`, so that a container started with no
     command reaches the entrypoint with none.
   - The entrypoint first starts the AgentHarborFS daemon (item 5), then
     dispatches:
     - given a command, it runs it. That covers the Agent Harbor launcher's
       enrollment command, `docker exec`, and an interactive shell;
     - given none, with `AH_BOOTSTRAP_PAYLOAD_BASE64` set, it runs the
       enrollment agent;
     - given none, otherwise, with stdin a terminal, it runs a login shell;
     - given none, otherwise, it waits until it is signalled, so that a tool
       which attaches later finds the container running.
   - `postStartCommand` and `postCreateCommand` MUST NOT start the daemon and
     MUST NOT be needed for an agent session, because Agent Harbor does not run
     them. They may carry VS Code-only conveniences such as cache syncs. A
     failing lifecycle command MUST NOT stop the container.
5. **The branch provider.** Every container runs `agentharborfs-daemon`,
   whether or not fs-snapshots were requested, so that `ah branch` works in it.
   - The daemon runs as the `agent` user (item 6), never as root, and holds no
     capability.
     <!-- Amended by W3 (a); approved by Zahary Karadjov, 2026-11-23. -->
     It runs with no-new-privileges (`PR_SET_NO_NEW_PRIVS`), so that neither
     it nor anything it starts gains privileges through a setuid program such
     as `sudo`, whatever sudo rule the image gives `agent`. The one exception
     is a container whose sessions named `agentharborfs-fuse`
     (`AH_FS_SNAPSHOTS`, item 3): FUSE mounting needs the setuid
     `fusermount3`. The entrypoint starts it before dispatching. When the
     entrypoint runs as root, as the Agent Harbor launcher starts it, it drops
     to `agent` for the daemon alone and keeps root for the rest of its work.
     When the entrypoint runs as `agent`, it starts the daemon directly. An
     entrypoint that runs as any other user does not meet this definition.
   - Its state directory is `AGENTHARBORFS_STATE_DIR` (default
     `/tmp/agentharborfs-daemon`), and its persistent store is
     `<state directory>/store`. It runs with
     `--backstore-mode Persistent --backstore-root <state directory>/store`
     and no `--branch-view`.
   - The socket is `<state directory>/agentharborfs.sock`. The image sets
     `AGENTHARBORFS_INTERPOSE_SOCKET` to it in its `ENV`, so that every process
     in the container finds it, `docker exec` and VS Code terminals included.
   - The state directory, the store and the socket are owned by `agent`, with
     the group `ah-enroll-client`. The directory is mode `2750` and the socket
     mode `0660`. `ah-enroll` is in that group, so the in-container executor
     reaches the socket. Nothing under the state directory is owned by root.
     <!-- Amended in WA3f (implementation detail the approved text left open;
     D11′ with P6, approved by Zahary Karadjov, 2026-11-21): the store's mode,
     the daemon's account membership and the recorded-reason file. -->
     <!-- Amended by W1; approved by Zahary Karadjov, 2026-11-23. -->
     The store is mode `0700`: only `agent` reads the raw store, and every
     other account reaches branches through the socket, which applies the
     branch rules. `agent` is a member of `ah-enroll-client`,
     so that an entrypoint running as `agent` can give the directory and the
     socket to that group. The entrypoint records the reason the daemon is not
     running in `<state directory>/agentharborfs-daemon.unavailable`, and the
     running daemon's PID in `agentharborfs-daemon.pid`; the daemon's output
     goes to `agentharborfs-daemon.log`.
   - **At start**, if `agentharborfs-daemon` is not on `PATH`, the state checks
     fail, the daemon exits, or the socket is not usable within
     `AGENTHARBORFS_READY_TIMEOUT_SECONDS` (default 10), the entrypoint reports
     why and exits non-zero. A container that cannot branch does not meet this
     definition.
     <!-- Amended by W2 (a); approved by Zahary Karadjov, 2026-11-23. -->
     This includes the deprecated nix-on-ubuntu hybrid base used on its own:
     it carries no daemon by design, so the bare image refuses to start and
     names the missing daemon. An image built on it adds the daemon in its
     own layer (the project's Layer 3).
   - **During the workload**, if the daemon exits, the entrypoint records why
     and starts it again, as `agent`, on the same store. The store reopens at
     its last committed transaction, so committed branches and snapshots
     survive, but processes connected to the old daemon lose their connection.
     - After three restarts within 60 s it stops trying.
     - Then, if the container's sessions requested an `agentharborfs*`
       provider, it ends the container with a non-zero status.
     - Otherwise the workload keeps running, and `ah branch create` fails with
       the recorded reason (§ Snapshot Providers in a Devcontainer).
   - The daemon is stopped cleanly (`SIGTERM`, final commit) when the container
     stops.
6. **Users and UIDs.**
   - The image provides `ah-enroll` (UID 602, the in-container executor's own
     identity) and `agent` (UID 605, home `/home/agent`, the identity that
     sessions and the VS Code user run as: `"remoteUser": "agent"`).
   - It also provides the narrow sudoers rule that lets `ah-enroll` run the
     internal privilege-drop helper as root.
   - The Agent Harbor launcher starts the container as `root` (`--user root`).
   - VS Code may rewrite `agent`'s UID and GID to the host user's
     (`updateRemoteUserUID`, on by default on Linux). It does not when the
     host UID already belongs to an image account.
   - Nothing in the image may depend on `agent`'s numeric UID after the image
     is built. Ownership checks compare against `id -u` at run time, and files
     are owned by name.
7. **Capabilities and devices.**
   - A definition requests no added capability, device or relaxed confinement:
     no `--privileged`, no `CAP_SYS_ADMIN`, no `/dev/fuse`, no
     `apparmor=unconfined`. The branch provider of item 5 needs none of them.
   - The only provider that needs them is a named `agentharborfs-fuse`. The
     Agent Harbor launcher adds `--device /dev/fuse`, `--cap-add SYS_ADMIN` and
     `--security-opt apparmor=unconfined` only to a launch that names it.
   - A `devcontainer.json` does not request them for a provider. Btrfs and ZFS
     need the host's block devices and snapshots daemon, which a container
     does not have, so a launch that names them fails.
   - `seccomp=unconfined` is not a snapshot capability. The launcher passes it
     so that agents' own sandboxes (bubblewrap) can create user namespaces, and
     a definition may request it for the same reason.
8. **Required tools.** The image provides:
   - `ah`, at or above the recipe's `min_ah_version`;
   - `agentharborfs-daemon` and the AgentHarborFS interpose shim
     (`libagentharborfs_interpose_shim.so`);
   - `git`;
   - a POSIX `sh`, `bash`, `env`, `sudo`, `tini` and CA certificates;
   - the agent CLIs of the agents-base layer.

   The FUSE userland (`fuse3`, `/etc/fuse.conf` with `user_allow_other`) is
   needed only by a launch that names `agentharborfs-fuse`, and may be left
   out.

9. **Features.**
   - Agent Harbor does not apply devcontainer Features. Everything an agent
     session needs MUST be in the image: its Dockerfile, or the recipe's Layer-3
     and Layer-4 stages. It must not come from `features`.
   - A definition MAY list Features that only serve VS Code.
   - A Feature that adds capabilities, devices, mounts or an entrypoint is held
     to items 4 and 7.
10. **What Agent Harbor ignores.** Under `--sandbox`, every start-up option in
    `devcontainer.json` is ignored. That includes `workspaceMount`,
    `workspaceFolder`, `mounts`, `runArgs`, `capAdd`, `privileged`,
    `securityOpt`, `init`, `containerEnv`, `remoteEnv`, `remoteUser`,
    `containerUser`, `updateRemoteUserUID`, `overrideCommand`, `forwardPorts`,
    `portsAttributes`, `features`, `customizations`, `shutdownAction` and every
    lifecycle command. Agent Harbor uses the image and its own options in their
    place:
    - no host mounts;
    - its own environment (items 2 and 3);
    - `root` as the start user, with sessions run as `agent`;
    - no published ports;
    - its own command.

    A definition is correct for Agent Harbor when the image alone, started that
    way, meets items 1 to 9.

### Caching and Host↔Guest Cache Sharing

- Persistent volumes for: `/nix`, language caches (Cargo, Go, npm/pnpm/yarn, pip, maven/gradle), and compiler caches (sccache/ccache).
- Build systems: support Bazel (`--disk_cache`, `--repository_cache`) and Buck2 (dir/HTTP cache) via mounted cache paths and project config.
- Host↔guest sharing guidelines and test plans are defined in `docs/nix-devcontainer/cache-guidelines.md` and `test-suite.md`.
- For Windows hosts, prefer Docker volumes over bind mounts to avoid permission/line‑ending pitfalls; on macOS/Linux, bind mounts are acceptable for read‑only config.

### Implementation Details

- User/UID: see § Requirements on a devcontainer definition, item 6.
- Entrypoint: see § Requirements on a devcontainer definition, items 4 and 5.
  <!-- Both lines amended by D11′; approved by Zahary Karadjov, 2026-11-21 (G6 v5). -->
- Health: ship `ah health` checks for snapshot providers, Nix, caches, gh/ssh/auth readiness.
- Security: secrets via env or forwarded sockets; config mounts read‑only; no tokens written to image layers.

### Testing and CI

- Cold/warm build benchmarks with and without caches.
- Credential probes for each agent (non‑destructive): `gh auth status`, short `curl` to model/provider endpoints when keys present.
- Time‑travel hook smoke tests: run a few commands and verify SessionMoments are emitted.
- Bazel/Buck2 cache smoke tests: verify host‑prewarmed cache reuse and warm speedups; gate mounts by compatibility.
- Multi‑OS smoke tests: verify Mutagen sessions, fence latency, and `run_everywhere` execution on tagged followers.
- Cross‑platform matrix: Linux, macOS (Docker Desktop), Windows (WSL2/Hyper‑V).

### Migration Plan

- Phase 1 (this repo): build and publish `agents‑workflow‑nix‑base` and `agents‑workflow‑agents‑base` images to a registry (e.g., GHCR).
- Phase 2 (extraction): split Nix base to a standalone repo; keep Agents base here, pinning base by digest.

### Open Questions

- Exact per‑agent credential files and minimal scopes (document in `docs/agents/`).
- Which package manager caches to enable by default vs opt‑in.
- Windows credential manager integrations (e.g., Git Credential Manager) via bind vs env.
