/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The head-to-head comparison behind the Sandboxing & Security page: four ways
 * to run a coding agent, compared capability by capability.
 *
 * Cell text is plain copy in which a span in backticks is a literal (a flag,
 * path or command), rendered in monospace.
 *
 * Every Agent Harbor cell describes what ships today, or carries
 * `availability: 'planned'` and says so. Claims about the other approaches are
 * limited to their documented, default behaviour:
 * - Bubblewrap: https://github.com/containers/bubblewrap (bwrap(1));
 * - Docker: https://docs.docker.com/engine/containers/resource_constraints/,
 *   https://docs.docker.com/engine/network/,
 *   https://docs.docker.com/engine/security/rootless/.
 */

/** The approaches the matrix compares, in column order. */
export type ColumnId = 'host' | 'bubblewrap' | 'docker' | 'agent-harbor';

/** The capability groups the matrix can be filtered by. */
export type Highlight = 'snapshots' | 'gating' | 'limits' | 'isolation';

/** How fully an approach provides a capability. */
export type Support = 'yes' | 'partial' | 'no';

/** Whether an Agent Harbor capability ships today. */
export type Availability = 'shipped' | 'planned';

export interface ComparisonColumn {
  id: ColumnId;
  label: string;
  /** One line on what the approach is. */
  summary: string;
}

export interface ComparisonCell {
  support: Support;
  text: string;
  /** Set on Agent Harbor cells only. */
  availability?: Availability;
  /** Set on an Agent Harbor cell that holds on Linux only. */
  platforms?: 'linux';
}

export interface ComparisonRow {
  id: string;
  highlight: Highlight;
  capability: string;
  cells: Record<ColumnId, ComparisonCell>;
}

export const comparisonColumns: ComparisonColumn[] = [
  {
    id: 'host',
    label: 'Unsandboxed host',
    summary: 'The agent runs as you, with everything you can reach.',
  },
  {
    id: 'bubblewrap',
    label: 'Bubblewrap',
    summary: 'A namespace wrapper configured by command-line flags.',
  },
  {
    id: 'docker',
    label: 'Docker container',
    summary: 'An image-based container run by the Docker daemon.',
  },
  {
    id: 'agent-harbor',
    label: 'Agent Harbor',
    summary: 'A sandbox built for coding agents, on every session.',
  },
];

export const highlightOrder: Highlight[] = ['snapshots', 'gating', 'limits', 'isolation'];

export const highlightLabels: Record<Highlight, string> = {
  snapshots: 'Copy-on-write snapshots',
  gating: 'Permission gating',
  limits: 'cgroups v2 limits',
  isolation: 'Isolation & network',
};

export const comparisonRows: ComparisonRow[] = [
  // --- Copy-on-write snapshots -------------------------------------------
  {
    id: 'cow-workspace',
    highlight: 'snapshots',
    capability: 'A throwaway copy-on-write workspace per session',
    cells: {
      host: { support: 'no', text: 'Works directly in your checkout.' },
      bubblewrap: {
        support: 'partial',
        text: '`--tmpfs` and `--overlay` can catch writes, but leave no branch to keep or resume.',
      },
      docker: {
        support: 'partial',
        text: 'Image layers are copy-on-write; a bind-mounted workspace is not.',
      },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        text: 'An AgentHarborFS, ZFS or Btrfs branch, shown at the repository’s own path.',
      },
    },
  },
  {
    id: 'workspace-rollback',
    highlight: 'snapshots',
    capability: 'Snapshot the workspace and branch from a snapshot',
    cells: {
      host: {
        support: 'partial',
        text: 'Git restores committed work; there is no snapshot of the workspace.',
      },
      bubblewrap: { support: 'no', text: 'No snapshot support.' },
      docker: {
        support: 'partial',
        text: '`docker commit` captures a whole container, not a workspace.',
      },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        text: '`ah snapshot` and `ah branch`, on AgentHarborFS, ZFS, Btrfs or a Git fallback.',
      },
    },
  },
  {
    id: 'warm-caches',
    highlight: 'snapshots',
    capability: 'Parallel sessions reuse warm build caches',
    cells: {
      host: { support: 'partial', text: 'One checkout, so sessions collide.' },
      bubblewrap: { support: 'partial', text: 'Only the caches you bind by hand.' },
      docker: { support: 'partial', text: 'Volumes or a rebuilt image per toolchain.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        text: 'Each branch shares unchanged files, build output included, with its source.',
      },
    },
  },

  // --- Permission gating --------------------------------------------------
  {
    id: 'file-access-approval',
    highlight: 'gating',
    capability: 'Approve a file access while the agent waits',
    cells: {
      host: { support: 'no', text: 'Only the agent’s own prompts, which a bypass flag turns off.' },
      bubblewrap: { support: 'no', text: 'Policy is fixed at launch.' },
      docker: { support: 'no', text: 'Mounts are fixed at container start.' },
      'agent-harbor': {
        support: 'no',
        availability: 'planned',
        text: 'Planned: the sandbox pauses the call, you approve, and the call completes with no restart.',
      },
    },
  },
  {
    id: 'domain-approval',
    highlight: 'gating',
    capability: 'Approve a new network domain at runtime',
    cells: {
      host: { support: 'no', text: 'The agent reaches any host.' },
      bubblewrap: { support: 'no', text: 'Network is all or nothing (`--unshare-net`).' },
      docker: { support: 'no', text: 'No per-domain approval.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        platforms: 'linux',
        text: 'The egress broker: the agent asks, you approve, and only that host opens.',
      },
    },
  },
  {
    id: 'credentials-hidden',
    highlight: 'gating',
    capability: 'Your tools in place, your credentials hidden',
    cells: {
      host: { support: 'no', text: 'Every file you can read, keys included.' },
      bubblewrap: {
        support: 'partial',
        text: 'You list every bind and every hidden path yourself.',
      },
      docker: {
        support: 'partial',
        text: 'Host files stay out, so the toolchain must be rebuilt in the image.',
      },
      'agent-harbor': {
        support: 'partial',
        availability: 'shipped',
        platforms: 'linux',
        text: 'The host stays readable in place; `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/gcloud`, `~/.kube`, `~/.docker` and browser profiles are hidden. Other tokens and environment variables stay readable.',
      },
    },
  },

  // --- cgroups v2 limits --------------------------------------------------
  {
    id: 'process-limit',
    highlight: 'limits',
    capability: 'Process-count ceiling (fork-bomb containment)',
    cells: {
      host: { support: 'no', text: 'Only your user’s system-wide limits.' },
      bubblewrap: { support: 'no', text: 'No cgroup management.' },
      docker: { support: 'yes', text: '`--pids-limit`, when you set it.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        platforms: 'linux',
        text: '`pids.max` on every sandbox: 256 per CPU, at least 1024, unless you set `--pids-max`.',
      },
    },
  },
  {
    id: 'memory-limit',
    highlight: 'limits',
    capability: 'Memory ceiling',
    cells: {
      host: { support: 'no', text: 'A runaway build can push the host into the OOM killer.' },
      bubblewrap: { support: 'no', text: 'No cgroup management.' },
      docker: { support: 'yes', text: '`--memory`, when you set it.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        platforms: 'linux',
        text: '`memory.max` on every sandbox (80% of host memory each, by default) with swap off; `memory.high` when you set it.',
      },
    },
  },
  {
    id: 'cpu-limit',
    highlight: 'limits',
    capability: 'CPU quota',
    cells: {
      host: { support: 'no', text: 'None.' },
      bubblewrap: { support: 'no', text: 'No cgroup management.' },
      docker: { support: 'yes', text: '`--cpus`, when you set it.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        platforms: 'linux',
        text: '`cpu.max`, when you set `--cpu-max`.',
      },
    },
  },

  // --- Isolation & network ------------------------------------------------
  {
    id: 'network-default',
    highlight: 'isolation',
    capability: 'No general network access unless you allow it',
    cells: {
      host: { support: 'no', text: 'Full network, LAN and cloud metadata included.' },
      bubblewrap: {
        support: 'partial',
        text: 'Only with `--unshare-net`, which leaves no way out.',
      },
      docker: { support: 'no', text: 'A bridge network with egress by default.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        text: 'On Linux and macOS, only the agent’s own model endpoint by default; on Windows, only the host’s loopback. Other egress is an explicit opt-in.',
      },
    },
  },
  {
    id: 'egress-allowlist',
    highlight: 'isolation',
    capability: 'Egress allowlist by host name',
    cells: {
      host: { support: 'no', text: 'None.' },
      bubblewrap: { support: 'no', text: 'None.' },
      docker: { support: 'partial', text: 'IP rules in the host firewall, written by you.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        platforms: 'linux',
        text: 'A filtering DNS resolver inside the sandbox admits only the hosts you list.',
      },
    },
  },
  {
    id: 'process-isolation',
    highlight: 'isolation',
    capability: 'Own processes and ports per session',
    cells: {
      host: { support: 'no', text: 'Sessions share ports and can signal each other.' },
      bubblewrap: { support: 'yes', text: 'PID and network namespaces, when you ask for them.' },
      docker: { support: 'yes', text: 'Per-container namespaces.' },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        platforms: 'linux',
        text: 'PID, network, mount, IPC and UTS namespaces on every sandbox.',
      },
    },
  },
  {
    id: 'nested-containers',
    highlight: 'isolation',
    capability: 'Containers inside the sandbox',
    cells: {
      host: { support: 'yes', text: 'Through the host’s own Docker daemon.' },
      bubblewrap: { support: 'partial', text: 'Wired by hand, device by device.' },
      docker: {
        support: 'partial',
        text: 'Needs a privileged container or the host’s Docker socket.',
      },
      'agent-harbor': {
        support: 'partial',
        availability: 'shipped',
        platforms: 'linux',
        text: 'Rootless Podman under `ah sandbox --allow-containers`; agent launches hide `/dev/fuse`. The host’s Docker socket is never exposed.',
      },
    },
  },
  {
    id: 'platforms',
    highlight: 'isolation',
    capability: 'Native on Linux, macOS and Windows',
    cells: {
      host: { support: 'yes', text: 'Whatever you run on.' },
      bubblewrap: { support: 'no', text: 'Linux only.' },
      docker: {
        support: 'partial',
        text: 'A Linux VM on macOS; Linux or Windows containers on Windows.',
      },
      'agent-harbor': {
        support: 'yes',
        availability: 'shipped',
        text: 'Namespaces on Linux, Seatbelt on macOS, Detours hooks on Windows. Resource limits and network allowlists are Linux only.',
      },
    },
  },
];
