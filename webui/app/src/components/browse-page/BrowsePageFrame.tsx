/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A browse page's frame, in the task page's shell (the operator, 2026-11-23):
 * the page top bar with the sidebar toggles, the hamburger menu, the
 * workspace switcher and the page's title as crumbs and the search box; the
 * left sidebar of running sessions; the page's centre column (its card list);
 * the right sidebar holding the focused card's contents; the status bar with
 * the inbox. The workspace index and the inbox page draw it over
 * {@link createBrowseShellVM}. Renders from its ViewModel only.
 */

import { Title } from '@solidjs/meta';
import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
import { SessionSearchBox } from '@agent-harbor/webui-shared/components/task-details/SessionSearchBox';
import { PageStatusBar } from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import {
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';

import { HamburgerMenu } from '../layout/HamburgerMenu';
import { PageTitleCrumbs } from '../layout/PageWorkspaceSwitcher';
import { StatusBarInbox } from '../common/InboxNavigation';
import { WorkspaceSidebar } from '../sidebar/WorkspaceSidebar';
import type { BrowseShellVM } from './browse-shell-vm';

export interface BrowsePageFrameProps {
  shell: BrowseShellVM;
  /** The page's title: the last crumb and the document title. */
  title: string;
  /** The test ids' prefix: `<testId>-page`, `-top-bar`, `-shell`, `-status-bar` (the search box is `session-search`, as on every page). */
  testId: string;
  /** The right toggle's tooltip: what the right sidebar shows. */
  rightToggleLabel: string;
  /** The centre column. */
  center: JSX.Element;
  /** The right sidebar. */
  contents: JSX.Element;
}

export function BrowsePageFrame(props: BrowsePageFrameProps): JSX.Element {
  const shell = props.shell;
  const documentTitle = () => {
    const title = props.title;
    return format(
      t({
        comment: "The browser tab's title: the page's title, then the product name.",
      })`${title} — Agent Harbor`,
    );
  };
  return (
    <div class="flex h-full min-h-0 flex-col bg-surface-page" data-testid={`${props.testId}-page`}>
      <Title>{documentTitle()}</Title>
      <PageTopBar
        testId={`${props.testId}-top-bar`}
        left={
          <>
            <TaskDetailsSidebarToggleButton
              side="left"
              label={format(t`Toggle the conversations and branches sidebar`)}
              active={shell.layout().isTaskListVisible}
              onClick={() => shell.toggleTree()}
              maximized={shell.fullWidth() === 'left'}
              otherMaximized={shell.fullWidth() === 'right'}
              onMaximizedChange={maximized => shell.setFullWidth(maximized ? 'left' : null)}
            />
            <Show when={shell.menuSections}>
              {sections => <HamburgerMenu sections={sections()()} isActive={() => false} />}
            </Show>
          </>
        }
        crumbs={<PageTitleCrumbs services={shell.workspaceSwitcher} title={props.title} />}
        actions={
          // The task page's search box (specs/Hub-Synced-Session-Search.md,
          // HSS4): the hub's sessions and the tree's conversations.
          <SessionSearchBox
            sources={shell.searchSources}
            {...(shell.searchValues ? { values: shell.searchValues } : {})}
            navigate={shell.openSearchHit}
            bindShortcuts
            testId="session-search"
          />
        }
        right={
          <TaskDetailsSidebarToggleButton
            side="right"
            label={props.rightToggleLabel}
            active={shell.layout().isFilesVisible}
            onClick={() => shell.toggleDetail()}
            maximized={shell.fullWidth() === 'right'}
            otherMaximized={shell.fullWidth() === 'left'}
            onMaximizedChange={maximized => shell.setFullWidth(maximized ? 'right' : null)}
          />
        }
      />
      <TaskDetailsShell
        class="min-h-0 flex-1"
        layout={shell.layout()}
        testId={`${props.testId}-shell`}
        resizable
        expanded={shell.fullWidth()}
        onExpandedChange={shell.setFullWidth}
        onSidebarHide={shell.hideSidebar}
        onSidebarsFit={shell.sidebarsFit}
        sidebarLabels={{
          right: format(
            t({
              ctx: 'sidebar',
              comment: "The right sidebar's name: the focused card's contents.",
            })`Contents`,
          ),
        }}
        taskList={<WorkspaceSidebar vm={shell.sidebar} />}
        center={props.center}
        files={props.contents}
      />
      <PageStatusBar
        testId={`${props.testId}-status-bar`}
        label={format(
          t({
            ctx: 'status bar',
            comment: "The accessible name of the page's status bar.",
          })`Status`,
        )}
        trailing={<StatusBarInbox />}
      />
    </div>
  );
}
