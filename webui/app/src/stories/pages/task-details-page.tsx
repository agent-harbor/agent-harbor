/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page over a fixture, in the app frame: the one place the
 * page stories build it (TaskDetails.stories.tsx), so every story is the same
 * page. Also used by the feed-style prototypes' In Page stories (FST-33).
 */

import { createTaskDetailsPageVM } from '../../pages/task-details/task-details-page-vm';
import type { TaskDetailsPageOptions } from '../../pages/task-details/task-details-page-vm';
import type { InboxItem } from '@agent-harbor/rest-client';
import type { TaskDetailsServices } from '../../pages/task-details/services';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';
import {
  createMockTaskDetailsServices,
  type TaskDetailsFixture,
} from '../../stand-ins/task-details';
import { standInServices } from '../../stand-ins';
import type { StandInInboxOptions } from '../../stand-ins/inbox';
import type { CallsServices } from '../../lib/voice/calls/rings';
import type { AnsweredCallServices } from '../../lib/voice/calls/answered';

/** What a story may change about the page's surroundings (not the page itself). */
export interface TaskDetailsStoryFrame {
  /** The stand-in inbox's items (the status bar's bell, ‹ Prev / Next ›); absent: its default items. */
  inboxItems?: InboxItem[];
  /** How the stand-in inbox's read goes (loading, failed, a server not read). */
  inbox?: StandInInboxOptions;
  /** Changes one stand-in service, as a failing search, before the ViewModel is built. */
  services?: (services: TaskDetailsServices) => TaskDetailsServices;
  /** The calls stand-in: a call rings over the page (WCALL-AREQ1); absent: none. */
  calls?: CallsServices;
  /** The answered call's stand-in: an answer opens the call panel (WCALL-AREQ4). */
  answeredCalls?: AnsweredCallServices;
}

/** The page over a fixture, in the app frame. One place builds it, so every story is the same page. */
export function page(
  fixture: TaskDetailsFixture,
  options: TaskDetailsPageOptions = {},
  frame: TaskDetailsStoryFrame = {},
) {
  const services = createMockTaskDetailsServices(fixture);
  return (
    <StorybookProviders>
      {/* The top bar's inbox (‹ Prev, bell, Next ›) and the priority light's level. */}
      <AppPageFrame
        navbar={false}
        {...(frame.inboxItems ? { inboxItems: frame.inboxItems } : {})}
        {...(frame.inbox ? { inbox: frame.inbox } : {})}
        {...(frame.calls ? { calls: frame.calls } : {})}
        {...(frame.answeredCalls ? { answeredCalls: frame.answeredCalls } : {})}
      >
        <TaskDetailsPageView
          vm={createTaskDetailsPageVM(
            standInServices(frame.services ? frame.services(services) : services),
            options,
          )}
        />
      </AppPageFrame>
    </StorybookProviders>
  );
}
