/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M6, Step "How should Agent Harbor run on this computer?".
 *
 * The GUI half of the same question the TUI wizard asks. Both toggles are on
 * by default, an unavailable one renders DISABLED with its reason rather than
 * being hidden, and declining both is a supported answer that is never
 * presented as a problem.
 */

import { createSignal, Show } from 'solid-js';
import type {
  WizardState,
  OnboardingStatus,
  ModeStatusBody,
  ResidentModesBody,
} from '../../main/onboarding-wizard/wizard-state';

interface RunModesScreenProps {
  state: WizardState;
  status: OnboardingStatus;
  onNext: () => void;
  onBack: () => void;
}

import {
  LINGER_COMMAND,
  MODE_LABELS as LABELS,
  modeDetail,
  modesToPost,
  showsLingerNote,
} from '../../main/onboarding-wizard/fleet-steps';

export const RunModesScreen = (props: RunModesScreenProps) => {
  const modes = (): ResidentModesBody | undefined => props.status.modes;
  const [autostart, setAutostart] = createSignal(props.state.autostartEnabled);
  const [acceptRemoteTasks, setAcceptRemoteTasks] = createSignal(
    props.state.acceptRemoteTasksEnabled,
  );
  const [saving, setSaving] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);

  const toggle = (mode: 'autostart' | 'acceptRemoteTasks', status: ModeStatusBody | undefined) => {
    // A disabled toggle does nothing when clicked. Rendering it disabled and
    // then honouring the click would be worse than hiding it.
    if (!status?.available) return;
    if (mode === 'autostart') setAutostart(!autostart());
    else setAcceptRemoteTasks(!acceptRemoteTasks());
  };

  const confirm = async () => {
    setSaving(true);
    setError(null);
    try {
      // Exactly one POST per mode the user could actually answer. A mode that
      // rendered disabled was never theirs to decide, so no request is made
      // for it — the server would only refuse it back.
      const wanted = modesToPost(modes(), {
        autostart: autostart(),
        acceptRemoteTasks: acceptRemoteTasks(),
      });
      for (const { mode, enabled } of wanted) {
        await (window as any).electron.wizardSetMode(mode, enabled);
      }
      props.onNext();
    } catch (e) {
      // Declining to record a mode must not strand the user in the wizard.
      setError(e instanceof Error ? e.message : String(e));
      props.onNext();
    } finally {
      setSaving(false);
    }
  };

  const row = (
    mode: 'autostart' | 'acceptRemoteTasks',
    status: ModeStatusBody | undefined,
    checked: boolean,
  ) => {
    const available = status?.available ?? false;
    return (
      <div
        class={`mode-row ${available ? '' : 'mode-row--disabled'}`}
        data-testid={`mode-${mode}`}
        data-available={available ? 'true' : 'false'}
      >
        <label>
          <input
            type="checkbox"
            checked={available && checked}
            disabled={!available}
            data-testid={`mode-${mode}-toggle`}
            onChange={() => toggle(mode, status)}
          />
          <span class="mode-label">{LABELS[mode]}</span>
        </label>
        <p class="mode-help" data-testid={`mode-${mode}-detail`}>
          {modeDetail(mode, status)}
        </p>
        <Show when={showsLingerNote(status)}>
          {/* Linux lingering is a system-level policy change AH never makes
              for the user, so the command is shown as copyable text. */}
          <pre class="mode-copyable" data-testid={`mode-${mode}-command`}>
            {LINGER_COMMAND}
          </pre>
        </Show>
      </div>
    );
  };

  return (
    <div class="screen run-modes-screen" data-testid="run-modes-screen">
      <h1>How should Agent Harbor run on this computer?</h1>

      {row('autostart', modes()?.autostart, autostart())}
      {row('acceptRemoteTasks', modes()?.acceptRemoteTasks, acceptRemoteTasks())}

      <p class="screen-note">
        Both are optional. Skipping costs you nothing you cannot switch on later.
      </p>

      <Show when={error()}>
        <p class="screen-error" data-testid="run-modes-error">
          {error()}
        </p>
      </Show>

      <div class="screen-actions">
        <button type="button" onClick={props.onBack} data-testid="run-modes-back">
          Back
        </button>
        <button
          type="button"
          onClick={confirm}
          disabled={saving()}
          data-testid="run-modes-continue"
        >
          Continue
        </button>
      </div>
    </div>
  );
};
