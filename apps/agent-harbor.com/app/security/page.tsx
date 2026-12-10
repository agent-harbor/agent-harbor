/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Metadata } from 'next';
import Link from 'next/link';
import Navbar from '../components/layout/Navbar';
import Footer from '../components/layout/Footer';
import ComparisonMatrix from '../components/security/ComparisonMatrix';
import SecurityPillars from '../components/security/SecurityPillars';
import { withCode } from '../components/security/InlineCode';
import { sandboxingDocsUrl } from '../lib/constants';

export const metadata: Metadata = {
  title: 'Sandboxing & Security — Agent Harbor',
  description:
    'Agent Harbor runs every coding agent in a sandbox, on a copy-on-write workspace, with no general network access until you allow it; on Linux, under resource limits and with your credential directories hidden.',
};

/** What a Linux sandbox does before you configure anything. Spans in backticks are set in monospace. */
const defaults: { title: string; text: string }[] = [
  {
    title: 'Network closed',
    text: 'The agent reaches its own model endpoint and nothing else. Egress, an allowlist of hosts or brokered requests are opt-ins you choose per launch or per profile. (On Windows the default is the host’s loopback, with no model endpoint.)',
  },
  {
    title: 'Credential directories hidden',
    text: '`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/gcloud`, `~/.kube` and `~/.docker` are covered before the agent starts, and so are Agent Harbor’s own keys and recordings.',
  },
  {
    title: 'Processes contained',
    text: 'The agent sees only its own processes and its own ports. Debuggers work, on the session’s processes only.',
  },
  {
    title: 'Limits applied',
    text: 'A process ceiling and a memory ceiling scaled to your machine, on every launch, whether or not you set one. Each sandbox may use 80% of memory, so set a lower ceiling when you run several.',
  },
  {
    title: 'The host’s container daemon out of reach',
    text: 'The host’s Docker socket and other root-run daemons stay out of reach. Rootless Podman runs under `ah sandbox --allow-containers`; agent launches hide `/dev/fuse`.',
  },
  {
    title: 'No external sandbox runtime',
    text: 'The Linux sandbox is Agent Harbor’s own engine on unprivileged user namespaces; it does not wrap another sandbox tool.',
  },
];

/** What the sandbox does not stop, stated as plainly as what it does. */
const boundary: string[] = [
  // A span in backticks is a flag, set in monospace.
  'Paths you mount writable, and the hosts you allow, are reachable: the sandbox enforces the access you grant, not the judgement behind it.',
  'The agent’s model provider receives whatever the agent sends it.',
  'Only the six credential directories are hidden. Other tokens in your home directory, such as `~/.netrc` or the GitHub CLI’s, and the agent’s environment variables stay readable.',
  'A session you start with `--no-sandbox` runs directly on your machine.',
  'In the default dynamic mode the host’s files stay writable outside the hidden paths; on Linux, choose `--mode static` for a read-only host.',
  'On Windows the hooks run inside the sandboxed processes, and code that makes system calls directly can bypass them: treat the Windows sandbox as a guard against mistakes, not a boundary against hostile code.',
  'A flaw in the kernel itself is outside what any namespace sandbox can contain. Run a supported kernel with current security fixes.',
];

export default function SecurityPage() {
  return (
    <>
      <div className="fixed inset-0 bg-grid-pattern pointer-events-none z-0"></div>
      <Navbar current="security" />

      <main className="relative z-10 pt-32 pb-24">
        <section className="max-w-5xl mx-auto px-6 sm:px-8 text-center">
          <p className="font-label text-xs font-bold uppercase tracking-widest text-primary">
            Sandboxing &amp; Security
          </p>
          <h1 className="mt-4 font-headline text-4xl sm:text-5xl font-bold tracking-tight text-on-surface text-balance">
            Let agents run without handing them your machine
          </h1>
          <p className="mt-6 text-lg sm:text-xl text-on-surface-variant leading-relaxed text-balance">
            Agent Harbor runs every coding agent in a sandbox, on a workspace it can throw away,
            with the network closed until you allow it. On Linux, limits keep a runaway build to
            itself and your credential directories stay hidden.
          </p>
          <div className="mt-10 flex flex-col sm:flex-row items-center justify-center gap-4">
            <Link
              href="/security/secure-autonomy"
              className="bg-primary text-on-primary px-6 py-3 font-bold font-label text-sm transition-transform active:scale-95"
            >
              Read the solution brief
            </Link>
            <a
              href={sandboxingDocsUrl}
              className="border border-primary/60 text-primary px-6 py-3 font-bold font-label text-sm hover:bg-primary hover:text-on-primary transition-colors duration-300"
            >
              Sandboxing docs
            </a>
          </div>
        </section>

        <section id="pillars" className="max-w-7xl mx-auto px-6 sm:px-8 pt-24">
          <SecurityPillars />
        </section>

        <section id="comparison" className="max-w-7xl mx-auto px-6 sm:px-8 pt-24">
          <h2 className="font-headline text-3xl font-bold text-on-surface">How it compares</h2>
          <p className="mt-3 max-w-3xl text-on-surface-variant leading-relaxed">
            Four ways to run a coding agent on a developer machine, compared on what each does by
            default. Cells marked Planned describe work in progress, not a release.
          </p>
          <div className="mt-8">
            <ComparisonMatrix />
          </div>
        </section>

        <section id="defaults" className="max-w-7xl mx-auto px-6 sm:px-8 pt-24">
          <h2 className="font-headline text-3xl font-bold text-on-surface">
            Safe before you configure anything
          </h2>
          <p className="mt-3 max-w-3xl text-on-surface-variant leading-relaxed">
            What a Linux sandbox does with no options set. macOS sandboxes use Seatbelt and Windows
            sandboxes use Detours hooks; neither sets resource limits, and network allowlists and
            containers inside the sandbox are Linux only. On macOS, agent launches hide only the
            Keychains and Agent Harbor’s own state. On Windows, agent launches leave file access
            open and the host’s loopback reachable; treat that sandbox as a guard against mistakes,
            not a boundary against hostile code.
          </p>
          <div className="mt-8 grid gap-6 sm:grid-cols-2 lg:grid-cols-3">
            {defaults.map(item => (
              <div key={item.title} className="border-l-2 border-primary/60 pl-4">
                <h3 className="font-headline text-lg font-bold text-on-surface">{item.title}</h3>
                <p className="mt-2 text-on-surface-variant leading-relaxed">
                  {withCode(item.text)}
                </p>
              </div>
            ))}
          </div>
        </section>

        <section id="boundary" className="max-w-5xl mx-auto px-6 sm:px-8 pt-24">
          <h2 className="font-headline text-3xl font-bold text-on-surface">
            What the sandbox does not stop
          </h2>
          <ul className="mt-6 space-y-3 list-disc pl-6 text-on-surface-variant leading-relaxed">
            {boundary.map(line => (
              <li key={line}>{withCode(line)}</li>
            ))}
          </ul>
        </section>

        <section className="max-w-5xl mx-auto px-6 sm:px-8 pt-24 text-center">
          <h2 className="font-headline text-3xl font-bold text-on-surface">
            Secure Autonomy for AI Agents
          </h2>
          <p className="mt-4 text-on-surface-variant leading-relaxed text-balance">
            The solution brief walks through the threat model, the layers of the sandbox and what it
            takes to let agents work unattended.
          </p>
          <Link
            href="/security/secure-autonomy"
            className="mt-8 inline-block bg-primary text-on-primary px-6 py-3 font-bold font-label text-sm transition-transform active:scale-95"
          >
            Read the solution brief
          </Link>
        </section>
      </main>

      <Footer />
    </>
  );
}
