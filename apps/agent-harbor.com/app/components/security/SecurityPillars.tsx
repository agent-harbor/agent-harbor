/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { ReactNode } from 'react';
import AvailabilityBadge from './AvailabilityBadge';
import { Code } from './InlineCode';
import type { Availability, Highlight } from './comparison-data';

interface Point {
  text: ReactNode;
  availability: Availability;
}

interface Pillar {
  id: Exclude<Highlight, 'isolation'>;
  eyebrow: string;
  title: string;
  summary: string;
  points: Point[];
}

const code = (text: string) => <Code>{text}</Code>;

/**
 * The three capabilities the Sandboxing & Security page leads with. Each point
 * says whether it ships today; the planned one says so in words.
 */
export const pillars: Pillar[] = [
  {
    id: 'snapshots',
    eyebrow: 'Copy-on-write snapshots',
    title: 'A workspace the agent can wreck',
    summary:
      'A session can work on a copy-on-write branch of your repository instead of your checkout. Throw the branch away and your files are as you left them.',
    points: [
      {
        availability: 'shipped',
        text: (
          <>
            Branches come from AgentHarborFS on Linux, macOS and Windows, or from ZFS and Btrfs
            snapshots on Linux.
          </>
        ),
      },
      {
        availability: 'shipped',
        text: 'A branch shares every unchanged file with its source, so creating one copies nothing and warm build caches come along.',
      },
      {
        availability: 'shipped',
        text: 'The branch appears at the repository’s own path, so absolute paths and incremental builds keep working.',
      },
      {
        availability: 'shipped',
        text: 'Where no copy-on-write provider is available, a Git worktree gives the session a checkout of its own instead.',
      },
      {
        availability: 'shipped',
        text: (
          <>
            Snapshot a workspace and start new work from any snapshot with {code('ah snapshot')} and{' '}
            {code('ah branch')}.
          </>
        ),
      },
    ],
  },
  {
    id: 'gating',
    eyebrow: 'Permission gating',
    title: 'Access you grant, not access it assumes',
    summary:
      'An agent starts with your tools and its workspace, not the open network, and on Linux not your keys. What it needs beyond that, you decide.',
    points: [
      {
        availability: 'shipped',
        text: (
          <>
            On Linux, {code('~/.ssh')}, {code('~/.gnupg')}, {code('~/.aws')},{' '}
            {code('~/.config/gcloud')}, {code('~/.kube')} and {code('~/.docker')} are hidden, and so
            are browser profiles and Agent Harbor’s own credential stores. Other tokens in your home
            directory stay readable. On macOS, {code('ah sandbox')} hides credential directories as
            well, while agent launches hide only the Keychains and Agent Harbor’s own state.
          </>
        ),
      },
      {
        availability: 'shipped',
        text: (
          <>
            On Linux, with {code('--allow-dynamic-domains')}, an agent asks for a network domain
            when it needs one; the request waits for your approval, and only that host opens.
          </>
        ),
      },
      {
        availability: 'shipped',
        text: (
          <>
            On Linux, with {code('--mode static')}, the host is read-only: writes outside the
            workspace and the directories you name are refused.
          </>
        ),
      },
      {
        availability: 'planned',
        text: 'When an agent opens a file outside the paths it was given, the sandbox will pause that one call and ask you. Approve it, and the call completes without restarting the agent.',
      },
    ],
  },
  {
    id: 'limits',
    eyebrow: 'cgroups v2 limits',
    title: 'A runaway build hits its own ceiling',
    summary:
      'On Linux every sandbox runs in its own cgroup v2 subtree, so a fork bomb or a memory leak stops at the sandbox’s limits, not at your desktop.',
    points: [
      {
        availability: 'shipped',
        text: (
          <>
            {code('pids.max')}, {code('memory.max')} with swap turned off, and, when you set them,{' '}
            {code('memory.high')} and {code('cpu.max')}.
          </>
        ),
      },
      {
        availability: 'shipped',
        text: 'Defaults scale with the machine: 80% of its memory and 256 processes per CPU (at least 1024), for each sandbox. Several sessions together can still use more memory than the machine has, so set a lower ceiling when you run many.',
      },
      {
        availability: 'shipped',
        text: 'If the limits cannot be applied, the sandbox refuses to start rather than run without them.',
      },
      {
        availability: 'shipped',
        text: (
          <>
            Override any of them per launch: {code('--pids-max')}, {code('--memory-max')},{' '}
            {code('--memory-high')}, {code('--cpu-max')}. macOS and Windows sandboxes run without
            resource limits.
          </>
        ),
      },
    ],
  },
];

export default function SecurityPillars() {
  return (
    <div className="grid gap-6 lg:grid-cols-3">
      {pillars.map(pillar => (
        <article
          key={pillar.id}
          data-pillar={pillar.id}
          className="flex flex-col border border-outline-variant/40 bg-surface-container/60 p-6"
        >
          <span className="font-label text-xs font-bold uppercase tracking-widest text-primary">
            {pillar.eyebrow}
          </span>
          <h3 className="mt-3 font-headline text-2xl font-bold text-on-surface">{pillar.title}</h3>
          <p className="mt-3 text-on-surface-variant leading-relaxed">{pillar.summary}</p>
          <ul className="mt-6 space-y-4">
            {pillar.points.map((point, index) => (
              <li key={index} className="flex flex-col items-start gap-1.5 text-sm leading-relaxed">
                <AvailabilityBadge availability={point.availability} />
                <span className="text-on-surface">{point.text}</span>
              </li>
            ))}
          </ul>
        </article>
      ))}
    </div>
  );
}
