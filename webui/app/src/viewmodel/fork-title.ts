/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A fork's name is part of its title (operator, 2026-11-21: "Fork name is part
 * of the title. No separate slot."). A forked session's record carries the
 * prompt it continues (its parent's, or the message injected at the fork), so
 * its title alone reads as its parent's; the name given at the fork lives on
 * the AgentHarborFS branch backing it. The displayed title of a fork is
 * `<title> · <fork name>`; the original session's title is never changed.
 */

import type { AgentHarborFsBranchInfo, Session } from '@agent-harbor/rest-client';

/** The separator between a fork's title and its name. */
export const FORK_NAME_SEPARATOR = ' · ';

/**
 * The name of the fork `session` is, from the branches listed for it: the
 * name of the branch backing it (`agentharborfsBranchId`, else the fork
 * point's `branchId`). `undefined` for a session that is not a fork, or whose
 * branch is not listed or has no name.
 */
export function forkName(
  session: Pick<Session, 'forkedFrom' | 'agentharborfsBranchId'> | null | undefined,
  branches: readonly Pick<AgentHarborFsBranchInfo, 'id' | 'name'>[],
): string | undefined {
  if (!session?.forkedFrom) return undefined;
  const branchId = session.agentharborfsBranchId ?? session.forkedFrom.branchId;
  if (!branchId) return undefined;
  const name = branches.find(branch => branch.id === branchId)?.name?.trim();
  return name || undefined;
}

/**
 * The title a fork is displayed with: `title · name`, unless the title already
 * carries the name. Without a name (not a fork) the title is returned as is.
 */
export function forkDisplayTitle(title: string, name: string | undefined): string {
  if (!name || title.includes(name)) return title;
  return `${title}${FORK_NAME_SEPARATOR}${name}`;
}
