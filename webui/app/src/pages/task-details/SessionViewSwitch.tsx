/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The session viewer's GUI / TUI / LLM switch (TDP-AREQ11), one component for
 * every place a session's viewer is shown: the centre column (the left end of
 * the Instructions Card's bottom row; the operator, 2026-11-19) and a Manager's
 * reframed question's embedded session view (TDP-AREQ26).
 *
 * It is the shared segmented control (`.segmented`, `.segmented-item`): GUI
 * with its GUI-style menu in front (activity-feed-gui.md FST-B-25,
 * `[[E] GUI]`), TUI, and LLM with its availability state (gray, with the
 * reason, when the session has no LLM traffic; specs/LLM-Traffic-Sources.md).
 */

import { Show, type JSX } from 'solid-js';
import type { LlmTrafficAvailability } from '@agent-harbor/rest-client';
import type { Verbosity } from '@agent-harbor/webui-shared/lib/activity-presentation';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { GuiStyleMenuButton } from '../../components/task-details/GuiStyleControl';
import type { SessionViewKind } from '../../viewmodel/reframed-question-vm';
import { LlmTrafficTab } from './LlmTrafficTab';

/** A tab of the switch: a segment of the shared segmented control. */
const TAB_CLASS = 'segmented-item';

/** The GUI style's level and its saved value, and how to change and save it. */
export interface GuiStyleControl {
  level: Verbosity;
  saved: Verbosity;
  onChange: (level: Verbosity) => void;
  onSave: () => void;
}

export interface SessionViewSwitchProps {
  /** The view shown. */
  view: SessionViewKind;
  onView: (view: SessionViewKind) => void;
  /** The session whose LLM traffic the LLM tab checks; none: no LLM tab. */
  sessionId?: string | undefined;
  loadLlmTrafficAvailability: (sessionId: string) => Promise<LlmTrafficAvailability>;
  guiStyle: GuiStyleControl;
  /** The tab list's accessible name. */
  label: string;
  /**
   * The test ids' prefix: `<prefix>-switch`, `<prefix>-tabs` and
   * `<prefix>-tab-<view>` (the centre column's are `center-view`).
   */
  testIdPrefix: string;
}

export function SessionViewSwitch(props: SessionViewSwitchProps): JSX.Element {
  return (
    <div class="flex flex-none items-center gap-1" data-testid={`${props.testIdPrefix}-switch`}>
      <div class="segmented flex-none">
        <div
          class="flex items-stretch gap-0.5"
          role="tablist"
          aria-label={props.label}
          data-testid={`${props.testIdPrefix}-tabs`}
        >
          {/* GUI and its GUI style: the style box in front of "GUI" opens the
              style menu; "GUI" itself switches views. */}
          <span
            class={`${TAB_CLASS} gap-0 p-0`}
            data-selected={props.view === 'activity'}
            role="presentation"
          >
            <GuiStyleMenuButton
              level={props.guiStyle.level}
              saved={props.guiStyle.saved}
              onChange={props.guiStyle.onChange}
              onSave={props.guiStyle.onSave}
              guiShown={props.view === 'activity'}
              onShowGui={() => props.onView('activity')}
            />
            <button
              type="button"
              role="tab"
              aria-selected={props.view === 'activity'}
              data-testid={`${props.testIdPrefix}-tab-activity`}
              title={format(t`GUI: the conversation and the agent's activity, rendered`)}
              onClick={() => props.onView('activity')}
              class="self-stretch py-0.5 ps-1 pe-2.5"
            >
              {format(
                t({
                  comment:
                    "The view switch's tab of the rendered conversation; an abbreviation usually kept as is",
                })`GUI`,
              )}
            </button>
          </span>
          <button
            type="button"
            role="tab"
            aria-selected={props.view === 'terminal'}
            data-testid={`${props.testIdPrefix}-tab-terminal`}
            title={format(t`TUI: the agent's own terminal interface`)}
            onClick={() => props.onView('terminal')}
            class={TAB_CLASS}
          >
            {format(
              t({
                comment:
                  "The view switch's tab of the agent's terminal; an abbreviation usually kept as is",
              })`TUI`,
            )}
          </button>
          <Show when={props.sessionId} keyed>
            {sessionId => (
              <LlmTrafficTab
                sessionId={sessionId}
                loadAvailability={props.loadLlmTrafficAvailability}
                selected={props.view === 'raw-llm'}
                onSelect={() => props.onView('raw-llm')}
                class={TAB_CLASS}
                testId={`${props.testIdPrefix}-tab-raw-llm`}
              />
            )}
          </Show>
        </div>
      </div>
    </div>
  );
}
