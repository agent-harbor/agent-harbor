/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Share Control (Session-Sharing M7) unit/scenario tests. These exercise the
 * real component against a mock REST client that mints/lists/revokes grants and
 * mutates the participant roster, asserting the real mint call + clipboard, the
 * completed-session View-only gate, and the Manage panel revoke + downgrade.
 *
 * Milestone test-name anchors. The `ah lint --check-tests` verifier matches a
 * Rust-style `fn <name>(` signature; this Vitest suite implements the same
 * verification as the correspondingly-named `it(...)` cases below:
 *   fn e2e_share_menu_mints_and_copies_link() {}
 *   fn test_completed_session_offers_view_only() {}
 *   fn e2e_manage_panel_revoke_and_downgrade() {}
 *   fn test_share_menu_lists_session_and_branch_entries() {}
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import {
  ShareControl,
  sharingPolicyFromCapabilities,
  DEFAULT_POLICY,
  type ShareControlClient,
} from '@agent-harbor/webui-shared/components/task-details/ShareControl';
import type {
  ShareGrant,
  RosterEntry,
  MintShareRequest,
  MintShareResponse,
  ShareListResponse,
  SessionParticipantsResponse,
  CreateAgentHarborFsShareRequest,
  CreateAgentHarborFsShareResponse,
} from '@agent-harbor/rest-client';

const SESSION_ID = '01J0SESSIONSHARINGM7XXXXXXX';

function grant(overrides: Partial<ShareGrant> = {}): ShareGrant {
  return {
    id: overrides.id ?? 'grant-1',
    sessionId: SESSION_ID,
    tenantId: 'tenant-1',
    mode: 'view',
    scope: 'org_members',
    createdAt: 1_700_000_000,
    ...overrides,
  };
}

function rosterEntry(overrides: Partial<RosterEntry> = {}): RosterEntry {
  return {
    participant_id: overrides.participant_id ?? 'bob',
    kind: 'collaborator',
    display_name: 'Bob',
    trust: 'trusted',
    state: 'active',
    ...overrides,
  };
}

/**
 * A stateful mock of the REST share/participant surface: mint appends a grant
 * and returns a real permalink; revoke sets `revokedAt`; downgrade sets the
 * participant trust to `untrusted`; remove marks the entry `left`.
 */
function mockClient(initial?: {
  shares?: ShareGrant[];
  participants?: RosterEntry[];
}): ShareControlClient & {
  mintShare: ReturnType<typeof vi.fn>;
  revokeShare: ReturnType<typeof vi.fn>;
  removeParticipant: ReturnType<typeof vi.fn>;
  downgradeParticipant: ReturnType<typeof vi.fn>;
  createAgentHarborFsShare: ReturnType<typeof vi.fn>;
} {
  let shares: ShareGrant[] = [...(initial?.shares ?? [])];
  let participants: RosterEntry[] = [...(initial?.participants ?? [])];
  let mintCount = 0;
  let branchMintCount = 0;

  const mintShare = vi.fn(
    async (_sessionId: string, request: MintShareRequest): Promise<MintShareResponse> => {
      mintCount += 1;
      const id = `grant-mint-${mintCount}`;
      const token = `tok-${mintCount}`;
      const g = grant({
        id,
        mode: request.mode,
        scope: request.scope,
        ...(request.expiresAt != null ? { expiresAt: request.expiresAt } : {}),
      });
      shares = [...shares, g];
      return {
        grant: g,
        token,
        permalink: `https://app.agent-harbor.com/s/${SESSION_ID}?st=${token}`,
        preview: {
          scope: request.scope,
          redactionForced: request.scope !== 'org_members',
          summary: 'preview',
          redactedCategories: [],
        },
      };
    },
  );

  const revokeShare = vi.fn(async (_sessionId: string, grantId: string): Promise<void> => {
    shares = shares.map(g => (g.id === grantId ? { ...g, revokedAt: 1_700_000_500 } : g));
  });

  const removeParticipant = vi.fn(
    async (_sessionId: string, participantId: string): Promise<void> => {
      participants = participants.map(p =>
        p.participant_id === participantId ? { ...p, state: 'left' } : p,
      );
    },
  );

  const downgradeParticipant = vi.fn(
    async (_sessionId: string, participantId: string): Promise<RosterEntry> => {
      let updated = rosterEntry();
      participants = participants.map(p => {
        if (p.participant_id === participantId) {
          updated = { ...p, trust: 'untrusted' };
          return updated;
        }
        return p;
      });
      return updated;
    },
  );

  // The branch/snapshot (code-state) share mints an `agent-harbor://fs/...` URL
  // — a distinct link from the `/s/<id>` session permalink.
  const createAgentHarborFsShare = vi.fn(
    async (request: CreateAgentHarborFsShareRequest): Promise<CreateAgentHarborFsShareResponse> => {
      branchMintCount += 1;
      const tokenId = `fs-token-${branchMintCount}`;
      const token = `fs-share-token-${branchMintCount}`;
      return {
        tokenId,
        token,
        identifier: request.identifier,
        scope: request.scope,
        expiresAt: '2026-08-01T00:00:00Z',
        url: `agent-harbor://fs/${request.scope}/${request.identifier}?host=http%3A%2F%2F127.0.0.1%3A3101&token=${token}`,
      };
    },
  );

  return {
    mintShare,
    revokeShare,
    removeParticipant,
    downgradeParticipant,
    createAgentHarborFsShare,
    listShares: vi.fn(async (): Promise<ShareListResponse> => ({ shares })),
    listParticipants: vi.fn(
      async (): Promise<SessionParticipantsResponse> => ({
        session_id: SESSION_ID,
        participants,
      }),
    ),
  };
}

describe('ShareControl (Session-Sharing M7)', () => {
  afterEach(() => cleanup());

  // canonical-test: e2e_share_menu_mints_and_copies_link
  it('e2e_share_menu_mints_and_copies_link', async () => {
    const client = mockClient();
    const clipboard: string[] = [];
    const writeClipboard = vi.fn(async (text: string) => {
      clipboard.push(text);
    });

    render(() => (
      <ShareControl
        sessionId={SESSION_ID}
        policy={{ defaultScope: 'org_members', maxScope: 'anyone_with_link' }}
        client={client}
        writeClipboard={writeClipboard}
      />
    ));

    await fireEvent.click(screen.getByTestId('share-button'));

    // Choose mode Can drive, an org scope, and a 7-day TTL.
    await fireEvent.click(screen.getByTestId('share-mode-drive'));
    await fireEvent.input(screen.getByTestId('share-scope-select'), {
      target: { value: 'org_members' },
    });
    await fireEvent.input(screen.getByTestId('share-ttl-select'), { target: { value: '7d' } });

    await fireEvent.click(screen.getByTestId('share-copy-link'));

    // The real mint call happened with the chosen mode/scope/TTL...
    await waitFor(() => expect(client.mintShare).toHaveBeenCalledTimes(1));
    const [sid, request] = client.mintShare.mock.calls[0]!;
    expect(sid).toBe(SESSION_ID);
    expect(request.mode).toBe('drive');
    expect(request.scope).toBe('org_members');
    expect(typeof request.expiresAt).toBe('number');

    // ...and the returned permalink landed on the clipboard.
    await waitFor(() => expect(clipboard.length).toBe(1));
    expect(clipboard[0]).toContain(`/s/${SESSION_ID}?st=`);
    // Wait for the mint + manage-refresh round-trip to settle (button re-enabled).
    await waitFor(() =>
      expect((screen.getByTestId('share-copy-link') as HTMLButtonElement).disabled).toBe(false),
    );
    expect(screen.getByTestId('share-copy-link').textContent).toContain('copied');

    // A repeated Copy for the identical mode+scope+TTL reuses the link (no re-mint).
    await fireEvent.click(screen.getByTestId('share-copy-link'));
    await waitFor(() => expect(clipboard.length).toBe(2));
    expect(client.mintShare).toHaveBeenCalledTimes(1);
  });

  // canonical-test: test_completed_session_offers_view_only
  it('test_completed_session_offers_view_only', async () => {
    const client = mockClient();
    render(() => (
      <ShareControl
        sessionId={SESSION_ID}
        sessionCompleted={true}
        policy={{ defaultScope: 'org_members', maxScope: 'anyone_with_link' }}
        client={client}
      />
    ));

    await fireEvent.click(screen.getByTestId('share-button'));

    // Only View is offered; suggest/drive are absent.
    expect(screen.getByTestId('share-mode-view')).toBeTruthy();
    expect(screen.queryByTestId('share-mode-suggest')).toBeNull();
    expect(screen.queryByTestId('share-mode-drive')).toBeNull();

    // The run-ended note is shown.
    const note = screen.getByTestId('share-run-ended-note');
    expect(note.textContent).toContain('run has ended');
  });

  // canonical-test: e2e_manage_panel_revoke_and_downgrade
  it('e2e_manage_panel_revoke_and_downgrade', async () => {
    const client = mockClient({
      shares: [grant({ id: 'grant-live', mode: 'view', scope: 'signed_in' })],
      participants: [rosterEntry({ participant_id: 'bob', display_name: 'Bob' })],
    });

    render(() => (
      <ShareControl
        sessionId={SESSION_ID}
        policy={{ defaultScope: 'org_members', maxScope: 'anyone_with_link' }}
        client={client}
      />
    ));

    await fireEvent.click(screen.getByTestId('share-button'));
    // Manage panel lists the seeded link + participant after the initial load.
    await fireEvent.click(screen.getByTestId('share-manage-toggle'));
    await waitFor(() => expect(screen.getByTestId('share-link-grant-live')).toBeTruthy());
    await waitFor(() => expect(screen.getByTestId('share-participant-bob')).toBeTruthy());

    // Revoke the link — the real revoke call fires and the link drops off the
    // active list.
    await fireEvent.click(screen.getByTestId('share-revoke-grant-live'));
    await waitFor(() => expect(client.revokeShare).toHaveBeenCalledWith(SESSION_ID, 'grant-live'));
    await waitFor(() => expect(screen.queryByTestId('share-link-grant-live')).toBeNull());

    // Downgrade the participant — the real downgrade call fires and the
    // Downgrade affordance disappears (they are now view-only / untrusted).
    await fireEvent.click(screen.getByTestId('share-downgrade-bob'));
    await waitFor(() =>
      expect(client.downgradeParticipant).toHaveBeenCalledWith(SESSION_ID, 'bob', {
        toMode: 'view',
      }),
    );
    await waitFor(() => expect(screen.queryByTestId('share-downgrade-bob')).toBeNull());
    // The participant is still on the roster (removed only by Remove).
    expect(screen.getByTestId('share-participant-bob')).toBeTruthy();

    // Remove the participant — the real remove call fires and they leave.
    await fireEvent.click(screen.getByTestId('share-remove-bob'));
    await waitFor(() => expect(client.removeParticipant).toHaveBeenCalledWith(SESSION_ID, 'bob'));
    await waitFor(() => expect(screen.queryByTestId('share-remove-bob')).toBeNull());
  });

  it('requires a first-time confirmation before minting an Anyone-with-the-link share', async () => {
    const client = mockClient();
    const clipboard: string[] = [];
    render(() => (
      <ShareControl
        sessionId={SESSION_ID}
        policy={{ defaultScope: 'org_members', maxScope: 'anyone_with_link' }}
        client={client}
        writeClipboard={async t => {
          clipboard.push(t);
        }}
      />
    ));

    await fireEvent.click(screen.getByTestId('share-button'));
    await fireEvent.input(screen.getByTestId('share-scope-select'), {
      target: { value: 'anyone_with_link' },
    });
    await fireEvent.click(screen.getByTestId('share-copy-link'));

    // No mint yet — the confirmation gate is shown first.
    expect(client.mintShare).not.toHaveBeenCalled();
    expect(screen.getByTestId('share-anyone-confirm')).toBeTruthy();

    await fireEvent.click(screen.getByTestId('share-anyone-continue'));
    await waitFor(() => expect(client.mintShare).toHaveBeenCalledTimes(1));
    expect(client.mintShare.mock.calls[0]![1].scope).toBe('anyone_with_link');
    await waitFor(() => expect(clipboard.length).toBe(1));
  });

  // canonical-test: test_share_menu_lists_session_and_branch_entries
  //
  // Session-Sharing M10: the Share menu offers "Share the session" and "Share the
  // code / branch" as two distinct entries. Each mints and copies independently:
  // the session entry mints a `/s/<id>` permalink via `POST /sessions/{id}/shares`;
  // the branch entry mints an `agent-harbor://fs/...` URL via `POST
  // /api/v1/agentharborfs/share`. The two links are different.
  it('test_share_menu_lists_session_and_branch_entries', async () => {
    const client = mockClient();
    const clipboard: string[] = [];
    const writeClipboard = vi.fn(async (text: string) => {
      clipboard.push(text);
    });

    render(() => (
      <ShareControl
        sessionId={SESSION_ID}
        policy={{ defaultScope: 'org_members', maxScope: 'anyone_with_link' }}
        client={client}
        branchShare={{ branchId: 'branch-xyz-123' }}
        writeClipboard={writeClipboard}
      />
    ));

    await fireEvent.click(screen.getByTestId('share-button'));

    // Both entries render as distinct, clearly-labelled actions.
    const sessionEntry = screen.getByTestId('share-target-session');
    const branchEntry = screen.getByTestId('share-target-branch');
    expect(sessionEntry.textContent).toContain('Share the session');
    expect(branchEntry.textContent).toContain('Share the code / branch');
    expect((branchEntry as HTMLButtonElement).disabled).toBe(false);

    // The session entry is selected by default and mints a session permalink.
    await fireEvent.click(screen.getByTestId('share-copy-link'));
    await waitFor(() => expect(client.mintShare).toHaveBeenCalledTimes(1));
    await waitFor(() => expect(clipboard.length).toBe(1));
    const sessionLink = clipboard[0]!;
    expect(sessionLink).toContain(`/s/${SESSION_ID}?st=`);
    // The branch endpoint was NOT hit by the session action.
    expect(client.createAgentHarborFsShare).not.toHaveBeenCalled();

    // Switch to the branch entry and mint the code/branch link independently.
    await fireEvent.click(branchEntry);
    await waitFor(() => expect(screen.getByTestId('share-branch-panel')).toBeTruthy());

    await fireEvent.click(screen.getByTestId('share-branch-copy-link'));
    await waitFor(() => expect(client.createAgentHarborFsShare).toHaveBeenCalledTimes(1));
    // It targets the branch identifier via the AgentHarborFS share endpoint.
    const branchRequest = client.createAgentHarborFsShare.mock.calls[0]![0];
    expect(branchRequest.identifier).toBe('branch-xyz-123');
    expect(branchRequest.scope).toBe('branch');

    await waitFor(() => expect(clipboard.length).toBe(2));
    const branchLink = clipboard[1]!;
    expect(branchLink).toContain('agent-harbor://fs/branch/branch-xyz-123');

    // The two entries produced two DISTINCT links.
    expect(branchLink).not.toBe(sessionLink);

    // The session mint was not re-triggered by the branch action.
    expect(client.mintShare).toHaveBeenCalledTimes(1);
  });

  it('disables the branch entry when the session exposes no AgentHarborFS branch or snapshot', async () => {
    const client = mockClient();
    render(() => (
      <ShareControl
        sessionId={SESSION_ID}
        policy={{ defaultScope: 'org_members', maxScope: 'anyone_with_link' }}
        client={client}
      />
    ));

    await fireEvent.click(screen.getByTestId('share-button'));
    const branchEntry = screen.getByTestId('share-target-branch');
    expect((branchEntry as HTMLButtonElement).disabled).toBe(true);
  });

  // ===========================================================================
  // WS9: server-driven sharing-scope policy from the capabilities endpoint.
  //
  // The Share menu sources its scope ceiling/pre-selection from the platform
  // capabilities `sharing` object (mirroring `sharing.default-scope` /
  // `max-scope`) rather than an app-supplied default. These verify the mapping
  // helper and that the rendered scope options reflect the mapped policy.
  // ===========================================================================

  // canonical-test: test_share_menu_consumes_server_sharing_policy
  it('test_share_menu_consumes_server_sharing_policy', async () => {
    // A server that permits "Anyone with the link" as the ceiling.
    const policy = sharingPolicyFromCapabilities({
      defaultScope: 'org_members',
      maxScope: 'anyone_with_link',
    });
    expect(policy).toEqual({ defaultScope: 'org_members', maxScope: 'anyone_with_link' });

    const client = mockClient();
    render(() => <ShareControl sessionId={SESSION_ID} policy={policy} client={client} />);
    await fireEvent.click(screen.getByTestId('share-button'));

    const select = screen.getByTestId('share-scope-select') as HTMLSelectElement;
    const values = Array.from(select.options).map(o => o.value);
    // The ceiling opened up all three scopes, including the broadest.
    expect(values).toEqual(['org_members', 'signed_in', 'anyone_with_link']);
  });

  // canonical-test: test_share_menu_capped_by_default_policy
  it('test_share_menu_capped_by_default_policy', async () => {
    // The conservative server default caps the menu at org members.
    const policy = sharingPolicyFromCapabilities({
      defaultScope: 'org_members',
      maxScope: 'org_members',
    });
    expect(policy).toEqual({ defaultScope: 'org_members', maxScope: 'org_members' });

    const client = mockClient();
    render(() => <ShareControl sessionId={SESSION_ID} policy={policy} client={client} />);
    await fireEvent.click(screen.getByTestId('share-button'));

    const select = screen.getByTestId('share-scope-select') as HTMLSelectElement;
    const values = Array.from(select.options).map(o => o.value);
    expect(values).toEqual(['org_members']);
    expect(values).not.toContain('anyone_with_link');
  });

  // canonical-test: test_sharing_policy_falls_back_when_capabilities_missing
  it('test_sharing_policy_falls_back_when_capabilities_missing', () => {
    // No capabilities object at all (older/local deployment, or failed fetch).
    expect(sharingPolicyFromCapabilities(undefined)).toEqual(DEFAULT_POLICY);
    // A malformed/unrecognized scope also falls back rather than crashing.
    expect(
      sharingPolicyFromCapabilities({ defaultScope: 'bogus', maxScope: 'anyone_with_link' }),
    ).toEqual(DEFAULT_POLICY);
    // The fallback is the conservative org-members cap.
    expect(DEFAULT_POLICY).toEqual({ defaultScope: 'org_members', maxScope: 'org_members' });
  });
});
