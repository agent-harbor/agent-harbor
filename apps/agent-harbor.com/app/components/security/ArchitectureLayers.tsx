/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

interface Layer {
  id: string;
  name: string;
  what: string;
  how: string;
}

/**
 * The layers of a Linux sandbox, from the process that starts it down to the
 * network. Each describes shipped behaviour of the native Linux engine.
 */
export const linuxLayers: Layer[] = [
  {
    id: 'launcher',
    name: 'Launcher & supervisor',
    what: 'Stay out of the agent’s reach.',
    how: 'The process that starts the sandbox, and everything that holds your accounts, runs outside it. The sandbox dies with its launcher, so nothing keeps running after you stop a session.',
  },
  {
    id: 'namespaces',
    name: 'Namespaces',
    what: 'Give each session its own world.',
    how: 'Unprivileged user, PID, mount, network, IPC and UTS namespaces. ps and kill see only the session’s processes, and two sessions can bind the same port.',
  },
  {
    id: 'filesystem',
    name: 'Filesystem view',
    what: 'Your tools where you expect them, your secrets nowhere.',
    how: 'The host appears at its usual paths. Credential directories are covered, /tmp is private, and the workspace can be a copy-on-write branch. Static mode seals everything else read-only.',
  },
  {
    id: 'syscalls',
    name: 'System calls',
    what: 'Close the doors a build never needs.',
    how: 'Delegated agent sessions run under a seccomp filter that refuses kernel keyrings, bpf, io_uring, module loading, new namespaces and terminal input injection. Workloads run with no capabilities and no_new_privs.',
  },
  {
    id: 'resources',
    name: 'Resources',
    what: 'Keep one session from starving the machine.',
    how: 'A cgroup v2 subtree per sandbox with pids.max, memory.max and swap off, plus memory.high and cpu.max when set. Teardown kills every process left in it.',
  },
  {
    id: 'network',
    name: 'Network',
    what: 'No general egress until you allow it.',
    how: 'By default the sandbox reaches only the agent’s own model endpoint and Agent Harbor’s authenticated session service; nothing else on the host’s loopback is opened. Allowed egress goes through a user-mode uplink; an allowlist is enforced by a filtering DNS resolver and firewall rules inside the sandbox, and the egress broker opens approved hosts one at a time.',
  },
];

interface Platform {
  id: string;
  name: string;
  how: string;
}

/** How the same boundary is drawn on each operating system. */
export const platforms: Platform[] = [
  {
    id: 'linux',
    name: 'Linux',
    how: 'The native engine above: namespaces, mount sealing and cgroups v2, with a seccomp filter on delegated sessions, and no external sandbox binary.',
  },
  {
    id: 'macos',
    name: 'macOS',
    how: 'Generated Seatbelt profiles with credential paths denied, a private temporary directory per launch and AgentHarborFS branches through FSKit.',
  },
  {
    id: 'windows',
    name: 'Windows',
    how: 'Detours hooks that confine the session’s file access by default, AppContainer isolation as an opt-in hardened mode, Job Objects for process, memory and CPU limits, and AgentHarborFS branches through WinFsp.',
  },
];

/** The security architecture overview of the solution brief. */
export default function ArchitectureLayers() {
  return (
    <div data-architecture-layers className="space-y-10">
      <ol className="border border-outline-variant/40">
        {linuxLayers.map((layer, index) => (
          <li
            key={layer.id}
            data-layer={layer.id}
            className="grid gap-2 border-t border-outline-variant/30 p-5 first:border-t-0 md:grid-cols-[3rem_14rem_1fr] md:gap-6"
          >
            <span aria-hidden="true" className="font-mono text-sm text-primary">
              {String(index + 1).padStart(2, '0')}
            </span>
            <div>
              <h3 className="font-headline text-lg font-bold text-on-surface">{layer.name}</h3>
              <p className="text-sm text-primary-fixed">{layer.what}</p>
            </div>
            <p className="text-on-surface-variant leading-relaxed">{layer.how}</p>
          </li>
        ))}
      </ol>

      <div className="grid gap-6 md:grid-cols-3">
        {platforms.map(platform => (
          <div
            key={platform.id}
            data-platform={platform.id}
            className="border border-outline-variant/40 bg-surface-container/60 p-5"
          >
            <h3 className="font-headline text-lg font-bold text-on-surface">{platform.name}</h3>
            <p className="mt-2 text-sm text-on-surface-variant leading-relaxed">{platform.how}</p>
          </div>
        ))}
      </div>
    </div>
  );
}
