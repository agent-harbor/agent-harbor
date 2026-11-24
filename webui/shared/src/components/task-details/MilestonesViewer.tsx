/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * MilestonesViewer — Popup modal showing milestone progress.
 *
 * Triggered by clicking any progress bar (dashboard cards, sidebar,
 * task details top bar). Shows the full MilestoneTracker inside a modal.
 */

import { Show, type JSX } from 'solid-js';
import { Modal } from '../common/Modal.js';
import { MilestoneTracker, type MilestoneTrackerProps } from './MilestoneTracker.js';

// =============================================================================
// Types
// =============================================================================

export interface MilestonesViewerProps extends MilestoneTrackerProps {
  isOpen: boolean;
  onClose: () => void;
  taskName?: string;
}

// =============================================================================
// Component
// =============================================================================

/** The shared Modal frame (POP-19 to POP-21): one header style for every dialog. */
export function MilestonesViewer(props: MilestonesViewerProps): JSX.Element {
  return (
    <Show when={props.isOpen}>
      <Modal
        title="Milestones"
        {...(props.taskName ? { subtitle: props.taskName } : {})}
        onClose={() => props.onClose()}
        size="sm"
        backdropTestId="milestones-viewer"
        bodyClass="p-5"
      >
        <MilestoneTracker
          milestones={props.milestones}
          progress={props.progress}
          {...(props.currentMilestone ? { currentMilestone: props.currentMilestone } : {})}
        />
      </Modal>
    </Show>
  );
}

export default MilestonesViewer;
