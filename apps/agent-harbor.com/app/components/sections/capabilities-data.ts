/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export interface Capability {
  label: string;
  title: string;
  description: string;
  checks: string[];
  image: string;
  imageAlt: string;
  badge: string;
}

export const capabilities: Capability[] = [
  {
    label: 'The most advanced agent sandbox',
    title: 'Isolated Execution',
    description:
      'Spawn agents in copy-on-write sandboxes that mirror your production environment without risking data integrity. Spawn new worktrees with 10x faster boot-up time and >100x less disk usage compared to git.',
    checks: [
      'Ephemeral Containerization',
      'State Persistence Layers',
      'Resource Quota Policing',
      'Filesystem- and network-level control',
    ],
    image: '/showcase/webui-branch-here.png',
    imageAlt: 'Copy-on-write filesystem branching and in-timeline fork point in Agent Harbor WebUI',
    badge: '<10ms CoW Fork · Kernel Sandboxed',
  },
  {
    label: 'Anti-halting harness',
    title: 'Self-Healing Agents',
    description:
      'Agents that run for hours without stalling. The anti-halting harness detects stuck states, recovers context, and keeps your long-horizon tasks moving forward automatically.',
    checks: [
      'Automatic Stall Detection',
      'Context Recovery',
      'Deep research enabled',
      'Graceful Degradation',
    ],
    image: '/showcase/webui-orchestration.png',
    imageAlt:
      'Multi-agent orchestration timeline with automatic stall recovery and sub-agent verification',
    badge: 'Zero Silent Stalls · Auto-Recovery',
  },
  {
    label: 'Enterprise-Grade Workflows',
    title: 'Built for professional development',
    description:
      'Advanced leader-follower orchestration for multi-OS testing. Team and agent level monitoring. Ship confidently knowing every agent action is tracked, reproducible, and verifiable across platforms.',
    checks: ['Multi-OS Validation', 'Full Session Recording', 'Audit Trail', 'Reproducible Builds'],
    image: '/showcase/webui-manager.png',
    imageAlt: 'Multi-vendor Reviewer and Manager agents inspecting live diffs and build outputs',
    badge: '18 Review Lenses · Multi-Vendor QA',
  },
  {
    label: 'Control plane orchestration',
    title: 'Fleet Management',
    description:
      'A unified dashboard to orchestrate, monitor, and debug your entire fleet of coding agents. Route tasks, inspect outputs, and manage resources from a single pane of glass.',
    checks: ['Real-Time Monitoring', 'Task Routing', 'Resource Management', 'Agent Telemetry'],
    image: '/showcase/webui-fleet.png',
    imageAlt:
      'Cross-OS Leader and Follower fleet health across Linux, macOS, and Windows executors',
    badge: 'Linux · macOS · Windows Fleet',
  },
];
