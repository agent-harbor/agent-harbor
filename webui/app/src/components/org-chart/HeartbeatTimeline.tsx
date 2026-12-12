/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Recurring Heartbeats Timeline (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Surface" item 3).
 *
 * One row per declared schedule or event trigger with a health badge, its
 * cadence, owner, last and next run, a link to the session transcript of the
 * latest tick and a "Run Now" button.
 *
 * The health badge is `Not observed` — never `Healthy` — when the scheduler
 * reported nothing for the entry. "Run Now" fires the scheduler's
 * `POST /api/v1/scheduled-tasks/{id}/trigger` for the scheduled task of the
 * same name; it is disabled, with the reason as its description, where there is
 * no such task or the entry is a trigger (no manual-run API exists for event
 * triggers). The "Blocked on Approval" badge of the spec needs the held
 * proposals of a run, which the projection does not carry, so it is not drawn.
 */

import { For, Show } from 'solid-js';
import { A } from '@solidjs/router';
import type {
  DepartmentScheduleHeartbeat,
  HeartbeatRunStatus,
  OrgChartLiveSources,
} from '@agent-harbor/rest-client';
import { format, type Msg, t } from '@agent-harbor/webui-shared/l10n';
import type { ScheduledTaskDto } from '@agent-harbor/webui-shared/services/scheduled-tasks-client';

import {
  HEARTBEAT_HEALTH_LABEL,
  heartbeatHealth,
  relativeTime,
  runNowBlockedReason,
  type HeartbeatHealth,
  type RunNowOutcome,
} from '~/viewmodel/org-chart-vm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

const HEALTH_CLASS: Record<HeartbeatHealth, string> = {
  healthy: 'chip-success',
  running: 'chip-active',
  misfired: 'chip-warning',
  failed: 'chip-error',
  skipped: 'chip-skipped',
  cancelled: 'chip-neutral',
  paused: 'chip-paused',
  disabled: 'chip-neutral',
  'not-observed': 'chip-neutral border border-dashed border-bdr-interactive',
};

const KIND_LABEL: Record<DepartmentScheduleHeartbeat['kind'], Msg> = {
  schedule: t({
    ctx: 'heartbeat kind',
    comment: 'A heartbeat that runs on a cron schedule.',
  })`schedule`,
  trigger: t({
    ctx: 'heartbeat kind',
    comment: 'A heartbeat that runs when an event fires.',
  })`trigger`,
};

/** The scheduler's status of the last run, as shown after its time. */
const RUN_STATUS_LABEL: Record<HeartbeatRunStatus, Msg> = {
  succeeded: t({ ctx: 'run status' })`succeeded`,
  running: t({ ctx: 'run status' })`running`,
  failed: t({ ctx: 'run status' })`failed`,
  misfired: t({ ctx: 'run status' })`misfired`,
  skipped: t({ ctx: 'run status' })`skipped`,
  cancelled: t({ ctx: 'run status' })`cancelled`,
};

/** "Last: 2h ago (succeeded) • Next: in 22h" for a heartbeat the scheduler reports on. */
function lastAndNext(
  live: { lastRunAt?: string; lastRunStatus?: HeartbeatRunStatus; nextRunAt?: string },
  now: Date,
): string {
  const last = relativeTime(live.lastRunAt, now) ?? format(t({ ctx: 'last run' })`never`);
  const next = relativeTime(live.nextRunAt, now) ?? format(t`not scheduled`);
  if (live.lastRunStatus) {
    const status = format(RUN_STATUS_LABEL[live.lastRunStatus]);
    return format(
      t({
        comment:
          'last and next are relative times such as "2h ago" and "in 22h"; status is the outcome of the last run.',
      })`Last: ${last} (${status}) • Next: ${next}`,
    );
  }
  return format(
    t({
      comment: 'last and next are relative times such as "2h ago" and "in 22h".',
    })`Last: ${last} • Next: ${next}`,
  );
}

export interface HeartbeatTimelineProps {
  heartbeats: DepartmentScheduleHeartbeat[];
  liveSources: OrgChartLiveSources;
  /** The scheduler's list could be read; "Run Now" needs it. */
  schedulerRead: boolean;
  scheduledTaskFor: (heartbeat: DepartmentScheduleHeartbeat) => ScheduledTaskDto | undefined;
  runNowPending: ReadonlySet<string>;
  runNowOutcome: RunNowOutcome | undefined;
  onRunNow: (heartbeat: DepartmentScheduleHeartbeat) => void;
  /** Reference instant for "2h ago" / "in 22h". */
  now: Date;
}

export const HeartbeatTimeline = (props: HeartbeatTimelineProps) => (
  <section aria-labelledby="heartbeats-heading" data-testid="heartbeat-timeline" class="space-y-2">
    <h2 id="heartbeats-heading" class="text-lg font-semibold text-heading">
      {format(t`Recurring heartbeats`)}
    </h2>
    <Show when={!props.liveSources.scheduledTasks}>
      <p class="text-xs text-muted" data-testid="scheduler-note">
        {format(
          t`Scheduler state was not read for this projection: cadences are shown as declared, without run status.`,
        )}
      </p>
    </Show>
    <Show when={props.runNowOutcome}>
      {outcome => (
        <p
          class="rounded border px-3 py-2 text-sm"
          classList={{
            'border-status-success/40 bg-status-success-bg text-status-success-text': outcome().ok,
            'border-status-error/40 bg-status-error-bg text-status-error-text': !outcome().ok,
          }}
          role={outcome().ok ? 'status' : 'alert'}
          data-testid="run-now-outcome"
        >
          {outcome().message}
        </p>
      )}
    </Show>
    <Show
      when={props.heartbeats.length > 0}
      fallback={
        <p class="text-sm text-secondary" data-testid="no-heartbeats">
          {format(t`This workspace declares no schedules or triggers.`)}
        </p>
      }
    >
      <ul class="space-y-2">
        <For each={props.heartbeats}>
          {heartbeat => {
            const health = () => heartbeatHealth(heartbeat);
            const blocked = () =>
              runNowBlockedReason(
                heartbeat,
                props.scheduledTaskFor(heartbeat),
                props.schedulerRead,
              );
            const pending = () => props.runNowPending.has(heartbeat.id);
            return (
              <li
                class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}
                data-testid={`heartbeat-${heartbeat.id}`}
                data-health={health()}
              >
                <div class="flex flex-wrap items-center gap-2">
                  <span
                    class={`chip ${HEALTH_CLASS[health()]}`}
                    data-testid={`heartbeat-health-${heartbeat.id}`}
                  >
                    {HEARTBEAT_HEALTH_LABEL[health()]}
                  </span>
                  <span class="font-medium text-heading" dir="auto">
                    {heartbeat.title ?? heartbeat.id}
                  </span>
                  <span class="chip chip-neutral">{format(KIND_LABEL[heartbeat.kind])}</span>
                  <Show when={heartbeat.cron}>
                    <code class="font-mono text-xs text-secondary" dir="ltr">
                      ({heartbeat.cron})
                    </code>
                  </Show>
                  <Show when={heartbeat.source}>
                    <code class="font-mono text-xs text-secondary" dir="ltr">
                      {heartbeat.source}
                      {heartbeat.mode ? ` / ${heartbeat.mode}` : ''}
                    </code>
                  </Show>
                  <Show when={heartbeat.target}>
                    <span class="text-xs text-secondary" dir="ltr">
                      → {heartbeat.target}
                    </span>
                  </Show>
                </div>
                <div class="mt-1 flex flex-wrap gap-x-4 gap-y-1 text-xs text-secondary">
                  <Show when={heartbeat.department}>
                    {(() => {
                      const department = heartbeat.department;
                      return <span>{format(t`Department: ${department}`)}</span>;
                    })()}
                  </Show>
                  <Show when={heartbeat.ownerRole}>
                    {(() => {
                      const owner = heartbeat.ownerRole;
                      return (
                        <span>
                          {format(
                            t({
                              comment: 'owner is the role that owns the heartbeat.',
                            })`Owner: ${owner}`,
                          )}
                        </span>
                      );
                    })()}
                  </Show>
                  <Show
                    when={heartbeat.live}
                    fallback={
                      <span data-testid={`heartbeat-live-${heartbeat.id}`}>
                        {heartbeat.kind === 'trigger'
                          ? format(
                              t`Trigger run state is not available (no trigger-binding store yet)`,
                            )
                          : format(t`No run state reported`)}
                      </span>
                    }
                  >
                    {live => (
                      <span data-testid={`heartbeat-live-${heartbeat.id}`}>
                        {lastAndNext(live(), props.now)}
                      </span>
                    )}
                  </Show>
                </div>
                <div class="mt-2 flex flex-wrap items-center gap-3">
                  <button
                    type="button"
                    class="btn btn-secondary btn-sm"
                    disabled={blocked() !== undefined || pending()}
                    title={blocked()}
                    aria-describedby={blocked() ? `run-now-reason-${heartbeat.id}` : undefined}
                    data-testid={`run-now-${heartbeat.id}`}
                    onClick={() => props.onRunNow(heartbeat)}
                  >
                    {pending() ? format(t`Running…`) : format(t`Run Now`)}
                  </button>
                  <Show when={blocked()}>
                    <span id={`run-now-reason-${heartbeat.id}`} class="text-xs text-muted">
                      {blocked()}
                    </span>
                  </Show>
                  <Show when={heartbeat.live?.latestSessionId}>
                    {sessionId => (
                      <A
                        href={`/tasks/${encodeURIComponent(sessionId())}`}
                        class="text-xs text-brand underline hover:text-brand-hover"
                        data-testid={`session-link-${heartbeat.id}`}
                      >
                        {format(t`Session transcript`)}
                      </A>
                    )}
                  </Show>
                  <Show when={heartbeat.live?.latestTaskId && !heartbeat.live?.latestSessionId}>
                    <span class="text-xs text-muted" data-testid={`task-note-${heartbeat.id}`}>
                      {(() => {
                        const taskId = heartbeat.live?.latestTaskId ?? '';
                        return format(t`Latest task ${taskId} has no session yet`);
                      })()}
                    </span>
                  </Show>
                </div>
              </li>
            );
          }}
        </For>
      </ul>
    </Show>
  </section>
);
