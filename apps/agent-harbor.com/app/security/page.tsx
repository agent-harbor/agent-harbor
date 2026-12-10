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
    'Agent Harbor runs every coding agent in a sandbox, on a copy-on-write workspace, under resource limits, with your credentials hidden and no network access beyond its model endpoint until you allow it.',
};

/** What a sandbox does before you configure anything. */
const defaults: { title: string; text: string }[] = [
  {
    title: 'Network closed',
    text: 'The agent reaches its own model endpoint and nothing else. Egress, an allowlist of hosts or brokered requests are opt-ins you choose per launch or per profile.',
  },
  {
    title: 'Credentials hidden',
    text: 'SSH, GPG, cloud and Kubernetes credentials are covered before the agent starts, and so are Agent Harbor’s own keys and recordings.',
  },
  {
    title: 'Processes contained',
    text: 'The agent sees only its own processes and its own ports. Debuggers work, on the session’s processes only.',
  },
  {
    title: 'Limits applied',
    text: 'A process ceiling and a memory ceiling scaled to your machine, on every launch, whether or not you set one.',
  },
  {
    title: 'Containers without the host’s daemon',
    text: 'Rootless Podman works inside the sandbox. The host’s Docker socket and other root-run daemons stay out of reach.',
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
  'A session you start with `--no-sandbox` runs directly on your machine.',
  'In the default dynamic mode the host’s files stay writable outside the hidden paths; choose `--mode static` for a read-only host.',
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
            under limits that keep a runaway build to itself. Your keys stay hidden, and the network
            stays closed, beyond the agent’s model endpoint, until you allow it.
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
            What a Linux sandbox does with no options set. On macOS and Windows the filesystem and
            credential boundaries are drawn with each system’s own mechanisms, and Windows applies
            limits through Job Objects; network allowlists and containers inside the sandbox are
            Linux only.
          </p>
          <div className="mt-8 grid gap-6 sm:grid-cols-2 lg:grid-cols-3">
            {defaults.map(item => (
              <div key={item.title} className="border-l-2 border-primary/60 pl-4">
                <h3 className="font-headline text-lg font-bold text-on-surface">{item.title}</h3>
                <p className="mt-2 text-on-surface-variant leading-relaxed">{item.text}</p>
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
