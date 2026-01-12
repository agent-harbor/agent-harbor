/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { ReactElement, ReactNode } from 'react';
import SandboxDemo from '../demos/SandboxDemo';
import TaskManager from '../demos/TaskManager';
import MultiOSValidation from '../demos/MultiOSValidation';
import { IconSandbox, IconFilter, IconAntiHalting } from '../icons/Icon';

export interface Feature {
  icon: ReactElement;
  title: string;
  features: ReactNode[];
  demo: ReactElement;
  reverse?: boolean;
}

export const features: Feature[] = [
  {
    icon: <IconSandbox />,
    title: 'A sandbox made for YOLO mode',
    features: [
      <>
        <strong>10x faster</strong> than git worktrees. Run many concurrent local agents without
        eating up disk space.
      </>,
      <>
        Roll back to any local snapshot and <strong>fork agents</strong> to explore different paths
      </>,
    ],
    demo: <SandboxDemo />,
  },
  {
    icon: <IconAntiHalting />,
    title: 'Anti-halting keeps agents running for hours',
    features: [
      <>
        Agents detect failures and rollback themselves. <strong>Self-healing</strong>. No human
        needed.
      </>,
      <>
        Advanced supervisor agent with <strong>targeted web research</strong> abilities to overcome
        challenges.
      </>,
    ],
    demo: <TaskManager />,
    reverse: true,
  },
  {
    icon: <IconFilter />,
    title: 'Built for professional development',
    features: [
      <>
        Run test suites and validate patches on <strong>every operating system</strong> with
        advanced leader-follower orchestration
      </>,
      <>
        <strong>Every task, command, and transcript</strong> recorded for later review, debugging,
        and compliance
      </>,
    ],
    demo: <MultiOSValidation />,
  },
];
