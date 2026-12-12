/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the session list and the session page show about a running session's
 * upgrade: the same state `ah session list` prints in its `UPGRADE` column,
 * and `reconnecting` while the daemon waits for the session's recorder after
 * a restart.
 */

// specs/Live-Upgrades.md § Display; the reconnecting state is OD-5.

import { format, t } from '../l10n';

/** The session fields the state is read from (a `Session` has them all). */
export interface SessionUpgradeInput {
  status: string;
  agent?: { version?: string | undefined } | undefined;
  /** The daemon restarted and the session's recorder has not reconnected. */
  reconnecting?: boolean | undefined;
  /** The session's runner is on an older Agent Harbor build than the installed one. */
  runner_behind?: boolean | undefined;
  /** A new launch of the session's agent would run another executable. */
  agent_upgrade_pending?: boolean | undefined;
}

export interface SessionUpgradeState {
  reconnecting: boolean;
  /**
   * The upgrade state, when there is one. An agent upgrade pending wins over
   * `runner behind`, which is information only: the runner moves to the
   * installed build the next time its agent restarts anyway.
   */
  upgrade?: { kind: 'agent-pending' | 'runner-behind'; label: string };
}

/**
 * Versions an agent reports when it has none to report. They read as `?`,
 * as `ah session list` prints them.
 */
// Mirrors AGENT_DETAIL_PLACEHOLDERS in crates/ah-rest-api-contract/src/direct_sessions.rs.
const VERSION_PLACEHOLDERS = ['latest', 'default', 'unknown'];

function reportedVersion(version: string | undefined): string {
  const trimmed = version?.trim() ?? '';
  if (!trimmed || VERSION_PLACEHOLDERS.includes(trimmed.toLowerCase())) return '?';
  return trimmed;
}

/**
 * The upgrade state of `session`, or `null` when there is nothing to show.
 * Only a `running` session has one: the server marks no other, and a session
 * is never shown as upgrading once it has ended.
 *
 * The daemon judges a pending agent upgrade without running the new
 * executable, so the new version is not known: it reads `pending agent
 * <reported>→?`, and `ah upgrade status` probes the new version on request.
 */
export function sessionUpgradeState(session: SessionUpgradeInput): SessionUpgradeState | null {
  if (session.status !== 'running') return null;

  const reconnecting = session.reconnecting === true;
  let upgrade: SessionUpgradeState['upgrade'];
  if (session.agent_upgrade_pending) {
    const version = reportedVersion(session.agent?.version);
    upgrade = {
      kind: 'agent-pending',
      label: format(
        t({
          comment:
            'Upgrade badge. version: the running agent version (or ?); the new version is unknown, shown as →?',
        })`pending agent ${version}→?`,
      ),
    };
  } else if (session.runner_behind) {
    upgrade = {
      kind: 'runner-behind',
      label: format(
        t({ comment: 'Upgrade badge: the session runner is on an older build' })`runner behind`,
      ),
    };
  }

  if (!reconnecting && !upgrade) return null;
  return upgrade ? { reconnecting, upgrade } : { reconnecting };
}
