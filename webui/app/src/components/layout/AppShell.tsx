/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The running app's shell around a page: the inbox, the {@link AppFrame}
 * (window-controls safe area, status bar) and the shell's one top bar
 * ({@link Navbar}) with the live workspace crumb and search. The `(app)`
 * layout and the Portal and Admin layouts all render their pages in it, so
 * every page of the app sits in one frame (the operator, 2026-11-24:
 * specs/Design-System/WebUI/portal-and-admin.md). Its one layout rule
 * (WUI-SH-10, WUI-SH-11, TOP-66): the left sidebar (the workspace tree) is
 * open by default on every page, a page's side panel ({@link ShellSidePanel})
 * goes in the right sidebar, and both sidebar toggles are always drawn at the
 * same places in the bar, the right one disabled on a page with no side panel.
 * The story counterpart is
 * `stories/app-page-frame.tsx`, which draws {@link AppShellView} over the
 * stand-ins.
 */

import { useNavigate } from '@solidjs/router';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { createEffect, createSignal, on, onCleanup, Show, untrack, type JSX } from 'solid-js';

import {
  noSidePanelReason,
  TaskDetailsShell,
  TaskDetailsSidebarToggleButton,
} from '@agent-harbor/webui-shared/components/task-details/TaskDetailsShell';
import {
  createRightSidebarTakeover,
  RightSidebarHostContext,
} from '@agent-harbor/webui-shared/components/task-details/RightSidebarSlot';
import { readSidebarSetting, saveSidebarSetting } from '@agent-harbor/webui-shared/lib/ui-settings';
import { sidebarsStartHidden } from '@agent-harbor/webui-shared/lib/shell-layout';
import { createShownSidebars } from '@agent-harbor/webui-shared/lib/sidebar-preference';
import { TaskDetailsLayoutVM } from '@agent-harbor/webui-shared/viewmodel/task-details-layout-vm';
import { createRestSessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';

import { AppFrame } from './AppFrame';
import { InstallAppBanner } from './InstallAppBanner';
import { Navbar, type NavbarProps, type NavbarSearch } from './Navbar';
import { ShellSidePanelContext, type ShellSidePanelRegistration } from './ShellSidePanel';
import { WorkspaceSidebar } from '../sidebar/WorkspaceSidebar';
import { createWorkspaceSidebarVM } from '../sidebar/workspace-sidebar-vm';
import type { WorkspaceSidebarServices } from '../sidebar/workspace-sidebar-services';
import { InboxProvider } from '../../contexts/InboxContext';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import { createLiveWorkspaceSidebarServices, sharedHomeApi } from '../sidebar/live-services';
import { treeSearchBoxSources } from '../sidebar/tree-search';
import { apiClient } from '../../lib/api';
import { readExecutorSummary, type ExecutorSummaryService } from '../../services/executor-summary';
import { RingToast } from '../calls/RingToast';
import { answerOnOpenState } from '../../lib/voice/calls/answer-on-open';
import { microphoneHelpUrl } from '../../lib/voice/calls/microphone-help';
import { ActiveCall } from '../calls/ActiveCall';
import { LargeRingBanner } from '../calls/large-screen/LargeRingBanner';
import { ShellCallsContext } from '../calls/shell-calls';
import {
  browserLargeScreenOptions,
  createLargeScreenService,
} from '../../lib/voice/calls/large-screen-mode';
import type { CallVM } from '../../lib/voice/calls/call';
import { createInboxModeVM } from '../../lib/voice/calls/inbox-mode';
import { createLiveCallsServices } from '../calls/live-services';
import type { AnsweredCallServices } from '../../lib/voice/calls/answered';
import {
  createRingsVM,
  stillRinging,
  type AnsweredCall,
  type CallsServices,
} from '../../lib/voice/calls/rings';
import type { RingAlertStart } from '../../lib/voice/calls/ring-alert-browser';

export interface AppShellViewProps {
  /** False for a page that carries its own top bar (default: the shell's bar). */
  navbar?: boolean;
  /** The page's title in the bar (its `h1`); absent: the app menu's entry for the route. */
  title?: string | undefined;
  /** The bar's workspace crumb. */
  workspaceSwitcher: NonNullable<NavbarProps['workspaceSwitcher']>;
  /** The bar's search completion. */
  search: NonNullable<NavbarProps['search']>;
  /**
   * The executor-summary service: the bar's executor button reads it, and so
   * does the sidebar's fleet pulse when the shell builds its services.
   */
  executors: NavbarProps['executors'];
  /**
   * The left sidebar's services: the workspace tree, open by default on every
   * page of the shell (WUI-SH-10). Absent: no left sidebar (its toggle stays,
   * disabled).
   */
  sidebar?: WorkspaceSidebarServices | undefined;
  /**
   * The calls' services: with them the shell rings a call as a toast on every
   * page, those with the shell's bar and those with their own
   * (specs/WebUI-PRD.md § Incoming Calls, WCALL-AREQ1). Absent: no ring.
   */
  calls?: CallsServices | undefined;
  /**
   * The services of a call this tab answers: with them the shell holds the
   * call, its panel and its bar (WCALL-AREQ4: the call belongs to the shell,
   * not to the page). Absent: an answer is only reported to `onCallAnswered`.
   */
  answeredCalls?: AnsweredCallServices | undefined;
  /** Called with the call an answer from this tab opened. */
  onCallAnswered?: ((call: AnsweredCall) => void) | undefined;
  /**
   * Called with a call Show on… sent to this tab's surface (WCALL-AREQ9); the
   * live shell opens it with `/calls/{id}?display=large`.
   */
  onCallDisplay?: ((callId: string) => void) | undefined;
  /**
   * The ring's tone and system notifications, started with the rings that
   * still ring (WCALL-AREQ2: one tab per browser rings aloud). The live shell
   * passes the browser's (lib/voice/calls/ring-alert-browser.ts); absent, as
   * in stories and tests, the ring is shown and silent. Its second argument
   * opens a ring whose system notification was clicked.
   */
  ringAlert?: RingAlertStart | undefined;
  /**
   * Called with the ring id when the ring's system notification is clicked:
   * the live shell opens `/calls/{id}` marked, in its history state, as opened
   * to answer, and that page answers (WCALL-AREQ3; lib/voice/calls/answer-on-open.ts).
   */
  onRingNotificationClick?: ((ringId: string) => void) | undefined;
  children: JSX.Element;
}

/**
 * The shell's one ring toast, over its own rings ViewModel, and the call this
 * tab answered, which the shell holds across pages (WCALL-AREQ4).
 */
function ShellRings(props: {
  services: CallsServices;
  /** The shell's frame: its pages read the shell's calls ({@link ShellCallsContext}). */
  children?: JSX.Element;
  answeredCalls?: AnsweredCallServices | undefined;
  /** The shell's bottom band, where the collapsed call bar goes. */
  band?: () => HTMLElement | undefined;
  /** The right sidebar's place, lent to the open call panel (WCALL-AREQ4). */
  panelPlace?: () => HTMLElement | undefined;
  onPanelOpen?: (open: boolean) => void;
  onCallAnswered?: ((call: AnsweredCall) => void) | undefined;
  onCallDisplay?: ((callId: string) => void) | undefined;
  onRingNotificationClick?: ((ringId: string) => void) | undefined;
  ringAlert?: RingAlertStart | undefined;
}): JSX.Element {
  const [active, setActive] = createSignal<AnsweredCall | undefined>();
  const [callVM, setCallVM] = createSignal<CallVM | undefined>();
  // Large-screen mode on this device (Settings → Calls; WCALL-AREQ9).
  const largeScreen = createLargeScreenService(browserLargeScreenOptions());
  const vm = createRingsVM(props.services, {
    onAnswered: call => {
      if (props.answeredCalls) setActive(call);
      else call.releaseMicrophone();
      props.onCallAnswered?.(call);
    },
    onDisplay: call => props.onCallDisplay?.(call.callId),
  });
  onCleanup(() => vm.dispose());
  // "Inbox by voice" (WCALL-AREQ6): its call is held as an answered ring's,
  // and the mode is off once that call ends, however it ended.
  const start = props.services.startInboxMode;
  const stop = props.services.stopInboxMode;
  const inboxMode =
    start && stop && props.answeredCalls
      ? createInboxModeVM(
          {
            surface: props.services.surface,
            requestMicrophone: () => props.services.requestMicrophone(),
            start: on => start.call(props.services, on),
            stop: () => stop.call(props.services),
          },
          { onStarted: call => setActive(call) },
        )
      : undefined;
  createEffect(() => {
    const call = callVM();
    if (inboxMode && call && call.endedReason() !== undefined) inboxMode.ended(call.callId);
  });
  props.ringAlert?.(
    () =>
      vm
        .shown()
        .filter(stillRinging)
        .map(item => item.ring),
    ringId => props.onRingNotificationClick?.(ringId),
  );
  return (
    <ShellCallsContext.Provider value={{ rings: vm, answered: active, call: callVM, inboxMode }}>
      {props.children}
      <RingToast
        vm={vm}
        largeScreen={largeScreen.enabled}
        inCall={() => active() !== undefined}
        // A blocked microphone's notice links to this browser's help (WCALL-AREQ3).
        microphoneHelpUrl={microphoneHelpUrl(
          typeof navigator === 'undefined' ? '' : navigator.userAgent,
        )}
      />
      <Show when={props.answeredCalls && active()} keyed>
        {call => (
          <ActiveCall
            answered={call}
            services={props.answeredCalls!}
            barMount={props.band}
            panelPlace={props.panelPlace}
            onPanelOpen={props.onPanelOpen}
            onDismiss={() => {
              inboxMode?.ended(call.callId);
              setActive(undefined);
            }}
            onCallVM={setCallVM}
            largeScreen={largeScreen.enabled}
            ring={
              <Show when={vm.shown().filter(stillRinging)[0]}>
                {item => (
                  <LargeRingBanner
                    kind={item().ring.kind === 'urgent_call' ? 'urgent' : 'call_request'}
                    title={item().ring.title}
                    whyNow={item().ring.whyNow}
                    answer={() => void vm.answer(item().ring.ringId)}
                    decline={() => void vm.decline(item().ring.ringId)}
                  />
                )}
              </Show>
            }
          />
        )}
      </Show>
    </ShellCallsContext.Provider>
  );
}

/**
 * The shell's frame inside the shell's calls when the shell has calls, so its
 * pages can read them (`/calls/{id}`); the frame alone otherwise.
 */
function ShellCallsArea(props: {
  calls: CallsServices | undefined;
  rings: Omit<Parameters<typeof ShellRings>[0], 'services' | 'children'>;
  children: JSX.Element;
}): JSX.Element {
  return (
    <Show when={props.calls} fallback={props.children}>
      {services => (
        <ShellRings services={services()} {...props.rings}>
          {props.children}
        </ShellRings>
      )}
    </Show>
  );
}

/**
 * A side panel's name as its full-screen overlay's title ("inspector" → "Inspector").
 * The page's label arrives already localized; capitalizing its first letter is
 * a no-op in scripts without case.
 */
const overlayName = (label: string | undefined) =>
  label ? label.charAt(0).toUpperCase() + label.slice(1) : format(t`Side panel`);

/** The left sidebar's tree; built while the shell shows it, so it reads only then. */
function ShellTree(props: {
  services: WorkspaceSidebarServices;
  fullWidth: () => boolean;
}): JSX.Element {
  const vm = createWorkspaceSidebarVM(props.services, {
    selection: () => null,
    fullWidth: props.fullWidth,
  });
  return <WorkspaceSidebar vm={vm} />;
}

/**
 * The shell's View: the {@link AppFrame} and its one top bar over the services
 * it is given. {@link AppShell} gives it the live ones inside the live inbox;
 * a story gives it stand-ins inside the stand-in inbox, so both draw this one
 * frame.
 */
export function AppShellView(props: AppShellViewProps): JSX.Element {
  const shellBar = () => props.navbar ?? true;
  // The tree's services, built once for the shell (a live wrapper's prop
  // expression would build new ones on every read).
  const sidebar = untrack(() => props.sidebar);
  // The calls' services, likewise once: one ring stream per tab.
  const calls = untrack(() => props.calls);
  const answeredCalls = untrack(() => props.answeredCalls);
  const ringAlert = untrack(() => props.ringAlert);
  // The bottom band's element: the collapsed call bar is portalled into it,
  // so it is a row above the status bar on every page (WCALL-AREQ4).
  const [band, setBand] = createSignal<HTMLElement | undefined>();
  // The open call panel takes the place of the right sidebar a page shows,
  // the shell's or the page's own shell's (WCALL-AREQ4; RightSidebarSlot).
  const [callPanelOpen, setCallPanelOpen] = createSignal(false);
  const callPlace = createRightSidebarTakeover(callPanelOpen);
  // The user's choice per sidebar, the same on every page (TOP-66): read again
  // whenever a page of the shell's bar opens, since a page with its own bar
  // (task, home, conversation) may have changed it meanwhile.
  const [leftWant, setLeftWant] = createSignal(false);
  const [rightWant, setRightWant] = createSignal(false);
  // What shows: the choices, unless the width hid a sidebar (WUI-SH-12); a
  // toggle saves the choice, the width's hides do not.
  const sidebars = createShownSidebars(
    [
      leftWant,
      value => {
        setLeftWant(value);
        saveSidebarSetting('left', value);
      },
    ],
    [
      rightWant,
      value => {
        setRightWant(value);
        saveSidebarSetting('right', value);
      },
    ],
  );
  const leftOpen = sidebars.left.shown;
  const rightOpen = sidebars.right.shown;
  createEffect(
    on(shellBar, shown => {
      if (!shown) return;
      setLeftWant(readSidebarSetting('left'));
      setRightWant(readSidebarSetting('right'));
      // Too narrow for both sidebars beside the centre: the page alone, the
      // choices kept for a wider window (WUI-SH-12).
      if (sidebarsStartHidden()) {
        sidebars.onSidebarHide('left');
        sidebars.onSidebarHide('right');
      } else sidebars.onSidebarsFit();
    }),
  );
  const [expanded, setExpanded] = createSignal<'left' | 'right' | null>(null);
  // The page's side panel (WUI-SH-11), registered by its <ShellSidePanel>.
  const [panel, setPanel] = createSignal<ShellSidePanelRegistration | null>(null);
  const host = {
    register: (registration: ShellSidePanelRegistration) => {
      setPanel(() => registration);
      return () => {
        if (panel() === registration) setPanel(null);
        if (expanded() === 'right') setExpanded(null);
      };
    },
    reveal: () => sidebars.right.set(true),
  };
  const hasLeft = () => sidebar !== undefined;
  const leftShown = () => hasLeft() && leftOpen();
  const rightShown = () => panel() !== null && rightOpen();
  const layout = () =>
    new TaskDetailsLayoutVM({
      initialTaskListVisible: leftShown(),
      initialFilesVisible: rightShown(),
    });
  const toggle = (side: 'left' | 'right') => {
    if (expanded() === side) setExpanded(null);
    sidebars[side].set(shown => !shown);
  };
  const toggleButton = (side: 'left' | 'right') => {
    const available = () => (side === 'left' ? hasLeft() : panel() !== null);
    return (
      <TaskDetailsSidebarToggleButton
        side={side}
        label={(() => {
          if (side === 'left') return format(t`Toggle the conversations and branches sidebar`);
          // The page's panel name, already localized by the page ("inspector").
          const panelName = panel()?.label;
          if (!panelName) return format(t`Toggle the side panel`);
          return format(
            t({
              comment: 'panelName: what a page’s side panel holds, lowercase, e.g. inspector',
            })`Toggle the ${panelName}`,
          );
        })()}
        active={side === 'left' ? leftShown() : rightShown()}
        onClick={() => toggle(side)}
        maximized={expanded() === side}
        otherMaximized={expanded() !== null && expanded() !== side}
        onMaximizedChange={maximized => setExpanded(maximized ? side : null)}
        {...(available()
          ? {}
          : {
              disabledReason:
                side === 'left' ? format(t`This page has no sidebar`) : noSidePanelReason(),
            })}
      />
    );
  };
  return (
    <ShellSidePanelContext.Provider value={host}>
      <RightSidebarHostContext.Provider value={callPlace.host}>
        {/* The rings sit outside the frame's bar switch, so a page with its own bar rings too. */}
        <ShellCallsArea
          calls={calls}
          rings={{
            answeredCalls,
            band,
            panelPlace: callPlace.place,
            onPanelOpen: setCallPanelOpen,
            onCallAnswered: props.onCallAnswered,
            onCallDisplay: props.onCallDisplay,
            onRingNotificationClick: props.onRingNotificationClick,
            ringAlert,
          }}
        >
          <AppFrame
            band={<div ref={setBand} class="shrink-0" data-testid="app-shell-band" />}
            navbar={
              <Show when={shellBar()}>
                <Navbar
                  executors={props.executors}
                  workspaceSwitcher={props.workspaceSwitcher}
                  search={props.search}
                  title={props.title}
                  leftToggle={toggleButton('left')}
                  rightToggle={toggleButton('right')}
                />
              </Show>
            }
          >
            <Show when={shellBar()} fallback={props.children}>
              <TaskDetailsShell
                class="h-full"
                testId="app-shell-layout"
                layout={layout()}
                resizable
                expanded={expanded()}
                onExpandedChange={setExpanded}
                // The width hid a sidebar: hidden for now, the user's saved
                // choice kept; it shows again once the window is wide enough.
                onSidebarHide={sidebars.onSidebarHide}
                onSidebarsFit={sidebars.onSidebarsFit}
                sidebarLabels={{ right: overlayName(panel()?.label) }}
                taskList={
                  <Show when={sidebar}>
                    {services => (
                      <ShellTree services={services()} fullWidth={() => expanded() === 'left'} />
                    )}
                  </Show>
                }
                center={
                  <div
                    class="min-h-0 flex-1 overflow-hidden bg-surface-page"
                    data-testid="app-shell-page"
                  >
                    {props.children}
                  </div>
                }
                files={panel()?.content()}
              />
            </Show>
          </AppFrame>
        </ShellCallsArea>
      </RightSidebarHostContext.Provider>
    </ShellSidePanelContext.Provider>
  );
}

export type AppShellProps = Omit<
  AppShellViewProps,
  'workspaceSwitcher' | 'search' | 'sidebar' | 'executors'
>;

/** The running app's shell: {@link AppShellView} over the live services, in the live inbox. */
export function AppShell(props: AppShellProps): JSX.Element {
  const navigate = useNavigate();
  const workspaceSwitcher = createLiveWorkspaceSwitcherServices();
  const executors: ExecutorSummaryService = team => readExecutorSummary(team);
  // The shell bar's search box (HSS4): the hub's sessions, and the tree's
  // Manager conversations for free text.
  const sessionSearch = createRestSessionSearchServices(apiClient);
  const search: NavbarSearch = {
    sources: treeSearchBoxSources(sharedHomeApi(), sessionSearch),
    values: sessionSearch.values,
    navigate: path => navigate(path),
  };
  return (
    <InboxProvider>
      <AppShellView
        {...(props.navbar === undefined ? {} : { navbar: props.navbar })}
        title={props.title}
        workspaceSwitcher={workspaceSwitcher}
        search={search}
        executors={executors}
        sidebar={createLiveWorkspaceSidebarServices(path => navigate(path), undefined, executors)}
        // A call rings on every page and, once answered here, stays with the
        // shell across pages (WCALL-AREQ1, WCALL-AREQ4).
        {...createLiveCallsServices()}
        // A call Show on… sent here opens as the companion display (WCALL-AREQ9).
        onCallDisplay={callId => navigate(`/calls/${encodeURIComponent(callId)}?display=large`)}
        onRingNotificationClick={ringId =>
          navigate(`/calls/${encodeURIComponent(ringId)}`, { state: answerOnOpenState(ringId) })
        }
      >
        {props.children}
      </AppShellView>
      {/* On a phone's browser: offer to install the app (specs/Phone-PWA.md § Installing). */}
      <InstallAppBanner />
    </InboxProvider>
  );
}
