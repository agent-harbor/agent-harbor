/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Health page (M9, HLTH-AREQ3; `specs/Agent-Harbor-GUI.md` § "Health Page"). It
 * keeps the page state in signals and draws `buildPageModel` (`health-view.ts`), which
 * holds every rule: the order, each row's button and its accessible name, and the live
 * message. The component adds only what needs the DOM and the bridge: the calls, focus
 * after a fix, and the re-check on window focus.
 *
 * The bridge is `window.agentHarborHealth` (`preload.ts`), which passes only issue ids.
 */

import { For, Index, Show, createMemo, createSignal, onCleanup, onMount } from 'solid-js';

import {
  type FixOutcome,
  type FixStates,
  type RendererIssue,
  type RowModel,
  applyFixResult,
  buildPageModel,
  canStartFix,
  startFix,
  FIX_LABELS,
} from './health-view';

/** What the main process returns from a snapshot. */
interface SnapshotReply {
  status: 'ok' | 'cli-unavailable';
  appVersion: string;
  issues: RendererIssue[];
}

/** What the main process returns from a Fix click: the outcome and the issues after it. */
interface FixReply extends FixOutcome {
  issueId: string;
  issues: RendererIssue[];
}

interface HealthBridge {
  snapshot(): Promise<SnapshotReply | null>;
  fix(issueId: string): Promise<FixReply | null>;
  openSettings(issueId: string): Promise<boolean>;
  /** The WebUI's `ui.motion` and `ui.motionSpeed` (main/ui-motion.ts). */
  uiMotion?(): Promise<unknown>;
}

declare global {
  interface Window {
    agentHarborHealth?: HealthBridge;
  }
}

function bridge(): HealthBridge | undefined {
  return window.agentHarborHealth;
}

export function HealthPage() {
  const [status, setStatus] = createSignal<SnapshotReply['status']>('ok');
  const [appVersion, setAppVersion] = createSignal('');
  const [issues, setIssues] = createSignal<RendererIssue[]>([]);
  const [fixStates, setFixStates] = createSignal<FixStates>({});
  const [checking, setChecking] = createSignal(false);
  const [announcement, setAnnouncement] = createSignal('');
  const [loaded, setLoaded] = createSignal(false);

  let headingRef: HTMLHeadingElement | undefined;

  const model = createMemo(() =>
    buildPageModel({
      status: status(),
      issues: issues(),
      appVersion: appVersion(),
      fixStates: fixStates(),
      checking: checking(),
      announcement: announcement(),
    }),
  );

  /** Re-run the registry checks: on open, on Re-check, and when the window regains focus. */
  async function refresh(): Promise<void> {
    if (checking()) {
      return;
    }
    const api = bridge();
    setChecking(true);
    try {
      const reply = api ? await api.snapshot() : null;
      if (reply) {
        setStatus(reply.status);
        setAppVersion(reply.appVersion);
        setIssues(reply.issues);
        // Keep only the states of issues still listed.
        const listed = new Set(reply.issues.map(issue => issue.id));
        setFixStates(current =>
          Object.fromEntries(Object.entries(current).filter(([id]) => listed.has(id))),
        );
      } else {
        setStatus('cli-unavailable');
        setIssues([
          {
            id: 'health.cli-unavailable',
            severity: 'error',
            summary: "Agent Harbor's command-line tool could not be run",
            detail: 'The health page could not reach the main process.',
          },
        ]);
      }
    } finally {
      setChecking(false);
      setLoaded(true);
    }
  }

  /** Run one row's fix: the button is the confirmation, the main process runs the command. */
  async function runFix(row: RowModel, issue: RendererIssue): Promise<void> {
    if (!issue.fix || !canStartFix(issue, fixStates())) {
      return;
    }
    const api = bridge();
    const label = FIX_LABELS[issue.fix.action];
    setFixStates(current => startFix(current, issue.id, issue.fix!.interactive));
    setAnnouncement(`Working: ${label}.`);

    const reply = api ? await api.fix(issue.id) : null;
    const outcome: FixOutcome = reply ?? {
      state: 'failed',
      message: 'The fix could not be started.',
      nextSteps: [],
    };
    setFixStates(current => applyFixResult(current, issue.id, outcome));
    if (reply) {
      setIssues(reply.issues);
    }

    if (outcome.state === 'succeeded') {
      setAnnouncement(`Fixed: ${issue.summary} It is no longer listed.`);
      setFixStates(current =>
        Object.fromEntries(Object.entries(current).filter(([id]) => id !== issue.id)),
      );
    } else if (outcome.state === 'needs-user-action') {
      setAnnouncement(outcome.message);
    } else {
      setAnnouncement(`Failed: ${outcome.message}`);
    }

    // Focus moves to the row's status text after the fix, or to the heading when the row
    // has left the list. It never moves while a fix runs.
    queueMicrotask(() => {
      const target = document.getElementById(row.statusId);
      if (outcome.state !== 'succeeded' && target) {
        target.focus();
      } else {
        headingRef?.focus();
      }
    });
  }

  async function openSettings(issue: RendererIssue): Promise<void> {
    await bridge()?.openSettings(issue.id);
  }

  onMount(() => {
    void refresh();
    const onFocus = () => {
      if (loaded()) {
        void refresh();
      }
    };
    window.addEventListener('focus', onFocus);
    onCleanup(() => window.removeEventListener('focus', onFocus));
  });

  const issueById = (id: string) => issues().find(issue => issue.id === id);

  return (
    <main class="health" aria-labelledby="health-heading" data-testid="health-page">
      <header class="health-header">
        <h1
          id="health-heading"
          data-testid="health-heading"
          tabIndex={-1}
          ref={el => (headingRef = el)}
        >
          {model().heading}
        </h1>
        <button
          type="button"
          data-testid="health-recheck"
          aria-disabled={model().recheck.disabled}
          onClick={() => {
            if (!checking()) void refresh();
          }}
        >
          {model().recheck.text}
        </button>
      </header>

      <div role="status" aria-live="polite" class="sr-only" data-testid="health-live">
        {model().liveRegion.text}
      </div>

      <Show when={model().emptyText}>
        {text => (
          <p class="health-empty" data-testid="health-empty">
            {text()}
          </p>
        )}
      </Show>

      {/* Index, not For: a row keeps its DOM while its state changes, so the button a user
          pressed keeps focus until the fix ends. */}
      <ul class="health-issues" aria-label="Health issues" data-testid="health-issues">
        <Index each={model().rows}>
          {rowAt => {
            const row = () => rowAt();
            const issue = () => issueById(row().id)!;
            return (
              <li class={`health-issue severity-${row().severity}`} data-testid={row().testId}>
                <p class="severity" data-testid="health-severity">
                  <span aria-hidden="true" data-testid="health-glyph">
                    {row().severityGlyph}
                  </span>{' '}
                  {row().severityLabel}
                </p>
                <h2 class="summary" data-testid="health-summary">
                  {row().summary}
                </h2>
                <Show when={row().detail}>
                  {detail => (
                    <details data-testid="health-detail">
                      <summary>Details</summary>
                      <p>{detail()}</p>
                    </details>
                  )}
                </Show>
                <Show when={row().remedy}>
                  {remedy => (
                    <p class="remedy" data-testid="health-remedy">
                      {remedy()}
                    </p>
                  )}
                </Show>
                <p id={row().statusId} tabIndex={-1} class="status" data-testid="health-status">
                  {row().status.text}
                </p>
                <Show when={row().nextSteps.length > 0}>
                  <ul class="next-steps" data-testid="health-next-steps">
                    <For each={row().nextSteps}>
                      {step => <li data-testid="health-next-step">{step}</li>}
                    </For>
                  </ul>
                </Show>
                <div class="actions">
                  <Show when={row().fix}>
                    {fix => (
                      <button
                        type="button"
                        data-testid={`health-fix-${row().id}`}
                        aria-label={fix().accessibleName}
                        aria-disabled={fix().disabled}
                        onClick={() => void runFix(row(), issue())}
                      >
                        {fix().text}
                      </button>
                    )}
                  </Show>
                  <Show when={row().openSettings}>
                    <button
                      type="button"
                      data-testid={`health-settings-${row().id}`}
                      aria-label={`Open System Settings: ${row().summary}`}
                      onClick={() => void openSettings(issue())}
                    >
                      Open System Settings
                    </button>
                  </Show>
                  <Show when={row().copyCommand}>
                    {command => (
                      <button
                        type="button"
                        data-testid={`health-copy-${row().id}`}
                        aria-label={`Copy command: ${row().summary}`}
                        onClick={() => void navigator.clipboard?.writeText(command())}
                      >
                        Copy command
                      </button>
                    )}
                  </Show>
                  <Show when={row().recheck}>
                    <button
                      type="button"
                      data-testid={`health-recheck-${row().id}`}
                      aria-label={`Re-check: ${row().summary}`}
                      aria-disabled={checking()}
                      onClick={() => void refresh()}
                    >
                      Re-check
                    </button>
                  </Show>
                </div>
              </li>
            );
          }}
        </Index>
      </ul>

      <footer class="health-footer" data-testid="health-footer">
        {model().footer}
      </footer>
    </main>
  );
}
