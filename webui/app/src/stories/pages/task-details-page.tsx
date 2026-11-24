/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task details page over a fixture, in the app frame: the one place the
 * page stories build it (TaskDetails.stories.tsx), so every story is the same
 * page. Also used by the feed-style prototypes' In Page stories (FST-33).
 */

import { AppFrame } from '../../components/layout/AppFrame';
import { createTaskDetailsPageVM } from '../../pages/task-details/task-details-page-vm';
import type { TaskDetailsPageOptions } from '../../pages/task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import { StorybookProviders } from '../MockProviders';
import { FakeInboxProvider } from '../../stand-ins/inbox';
import {
  createMockTaskDetailsServices,
  type TaskDetailsFixture,
} from '../../stand-ins/task-details';
import { standInServices } from '../../stand-ins';

/** The page over a fixture, in the app frame. One place builds it, so every story is the same page. */
export function page(fixture: TaskDetailsFixture, options: TaskDetailsPageOptions = {}) {
  return (
    <StorybookProviders>
      {/* The top bar's inbox (‹ Prev, bell, Next ›) and the priority light's level. */}
      <FakeInboxProvider>
        <AppFrame>
          <TaskDetailsPageView
            vm={createTaskDetailsPageVM(
              standInServices(createMockTaskDetailsServices(fixture)),
              options,
            )}
          />
        </AppFrame>
      </FakeInboxProvider>
    </StorybookProviders>
  );
}
