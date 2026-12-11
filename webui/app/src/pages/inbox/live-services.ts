/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page's live services: `GET /api/v1/inbox` in the page's scope,
 * the app's inbox for opening an item and approving a budget pause (so the
 * bell, Next and Prev follow), the task page's changes reads, and the browse
 * page's shell as the workspace index wires it.
 */

import { useSearchParams } from '@solidjs/router';
import type { SessionEvent } from '@agent-harbor/rest-client';
import type { SessionInboxItem } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

import {
  createLiveWorkspaceSidebarServices,
  routerUrlQuery,
} from '../../components/sidebar/live-services';
import { inboxItemPath, useInbox } from '../../contexts/InboxContext';
import { usePlatform } from '../../contexts/PlatformContext';
import { apiClient } from '../../lib/api';
import { createRestSessionSearchServices } from '@agent-harbor/webui-shared/lib/session-search-results';
import { followInboxHref, requestScopeQuery } from '../../lib/inbox-page-path';
import { getAppMenuSections } from '../../lib/nav-registry';
import { createLiveWorkspaceSwitcherServices } from '../../lib/workspace-switcher-live';
import { currentRequestScope } from '../../state/live-store';
import { createLiveTaskChangesApi } from '../task-details/live-services';
import type { InboxCardServices } from './card-services';
import type { InboxPageServices } from './services';
import { sendReply } from './reply';

export function createLiveInboxPageServices(
  navigate: InboxPageServices['navigate'],
): InboxPageServices {
  const { capabilities, webSession } = usePlatform();
  const inbox = useInbox();
  // The sidebar's history search is mirrored in `?q=`, as on the task and home pages.
  const [searchParams, setSearchParams] = useSearchParams();
  return {
    readInbox: () => apiClient.getInbox(currentRequestScope()),
    openItem: item => (inbox ? inbox.open(item) : followInboxHref(inboxItemPath(item), navigate)),
    ...(inbox ? { approveBudget: inbox.approveBudget } : {}),
    changes: createLiveTaskChangesApi(),
    cards: createLiveInboxCardServices(),
    ...withStorage(browserStorage()),
    scopeQuery: requestScopeQuery,
    navigate,
    menuSections: () =>
      getAppMenuSections(capabilities(), { signedInToHub: webSession() !== null }),
    workspaceSwitcher: createLiveWorkspaceSwitcherServices(),
    // The top bar search box's session search and values (HSS4), as the shell bar's.
    search: createRestSessionSearchServices(apiClient),
    sidebar: createLiveWorkspaceSidebarServices(
      path => navigate(path),
      routerUrlQuery(
        () => searchParams as Record<string, string | string[] | undefined>,
        (next, options) => setSearchParams(next, options),
      ),
    ),
  };
}

const withStorage = (storage: InboxPageServices['storage'] | undefined) =>
  storage ? { storage } : {};

/** This browser's `localStorage`, or none where it cannot be reached. */
function browserStorage(): InboxPageServices['storage'] | undefined {
  try {
    return typeof localStorage === 'undefined' ? undefined : localStorage;
  } catch {
    return undefined;
  }
}

/**
 * The cards' reads and calls over the REST client (WINBOX-AREQ2/3), each the
 * route the task page uses for the same form. The kinds the server does not
 * send yet (security, AREQ and command items) have their routes here too,
 * so they work once it does; the command's terminal waits on its PTY
 * reference (a gap: ~/ah/ux-inbox-page-handover.md).
 */
function createLiveInboxCardServices(): InboxCardServices {
  /** The task each read feedback request belongs to, for its answer. */
  const taskOf = new Map<string, string>();
  const pendingFeedback = async (item: SessionInboxItem) => {
    const sessions = [item.session.id, item.managerDisposition?.forkSessionId].filter(
      (id): id is string => !!id,
    );
    for (const sessionId of sessions) {
      const list = await apiClient.listFeedbackRequests(sessionId);
      const wanted = item.managerDisposition?.reframedRequestId ?? item.requestId;
      const found =
        list.items.find(request => request.id === wanted) ??
        list.items.find(request => request.reframes?.inboxItemId === item.id);
      if (found) {
        taskOf.set(found.id, found.taskId ?? list.taskId);
        return found;
      }
    }
    return undefined;
  };
  return {
    questionFor: async item =>
      item.question && item.requestId
        ? {
            request: item.requestId,
            kind: item.kind === 'permission_gate' ? 'confirmation' : 'free_form',
            prompt: item.question,
            timestamp: item.enteredAt,
          }
        : undefined,
    answerQuestion: (item, request, answer) =>
      apiClient.answerQuestion(item.session.id, request, answer),
    feedbackFor: pendingFeedback,
    respondToFeedback: async (item, feedbackId, response) => {
      await apiClient.respondToFeedback(taskOf.get(feedbackId) ?? item.session.id, feedbackId, {
        response,
      } as Parameters<typeof apiClient.respondToFeedback>[2]);
    },
    reply: (item, text) =>
      sendReply((id, prompt) => apiClient.promptSession(id, prompt), item.session.id, text),
    approvalRequestsFor: async item =>
      (await apiClient.listApprovalRequests('pending', item.session.id)).items,
    decideApprovalRequest: (requestId, decision) =>
      apiClient.decideApprovalRequest(requestId, decision),
    loginRequestsFor: async item =>
      (await apiClient.listLoginRequests('pending')).items.filter(
        request => request.sessionId === item.session.id,
      ),
    sudoApprovalsFor: async item =>
      (await apiClient.listSudoApprovals(item.session.id)).items.filter(
        approval => approval.id === item.security?.requestId,
      ),
    resolveSudoApproval: async (sessionId, requestId, request) =>
      (await apiClient.resolveSudoApproval(sessionId, requestId, request)).resolved,
    domainApprovalsFor: async item =>
      (await apiClient.listDomainApprovals(item.session.id)).items.filter(
        approval => approval.id === item.security?.requestId,
      ),
    resolveDomainApproval: async (sessionId, requestId, request) =>
      (await apiClient.resolveDomainApproval(sessionId, requestId, request)).resolved,
    sessionEvents: async sessionId =>
      ((await apiClient.getSession(sessionId)).recent_events ?? []) as SessionEvent[],
  };
}
