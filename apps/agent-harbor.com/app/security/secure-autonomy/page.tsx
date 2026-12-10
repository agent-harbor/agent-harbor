/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Metadata } from 'next';
import Link from 'next/link';
import type { ReactNode } from 'react';
import Navbar from '../../components/layout/Navbar';
import Footer from '../../components/layout/Footer';
import ArchitectureLayers from '../../components/security/ArchitectureLayers';
import AvailabilityBadge from '../../components/security/AvailabilityBadge';
import { Code, withCode } from '../../components/security/InlineCode';
import type { Availability } from '../../components/security/comparison-data';
import { installDocsUrl, sandboxingDocsUrl } from '../../lib/constants';

export const metadata: Metadata = {
  title: 'Secure Autonomy for AI Agents — Agent Harbor',
  description:
    'A solution brief: how Agent Harbor lets coding agents work unattended inside a sandbox, with copy-on-write workspaces and network access you approve, and on Linux resource limits and hidden credential directories.',
};

function Section({ id, title, children }: { id: string; title: string; children: ReactNode }) {
  return (
    <section id={id} className="pt-16">
      <h2 className="font-headline text-3xl font-bold text-on-surface">{title}</h2>
      <div className="mt-5 space-y-4 text-on-surface-variant leading-relaxed">{children}</div>
    </section>
  );
}

const code = (text: string) => <Code>{text}</Code>;

/** The threats the sandbox is built against, and what answers each. Spans in backticks are set in monospace. */
const threats: { threat: string; answer: string }[] = [
  {
    threat: 'A prompt injection or a malicious dependency reads your keys',
    answer:
      'On Linux, `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/gcloud`, `~/.kube` and `~/.docker` are covered inside the sandbox. Other tokens in your home directory, and environment variables, stay readable.',
  },
  {
    threat: 'It sends your code or secrets somewhere',
    answer:
      'No general egress by default: on Linux and macOS only the model endpoint, on Windows, only the host’s loopback. On Linux, an allowlist lets only the hosts you named resolve and route.',
  },
  {
    threat: 'A hallucinated command deletes or rewrites files',
    answer:
      'Work on a copy-on-write branch, and on Linux, in static mode, the rest of the host is read-only.',
  },
  {
    threat: 'A fork bomb or a leaking build takes the machine down',
    answer: 'On Linux, process and memory ceilings on the sandbox’s own cgroup, on every launch.',
  },
  {
    threat: 'One agent kills another’s processes or steals its port',
    answer: 'Each Linux sandbox has its own PID and network namespaces.',
  },
  {
    threat: 'A container inside reaches the host’s Docker daemon',
    answer:
      'On Linux, root-run daemon sockets are never carried into the sandbox; rootless Podman runs under `ah sandbox --allow-containers`.',
  },
];

/** What ships today and what is in development, side by side. */
const availability: { item: string; availability: Availability }[] = [
  { item: 'Native sandbox on Linux, macOS and Windows', availability: 'shipped' },
  {
    item: 'Copy-on-write workspaces: AgentHarborFS, ZFS, Btrfs',
    availability: 'shipped',
  },
  {
    item: 'cgroups v2 process, memory and CPU limits with machine-scaled defaults, on Linux',
    availability: 'shipped',
  },
  { item: 'Hidden credential directories, on Linux', availability: 'shipped' },
  { item: 'No general egress by default; host-name allowlist, on Linux', availability: 'shipped' },
  {
    item: 'Runtime approval of network domains (egress broker), on Linux',
    availability: 'shipped',
  },
  { item: 'Rootless containers under ah sandbox, on Linux', availability: 'shipped' },
  { item: 'Approval of individual file accesses while the agent waits', availability: 'planned' },
];

export default function SecureAutonomyPage() {
  return (
    <>
      <div className="fixed inset-0 bg-grid-pattern pointer-events-none z-0"></div>
      <Navbar current="security" />

      <main className="relative z-10 pt-32 pb-24">
        <article className="max-w-4xl mx-auto px-6 sm:px-8">
          <p className="font-label text-xs font-bold uppercase tracking-widest text-primary">
            Solution brief
          </p>
          <h1 className="mt-4 font-headline text-4xl sm:text-5xl font-bold tracking-tight text-on-surface">
            Secure Autonomy for AI Agents
          </h1>
          <p className="mt-6 text-xl text-on-surface-variant leading-relaxed">
            Coding agents now write code, run shell commands, install packages and start services on
            their own. Agent Harbor lets them do that unattended, inside a boundary drawn around the
            agent instead of by its good behaviour.
          </p>

          <Section id="problem" title="The dilemma">
            <p>
              Teams that run coding agents today choose between two bad options. Run the agent on
              the workstation and it holds everything the developer holds: SSH keys, cloud
              credentials, the company network. Approving each command by hand keeps that safe and
              throws away the reason to delegate.
            </p>
            <p>
              Wrap the agent in a general-purpose sandbox instead, and development breaks in other
              ways. A namespace wrapper has no resource limits and no snapshots; a container needs
              its own toolchain image and snapshots whole containers, not workspaces. Neither
              approves network access host by host, so it usually ends up wide open.
            </p>
          </Section>

          <Section id="approach" title="The approach">
            <p>
              Agents you launch on your machine with ah ({code('ah claude')}, {code('ah codex')},{' '}
              {code('ah agent start')}) run sandboxed unless you say otherwise. The sandbox keeps
              the developer’s tools at their usual paths, so builds and caches work as they do on
              the host, and takes away what an agent has no business touching.
            </p>
            <ul className="list-disc pl-6 space-y-2">
              <li>
                <strong className="text-on-surface">A workspace it can throw away.</strong> A
                session can work on a copy-on-write branch of the repository, shown at the
                repository’s own path. Discard the branch and nothing on the host changed.
              </li>
              <li>
                <strong className="text-on-surface">Limits on every launch, on Linux.</strong> Each
                Linux sandbox gets a cgroup v2 subtree with a process ceiling and a memory ceiling
                sized to the machine, and a CPU quota when you set one. If they cannot be applied,
                the sandbox does not start. macOS and Windows sandboxes have no resource limits.
              </li>
              <li>
                <strong className="text-on-surface">Access you grant.</strong> On Linux, credential
                directories are hidden. On Linux and macOS the agent reaches its own model endpoint
                and nothing else; on Windows, only the host’s loopback. Allow egress, or, on Linux,
                list the hosts an agent may reach or let it request a domain with{' '}
                {code('--allow-dynamic-domains')} and approve each request as it comes.
              </li>
            </ul>
            <p>
              Approval of individual file accesses is in development: the sandbox will pause the one
              system call that reaches outside the agent’s paths, ask, and complete it when you
              approve, without restarting the agent. <AvailabilityBadge availability="planned" />
            </p>
          </Section>

          <Section id="architecture" title="Security architecture">
            <p>
              On Linux the sandbox is Agent Harbor’s own engine, built directly on kernel
              interfaces. Each layer below does one job, and a launch that cannot set up its limits
              or its network rules fails instead of running without them.
            </p>
            <div className="pt-4">
              <ArchitectureLayers />
            </div>
          </Section>

          <Section id="threat-model" title="Threat model">
            <p>
              The sandbox assumes the code it runs may be hostile: written by an agent that read a
              poisoned web page, or pulled in by a compromised dependency. It protects the host, the
              developer’s secrets and the other sessions on the machine.
            </p>
            <div className="overflow-x-auto border border-outline-variant/40">
              <table className="w-full border-collapse text-left text-sm">
                <thead className="bg-surface-container-high">
                  <tr>
                    <th
                      scope="col"
                      className="px-4 py-3 font-label text-xs uppercase tracking-widest"
                    >
                      Threat
                    </th>
                    <th
                      scope="col"
                      className="px-4 py-3 font-label text-xs uppercase tracking-widest"
                    >
                      What stops it
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {threats.map(row => (
                    <tr key={row.threat} className="border-t border-outline-variant/30">
                      <th scope="row" className="px-4 py-3 align-top font-bold text-on-surface">
                        {row.threat}
                      </th>
                      <td className="px-4 py-3 align-top">{withCode(row.answer)}</td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <p>
              Out of scope: paths you mount writable and hosts you allow are reachable by design,
              and a flaw in the kernel itself is beyond any namespace sandbox. Run a supported
              kernel with current security fixes.
            </p>
            <p>
              On Windows the hooks run inside the sandboxed processes; code that makes system calls
              directly can bypass them, so treat the Windows sandbox as a guard against mistakes,
              not a boundary against hostile code.
            </p>
          </Section>

          <Section id="availability" title="Available today, and next">
            <ul className="space-y-3">
              {availability.map(row => (
                <li key={row.item} className="flex items-start gap-3">
                  <AvailabilityBadge availability={row.availability} />
                  <span className="text-on-surface">{row.item}</span>
                </li>
              ))}
            </ul>
          </Section>

          <Section id="who" title="What it means for your team">
            <p>
              <strong className="text-on-surface">Engineering leaders</strong> get agents that can
              run unattended without a standing exception to the security policy.
            </p>
            <p>
              <strong className="text-on-surface">Platform teams</strong> get one set of sandbox
              flags and profiles across Linux, macOS and Windows, and on Linux, resource limits and
              network allowlists set once in a profile.
            </p>
            <p>
              <strong className="text-on-surface">Security teams</strong> get, on Linux and macOS, a
              boundary that does not depend on the agent’s cooperation, and on every platform a
              written statement of what it does not stop.
            </p>
          </Section>

          <section className="pt-16 flex flex-col sm:flex-row gap-4">
            <a
              href={installDocsUrl}
              className="bg-primary text-on-primary px-6 py-3 font-bold font-label text-sm text-center"
            >
              Install Agent Harbor
            </a>
            <a
              href={sandboxingDocsUrl}
              className="border border-primary/60 text-primary px-6 py-3 font-bold font-label text-sm text-center hover:bg-primary hover:text-on-primary transition-colors duration-300"
            >
              Sandboxing docs
            </a>
            <Link
              href="/security"
              className="px-6 py-3 font-bold font-label text-sm text-center text-on-surface-variant hover:text-primary"
            >
              ← Sandboxing &amp; Security
            </Link>
          </section>
        </article>
      </main>

      <Footer />
    </>
  );
}
