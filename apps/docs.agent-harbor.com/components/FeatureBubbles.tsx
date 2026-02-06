/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { ReactNode } from 'react';

import { featureBubblesIcons } from './Icons';

export interface FeatureBubbleItem {
  title: string;
  description: ReactNode;
  href?: string;
}

const features: FeatureBubbleItem[] = [
  {
    title: 'Parallel orchestration without infrastructure drag',
    description: (
      <>
        Coordinate many local agents at once with <strong>10x faster</strong> setup than git
        worktrees. Keep disk usage low while you <strong>fork agents</strong>, compare outcomes side
        by side, and converge on the best path.
      </>
    ),
    href: '/features/sandboxing',
  },
  {
    title: 'Anti-halting keeps parallel runs moving',
    description: (
      <>
        When one branch fails, supervisors detect it, rollback automatically, and keep the broader
        workflow progressing. <strong>Self-healing</strong> agents with{' '}
        <strong>targeted web research</strong> recover without manual babysitting.
      </>
    ),
  },
  {
    title: 'Built for production-grade orchestration',
    description: (
      <>
        Run leader-follower pipelines where agents execute test suites and validate patches on{' '}
        <strong>every operating system</strong> in parallel.{' '}
        <strong>Every task, command, and transcript</strong> is recorded for later review,
        debugging, and compliance.
      </>
    ),
    href: '/guides/workflows/multi-os-testing',
  },
  {
    title: 'Time travel & forking',
    description: (
      <>
        Rewind to any point in an agent&apos;s session and branch off. Filesystem snapshots at
        logical boundaries, visual replay of terminal output, and compare different execution paths.
        Works with ZFS, Btrfs, or cross-platform AgentFS.
      </>
    ),
    href: '/features/time-travel',
  },
  {
    title: 'Recording & replay',
    description: (
      <>
        Every session is captured for later analysis: full PTY stream with exact timing, snapshot
        markers for navigation, Brotli compression for efficient storage. Extract branch points for
        intervention.
      </>
    ),
    href: '/features/session-recording',
  },
];

const rowGapClass = 'h-20 sm:h-28';

export function FeatureBubbles() {
  return (
    <ul className="my-12 flex list-none flex-col gap-0 p-0">
      {features.map((item, index) => {
        const isRight = index % 2 === 1;
        const icon = featureBubblesIcons[index % featureBubblesIcons.length];
        return (
          <li
            key={index}
            className="flex w-full min-w-0 flex-col"
            style={{
              animation: 'feature-card-in 0.5s ease-out both',
              animationDelay: `${index * 75}ms`,
            }}
          >
            <div
              className={`min-w-0 shrink-0 w-full max-w-full pb-5 transition-[max-width] duration-300 ease-out lg:max-w-2xl ${isRight ? 'lg:self-end' : 'lg:self-start'}`}
            >
              <div
                className={`h-0.5 w-full transition-[border-radius] duration-300 ease-out ${isRight ? 'rounded-l-full' : 'rounded-r-full'}`}
                style={{
                  background:
                    'linear-gradient(to right, #0891b2 0%, #06b6d4 40%, #22d3ee 70%, #00fff7 100%)',
                }}
                aria-hidden
              />
            </div>
            <div className="flex w-full min-w-0 flex-col lg:flex-row lg:items-center">
              <div
                className={`order-1 mb-3 flex w-full shrink-0 lg:mb-0 lg:flex-1 lg:justify-center ${isRight ? 'justify-end lg:order-1' : 'justify-start lg:order-2'}`}
                aria-hidden
              >
                {icon}
              </div>
              <div
                className={`order-2 min-w-0 w-full shrink-0 lg:max-w-2xl ${isRight ? 'lg:order-2' : 'lg:order-1'}`}
              >
                <FeatureBubble item={item} textRight={isRight} />
              </div>
            </div>
            <div className={rowGapClass} aria-hidden />
          </li>
        );
      })}
    </ul>
  );
}

function FeatureBubble({
  item,
  textRight = false,
}: {
  item: FeatureBubbleItem;
  textRight?: boolean;
}) {
  const alignClass = textRight ? 'items-end text-right' : 'items-start text-left';
  const card = (
    <div className={`relative flex flex-1 flex-col py-1 ${alignClass}`}>
      <h3 className="mb-2 text-[1.0625rem] font-semibold leading-snug tracking-tight text-neutral-900 dark:text-white">
        {item.title}
      </h3>
      <p className="text-[0.9375rem] leading-relaxed text-neutral-600 dark:text-neutral-400">
        {item.description}
      </p>
    </div>
  );

  if (item.href) {
    return (
      <a href={item.href} className="block no-underline">
        {card}
      </a>
    );
  }

  return card;
}
