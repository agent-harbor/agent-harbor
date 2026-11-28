// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Session directory tests (specs/WebUI-Terminal-Links.md TLINK-AREQ2): a
 * session id or name links only when the hub's session list holds it, under
 * the prefix rules of specs/CLI/session.md § "Session id prefixes".
 *
 * The directory is pure; its entries are the shape `GET /api/v1/sessions`
 * returns (id, `description`, `workspace.host`), so nothing is mocked.
 */

import { describe, expect, it } from 'vitest';

import {
  SessionLinkDirectory,
  sameSessionHandle,
  type SessionDirectoryEntry,
} from './session-link-directory';

const MANAGER = '6c1e2a4f-0000-4000-8000-000000000001';
const WEBUI_TERM = '1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7a8b';
const REVIEWER = `${WEBUI_TERM}.corner-cases`;
const LOOKALIKE = '1b2c3d4f-0000-4000-8000-000000000002';
const SAME_PREFIX_A = 'abcdef01-1111-4000-8000-000000000003';
const SAME_PREFIX_B = 'abcdef01-2222-4000-8000-000000000004';
const PLAIN_NAMED = '9f9f9f9f-0000-4000-8000-000000000005';
const DUP_1 = '7a7a7a7a-0000-4000-8000-000000000006';
const DUP_2 = '7b7b7b7b-0000-4000-8000-000000000007';
const REPO_NAMED = '5c5c5c5c-0000-4000-8000-000000000008';
const SENTENCE_NAMED = '4d4d4d4d-0000-4000-8000-000000000009';

const ENTRIES: SessionDirectoryEntry[] = [
  { id: MANAGER, label: 'ai:ahlite-default@agent-upgrades', host: 'nixos-ci-bare-001' },
  { id: WEBUI_TERM, label: 'webui-term@agent-upgrades', host: 'nixos-ci-bare-003' },
  { id: REVIEWER },
  { id: LOOKALIKE },
  { id: SAME_PREFIX_A },
  { id: SAME_PREFIX_B },
  { id: PLAIN_NAMED, label: 'review', host: 'build-03' },
  { id: DUP_1, label: 'shared-name' },
  { id: DUP_2, label: 'shared-name' },
  { id: REPO_NAMED, label: 'agent-harbor', host: 'build-03' },
  { id: SENTENCE_NAMED, label: 'Fix the login bug' },
];

const directory = new SessionLinkDirectory(ENTRIES);

describe('TLINK-AREQ2: session ids', () => {
  it('tlink_areq2_directory_links_only_known_sessions', () => {
    // A full id the list holds, in any case.
    expect(directory.resolveId(WEBUI_TERM)).toEqual({ kind: 'match', id: WEBUI_TERM });
    expect(directory.resolveId(WEBUI_TERM.toUpperCase())).toEqual({
      kind: 'match',
      id: WEBUI_TERM,
    });
    // A unique short id, as `ah session list` prints it.
    expect(directory.resolveId('6c1e2a4f')).toEqual({ kind: 'match', id: MANAGER });
    // A short id is a prefix of the parent, so it prefers the top-level
    // session over its own children.
    expect(directory.resolveId('1b2c3d4e')).toEqual({ kind: 'match', id: WEBUI_TERM });
    // `.` matches segment-wise: head as a parent prefix, rest as a suffix prefix.
    expect(directory.resolveId('1b2c3d4e.corner')).toEqual({ kind: 'match', id: REVIEWER });
    expect(directory.resolveId(REVIEWER)).toEqual({ kind: 'match', id: REVIEWER });
    // Ambiguous prefixes and unknown ids are not links.
    expect(directory.resolveId('abcdef01')).toEqual({ kind: 'ambiguous' });
    expect(directory.resolveId('deadbeef')).toEqual({ kind: 'none' });
    // The terminal asks for 8 characters; the CLI's 4 is too few for text
    // that was not typed as an id.
    expect(directory.resolveId('1b2c3d4')).toEqual({ kind: 'none' });
  });

  it('tlink_areq2_full_uuid_outside_the_list_is_asked_of_the_hub', () => {
    expect(directory.resolveId('00000000-1111-4222-8333-444444444444')).toEqual({
      kind: 'ask-hub',
      id: '00000000-1111-4222-8333-444444444444',
    });
  });

  it('tlink_areq2_the_viewed_session_is_not_linked_to_itself', () => {
    expect(directory.resolveId('1b2c3d4e', { excludeId: WEBUI_TERM })).toEqual({ kind: 'none' });
    expect(
      directory.findNames('ping webui-term@agent-upgrades', { excludeId: WEBUI_TERM }),
    ).toEqual([]);
  });
});

describe('TLINK-AREQ2: session names', () => {
  it('tlink_areq2_names_in_three_spellings', () => {
    const line =
      'tell nixos-ci-bare-003:webui-term@agent-upgrades, or @webui-term@agent-upgrades, or webui-term@agent-upgrades.';
    const found = directory.findNames(line);
    expect(found.map(match => [line.slice(match.start, match.end), match.id])).toEqual([
      ['nixos-ci-bare-003:webui-term@agent-upgrades', WEBUI_TERM],
      ['@webui-term@agent-upgrades', WEBUI_TERM],
      ['webui-term@agent-upgrades', WEBUI_TERM],
    ]);
    expect(found[0]?.label).toBe('webui-term@agent-upgrades');
  });

  it('tlink_areq2_a_letters_only_label_needs_at_or_host', () => {
    const line = 'please review this; then ask @review or build-03:review';
    expect(directory.findNames(line).map(match => line.slice(match.start, match.end))).toEqual([
      '@review',
      'build-03:review',
    ]);
  });

  it('tlink_areq2_names_are_bounded_and_case_sensitive', () => {
    expect(directory.findNames('xwebui-term@agent-upgrades')).toEqual([]);
    expect(directory.findNames('webui-term@agent-upgrades-2')).toEqual([]);
    expect(directory.findNames('WEBUI-TERM@agent-upgrades')).toEqual([]);
  });

  it('tlink_areq2_a_label_without_the_fleet_shape_never_links_bare', () => {
    // Repository names, paths, URLs and prose stay theirs.
    for (const line of [
      'see https://github.com/agent-harbor/agent-harbor/pull/12',
      'cd ~/ah/agent-harbor/webui',
      'the agent-harbor repo',
      'please Fix the login bug today',
    ]) {
      expect(directory.findNames(line), line).toEqual([]);
    }
    // The spellings that address a session still do.
    const line = 'ask @agent-harbor or build-03:agent-harbor';
    expect(directory.findNames(line).map(match => line.slice(match.start, match.end))).toEqual([
      '@agent-harbor',
      'build-03:agent-harbor',
    ]);
    // A fleet label inside a path is part of the path.
    expect(directory.findNames('cat /logs/webui-term@agent-upgrades/out')).toEqual([]);
  });

  it('tlink_areq2_a_label_two_sessions_share_is_not_a_link', () => {
    expect(directory.findNames('see shared-name now')).toEqual([]);
  });
});

describe('TLINK-AREQ9: session handles', () => {
  const IDENTITY = '2e2e2e2e-0000-4000-8000-00000000000a';
  const LAUNCH = '3f3f3f3f-0000-4000-8000-00000000000b';
  const TWIN_1 = '4a4a4a4a-0000-4000-8000-00000000000c';
  const TWIN_2 = '4b4b4b4b-0000-4000-8000-00000000000d';
  const NO_HANDLE = '5e5e5e5e-0000-4000-8000-00000000000e';
  const handles = new SessionLinkDirectory([
    // The description is free text; the handle is the window slug.
    {
      id: IDENTITY,
      label: 'Hub session identity',
      host: 'nixos-ci-bare-002',
      handle: 'nixos-ci-bare-002:hub-session-identity@agent-upgrades',
    },
    { id: LAUNCH, handle: 'nixos-ci-bare-003:hub-launch' },
    { id: TWIN_1, handle: 'nixos-ci-bare-004:twin' },
    { id: TWIN_2, handle: 'nixos-ci-bare-004:twin' },
    // An older session with no handle: host:description is its spelling.
    { id: NO_HANDLE, label: 'webui-qa@agent-upgrades', host: 'nixos-ci-bare-005' },
  ]);

  it('tlink_areq9_directory_resolves_handles', () => {
    expect(handles.resolveHandle('nixos-ci-bare-002:hub-session-identity@agent-upgrades')).toEqual({
      kind: 'match',
      id: IDENTITY,
    });
    // The host is compared case-insensitively, the name exactly.
    expect(handles.resolveHandle('NIXOS-CI-BARE-003:hub-launch')).toEqual({
      kind: 'match',
      id: LAUNCH,
    });
    expect(handles.resolveHandle('nixos-ci-bare-003:Hub-Launch')).toEqual({
      kind: 'ask-hub',
      handle: 'nixos-ci-bare-003:Hub-Launch',
    });
    // The fallback for a session with no handle.
    expect(handles.resolveHandle('nixos-ci-bare-005:webui-qa@agent-upgrades')).toEqual({
      kind: 'match',
      id: NO_HANDLE,
    });
    // A handle two sessions claim links neither.
    expect(handles.resolveHandle('nixos-ci-bare-004:twin')).toEqual({ kind: 'ambiguous' });
    // A known host, an unknown name: a session started since the list was read.
    expect(handles.resolveHandle('nixos-ci-bare-002:new-worker@agent-upgrades')).toEqual({
      kind: 'ask-hub',
      handle: 'nixos-ci-bare-002:new-worker@agent-upgrades',
    });
    // A host the list does not name is never asked about.
    expect(handles.resolveHandle('host:window')).toEqual({ kind: 'none' });
    expect(handles.resolveHandle('status:proposed')).toEqual({ kind: 'none' });
    // The viewed session is not linked to itself, nor asked about.
    expect(handles.resolveHandle('nixos-ci-bare-003:hub-launch', { excludeId: LAUNCH })).toEqual({
      kind: 'none',
    });
  });

  it('tlink_areq9_a_handle_name_is_a_session_name', () => {
    // Session-Handles.md SH-AREQ7: `@<name>`, or a bare name holding `@`,
    // names the session that holds the handle; a bare name without `@` is a
    // word, and a name two sessions hold names neither.
    const line =
      'ping @hub-launch and hub-session-identity@agent-upgrades; not hub-launch, not @twin';
    expect(
      handles.findNames(line).map(match => [line.slice(match.start, match.end), match.id]),
    ).toEqual([
      ['@hub-launch', LAUNCH],
      ['hub-session-identity@agent-upgrades', IDENTITY],
    ]);
    expect(handles.findNames('@hub-launch', { excludeId: LAUNCH })).toEqual([]);
    // An older session of the same tmux window is described by the window's
    // name; the session holding the handle is the one the name reaches.
    const OLDER = '6f6f6f6f-0000-4000-8000-00000000000f';
    const window = new SessionLinkDirectory([
      { id: OLDER, label: 'hub-launch@agent-upgrades', host: 'nixos-ci-bare-003' },
      {
        id: LAUNCH,
        label: 'hub-launch@agent-upgrades',
        handle: 'nixos-ci-bare-003:hub-launch@agent-upgrades',
      },
    ]);
    expect(window.findNames('ask hub-launch@agent-upgrades').map(match => match.id)).toEqual([
      LAUNCH,
    ]);
  });

  it('tlink_areq9_a_superseded_handle_reaches_its_holder', () => {
    // The window's previous session keeps the handle, superseded
    // (Session-Handles.md SH-AREQ5); the session that holds it now is viewed.
    const PREVIOUS = '6e6e6e6e-0000-4000-8000-000000000010';
    const H = 'nixos-ci-bare-003:hub-launch@agent-upgrades';
    const previous = {
      id: PREVIOUS,
      label: 'hub-launch@agent-upgrades',
      host: 'nixos-ci-bare-003',
      handle: H,
      handleSuperseded: true,
    };
    const relaunched = new SessionLinkDirectory([previous, { id: LAUNCH, handle: H }]);
    expect(relaunched.resolveHandle(H)).toEqual({ kind: 'match', id: LAUNCH });
    expect(relaunched.resolveHandle(H, { excludeId: LAUNCH })).toEqual({ kind: 'none' });
    expect(relaunched.findNames(`I am ${H}`, { excludeId: LAUNCH })).toEqual([]);
    // Listed before the holder is: the hub is asked, the previous session is
    // not taken for it by its description.
    const stale = new SessionLinkDirectory([previous]);
    expect(stale.resolveHandle(H)).toEqual({ kind: 'ask-hub', handle: H });
    // A held handle's spelling is never a session's `<host>:<description>`.
    const legacy = new SessionLinkDirectory([
      { id: PREVIOUS, label: 'hub-launch@agent-upgrades', host: 'nixos-ci-bare-003' },
      { id: LAUNCH, handle: H },
    ]);
    expect(legacy.findNames(H, { excludeId: LAUNCH })).toEqual([]);
  });

  it('tlink_areq9_a_letters_only_handle_name_is_not_written_short', () => {
    const words = new SessionLinkDirectory([
      { id: LAUNCH, handle: 'nixos-ci-bare-003:main' },
      { id: IDENTITY, handle: 'nixos-ci-bare-003:test' },
    ]);
    expect(words.findNames('git rebase @main; @test it; (@main)')).toEqual([]);
    expect(words.resolveHandle('nixos-ci-bare-003:main')).toEqual({ kind: 'match', id: LAUNCH });
  });

  it('tlink_areq9_the_description_does_not_stand_in_for_a_handle', () => {
    // A session with a handle is not reached through host:description.
    expect(handles.resolveHandle('nixos-ci-bare-002:Hub session identity')).toEqual({
      kind: 'ask-hub',
      handle: 'nixos-ci-bare-002:Hub session identity',
    });
    expect(handles.findNames('ask nixos-ci-bare-002:Hub session identity')).toEqual([]);
  });

  it('tlink_areq9_handles_compare_host_case_insensitively', () => {
    expect(sameSessionHandle('Nixos-CI-Bare-003:hub-launch', 'nixos-ci-bare-003:hub-launch')).toBe(
      true,
    );
    expect(sameSessionHandle('nixos-ci-bare-003:Hub-launch', 'nixos-ci-bare-003:hub-launch')).toBe(
      false,
    );
    expect(sameSessionHandle('nixos-ci-bare-003', 'nixos-ci-bare-003')).toBe(false);
  });
});
