/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Resolution and provider tests for the WebUI terminal links
 * (specs/WebUI-Terminal-Links.md TLINK-AREQ2, TLINK-AREQ3, TLINK-AREQ7).
 *
 * Mocks, and why: the resolver's network dependencies (`resolve-path`, file
 * metadata, `GET /sessions/{id}`, the session list) are injected functions
 * that record their calls. What is under test is the order in which they are
 * asked, what is cached and what a click acts on, which needs exact control
 * over each answer and a count of requests; the endpoints themselves are
 * covered by the Rust tests (`resolve_path_endpoint.rs`) and the real-daemon
 * Playwright test. The terminal buffer is the shared xterm.js buffer model
 * (`webui-shared/lib/__fixtures__/model-terminal-buffer.ts`), since jsdom has
 * no xterm.js renderer.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import { modelBuffer } from '@agent-harbor/webui-shared/lib/__fixtures__/model-terminal-buffer';
import type { LinkTarget } from '@agent-harbor/webui-shared/lib/hit-test';
import { SessionLinkDirectory } from '@agent-harbor/webui-shared/lib/session-link-directory';

import {
  TerminalLinkResolver,
  describeTerminalLink,
  FAILURE_RETRY_MS,
  MAX_CONCURRENT_REQUESTS,
  MAX_HANDLE_LOOKUPS_PER_ROW,
  MAX_PATHS_PER_ROW,
  HANDLE_ANSWER_TTL_MS,
  NEGATIVE_ANSWER_TTL_MS,
  REQUEST_TIMEOUT_MS,
  type TerminalLinkResolverDeps,
} from '../terminal-smart-links';

const VIEWED = '0f5c77d1-0000-4000-8000-00000000000a';
const OTHER = '6c1e2a4f-0000-4000-8000-00000000000b';
const UNLISTED = '9e9e9e9e-0000-4000-8000-00000000000c';

interface Calls {
  resolvePath: Array<{
    sessionId: string;
    token: string;
    line?: number;
    col?: number;
    atSnapshot?: string;
  }>;
  fileExists: string[];
  lookupSession: string[];
  refreshDirectory: number;
}

function harness(overrides: Partial<TerminalLinkResolverDeps> = {}, clock = { now: 0 }) {
  const calls: Calls = { resolvePath: [], fileExists: [], lookupSession: [], refreshDirectory: 0 };
  let directory: SessionLinkDirectory | undefined = new SessionLinkDirectory([
    { id: VIEWED, label: 'viewed@agent-upgrades' },
    { id: OTHER, label: 'webui-term@agent-upgrades', host: 'nixos-ci-bare-003' },
  ]);
  const workspace = new Map<string, LinkTarget[]>([
    ['src/lib.rs', [{ path: 'src/lib.rs', exists: true }]],
    [
      'lib.rs',
      [
        { path: 'src/lib.rs', exists: true },
        { path: 'tests/lib.rs', exists: true },
      ],
    ],
    ['docs', [{ path: 'docs', exists: true, isDir: true }]],
    ['gone.rs', [{ path: 'gone.rs', exists: false }]],
  ]);
  const deps: TerminalLinkResolverDeps = {
    viewedSessionId: () => VIEWED,
    canResolvePaths: () => true,
    snapshotId: () => undefined,
    directory: () => directory,
    refreshDirectory: async () => {
      calls.refreshDirectory += 1;
      // The directory the test set, through an override too.
      return deps.directory();
    },
    lookupSession: async id => {
      calls.lookupSession.push(id);
      return id === UNLISTED ? { id } : null;
    },
    resolvePath: async (sessionId, request) => {
      calls.resolvePath.push({ sessionId, ...request });
      return (workspace.get(request.token) ?? []).map(target => ({
        ...target,
        ...(request.line !== undefined ? { line: request.line } : {}),
        ...(request.col !== undefined ? { col: request.col } : {}),
      }));
    },
    fileExists: async (_sessionId, path) => {
      calls.fileExists.push(path);
      return path === 'src/lib.rs';
    },
    ...overrides,
  };
  return {
    calls,
    deps,
    resolver: new TerminalLinkResolver(deps, { now: () => clock.now }),
    setDirectory(next: SessionLinkDirectory | undefined) {
      directory = next;
    },
  };
}

/** `text → action` for the links of buffer row `y` of a one-line buffer. */
async function linksOf(resolver: TerminalLinkResolver, text: string, cols = 120) {
  const links = await resolver.linksForRow(modelBuffer([{ text, cols }]), 0);
  return links.map(link => [link.text, link.action] as const);
}

afterEach(() => {
  vi.useRealTimers();
});

describe('TLINK-AREQ2: path resolution', () => {
  it('tlink_areq2_path_resolution_order_and_cache', async () => {
    const { resolver, calls } = harness();
    expect(
      await linksOf(resolver, '⏺ Read(src/lib.rs:12:3) and docs/ and gone.rs and nope.rs'),
    ).toEqual([
      [
        'src/lib.rs:12:3',
        { kind: 'file', targets: [{ path: 'src/lib.rs', exists: true, line: 12, col: 3 }] },
      ],
    ]);
    // One request per distinct token, and none again for the same line.
    expect(calls.resolvePath.map(call => call.token)).toEqual(['src/lib.rs', 'gone.rs', 'nope.rs']);
    await linksOf(resolver, '⏺ Read(src/lib.rs:12:3) and docs/ and gone.rs and nope.rs');
    expect(calls.resolvePath).toHaveLength(3);
    // The request carries the session, the location and no snapshot.
    expect(calls.resolvePath[0]).toEqual({
      sessionId: VIEWED,
      token: 'src/lib.rs',
      line: 12,
      col: 3,
    });
    expect(calls.fileExists).toEqual([]);
  });

  it('tlink_areq2_ambiguous_path_keeps_every_candidate', async () => {
    const { resolver } = harness();
    const [link] = await resolver.linksForRow(modelBuffer([{ text: 'see lib.rs', cols: 40 }]), 0);
    expect(link?.action).toEqual({
      kind: 'file',
      targets: [
        { path: 'src/lib.rs', exists: true },
        { path: 'tests/lib.rs', exists: true },
      ],
    });
    expect(describeTerminalLink(link!)).toBe('2 files match lib.rs: click to choose');
  });

  it('tlink_areq2_withheld_workspace_checks_relative_paths_by_metadata', async () => {
    const { resolver, calls } = harness({ canResolvePaths: () => false });
    expect(
      await linksOf(resolver, 'src/lib.rs ./src/lib.rs /abs/src/lib.rs ../up/x.rs lib.rs'),
    ).toEqual([
      ['src/lib.rs', { kind: 'file', targets: [{ path: 'src/lib.rs', exists: true }] }],
      ['./src/lib.rs', { kind: 'file', targets: [{ path: 'src/lib.rs', exists: true }] }],
    ]);
    expect(calls.resolvePath).toEqual([]);
    // Absolute and `..` tokens are never asked; `./x` is asked as `x` once.
    expect(calls.fileExists).toEqual(['src/lib.rs', 'lib.rs']);
  });

  it('tlink_areq2_a_failed_resolve_path_falls_back_without_a_retry_storm', async () => {
    const clock = { now: 0 };
    let fail = true;
    const { resolver, calls } = harness(
      {
        resolvePath: async (sessionId, request) => {
          calls.resolvePath.push({ sessionId, ...request });
          if (fail) throw new Error('503 executor_unavailable');
          return [{ path: 'src/lib.rs', exists: true }];
        },
      },
      clock,
    );
    // The metadata check answers when resolve-path fails.
    expect((await linksOf(resolver, 'src/lib.rs')).map(([text]) => text)).toEqual(['src/lib.rs']);
    expect(calls.fileExists).toEqual(['src/lib.rs']);
    // Redraws ask again and again: no request is repeated.
    for (let redraw = 0; redraw < 10; redraw += 1) await linksOf(resolver, 'src/lib.rs');
    expect(calls.resolvePath).toHaveLength(1);

    // A token only resolve-path can answer: its failure is held back, then asked again.
    await linksOf(resolver, 'see /abs/x.rs');
    await linksOf(resolver, 'see /abs/x.rs');
    expect(calls.resolvePath.filter(call => call.token === '/abs/x.rs')).toHaveLength(1);
    fail = false;
    clock.now = FAILURE_RETRY_MS;
    await linksOf(resolver, 'see /abs/x.rs');
    expect(calls.resolvePath.filter(call => call.token === '/abs/x.rs')).toHaveLength(2);
  });

  it('tlink_areq2_answers_that_name_nothing_expire', async () => {
    const clock = { now: 0 };
    const { resolver, calls } = harness({}, clock);
    await linksOf(resolver, 'Creating new.rs');
    await linksOf(resolver, 'Creating new.rs');
    expect(calls.resolvePath).toHaveLength(1);
    clock.now = NEGATIVE_ANSWER_TTL_MS;
    await linksOf(resolver, 'Creating new.rs');
    expect(calls.resolvePath).toHaveLength(2);
  });

  it('tlink_areq2_a_hung_request_times_out_and_does_not_hide_the_row', async () => {
    vi.useFakeTimers();
    const { resolver } = harness({
      // The server never answers.
      resolvePath: () => new Promise<LinkTarget[]>(() => undefined),
    });
    const pending = linksOf(resolver, 'https://example.com/a and hung.rs');
    await vi.advanceTimersByTimeAsync(REQUEST_TIMEOUT_MS);
    expect((await pending).map(([text]) => text)).toEqual(['https://example.com/a']);
  });

  it('tlink_areq2_requests_are_capped_per_row_and_in_flight', async () => {
    let active = 0;
    let peak = 0;
    const { resolver, calls } = harness({
      resolvePath: async (sessionId, request) => {
        calls.resolvePath.push({ sessionId, ...request });
        active += 1;
        peak = Math.max(peak, active);
        await new Promise(resolve => setTimeout(resolve, 5));
        active -= 1;
        return [];
      },
    });
    const row = Array.from({ length: 20 }, (_, index) => `f${index}.rs`).join(' ');
    await linksOf(resolver, row, 200);
    expect(calls.resolvePath).toHaveLength(MAX_PATHS_PER_ROW);
    expect(peak).toBeLessThanOrEqual(MAX_CONCURRENT_REQUESTS);
  });

  it('tlink_areq2_a_reply_for_a_redrawn_row_is_dropped', async () => {
    let text = 'see src/lib.rs';
    const buffer = {
      get length() {
        return 1;
      },
      getLine: (y: number) => modelBuffer([{ text, cols: 40 }]).getLine(y),
    };
    const { resolver } = harness({
      resolvePath: async () => {
        text = 'something else entirely';
        return [{ path: 'src/lib.rs', exists: true }];
      },
    });
    expect(await resolver.linksForRow(buffer, 0)).toEqual([]);
  });

  it('tlink_areq2_path_answers_are_keyed_by_snapshot', async () => {
    const viewed: { snapshot?: string } = {};
    const { resolver, calls } = harness({ snapshotId: () => viewed.snapshot });
    await linksOf(resolver, 'src/lib.rs');
    viewed.snapshot = 'snap-1';
    await linksOf(resolver, 'src/lib.rs');
    expect(calls.resolvePath.map(call => call.atSnapshot)).toEqual([undefined, 'snap-1']);
  });

  it('tlink_areq2_concurrent_rows_share_one_request', async () => {
    const { resolver, calls } = harness();
    const buffer = modelBuffer([
      { text: 'a src/lib.rs', cols: 40 },
      { text: 'b src/lib.rs', cols: 40 },
    ]);
    await Promise.all([resolver.linksForRow(buffer, 0), resolver.linksForRow(buffer, 1)]);
    expect(calls.resolvePath).toHaveLength(1);
  });
});

describe('TLINK-AREQ2: sessions and URLs', () => {
  it('tlink_areq2_session_ids_and_names_resolve_against_the_directory', async () => {
    const { resolver } = harness();
    expect(
      await linksOf(
        resolver,
        'ah session attach 6c1e2a4f; tell nixos-ci-bare-003:webui-term@agent-upgrades; me 0f5c77d1',
      ),
    ).toEqual([
      ['6c1e2a4f', { kind: 'session', sessionId: OTHER, label: 'webui-term@agent-upgrades' }],
      [
        'nixos-ci-bare-003:webui-term@agent-upgrades',
        { kind: 'session', sessionId: OTHER, label: 'webui-term@agent-upgrades' },
      ],
    ]);
  });

  it('tlink_areq2_full_uuid_asks_the_hub', async () => {
    const { resolver, calls } = harness();
    const unknown = '11111111-2222-4333-8444-555555555555';
    expect(await linksOf(resolver, `${UNLISTED} and ${unknown}`)).toEqual([
      [UNLISTED, { kind: 'session', sessionId: UNLISTED }],
    ]);
    await linksOf(resolver, `${UNLISTED} and ${unknown}`);
    // Each full id is asked once; the hub's "no" is an answer too.
    expect(calls.lookupSession).toEqual([UNLISTED, unknown]);
  });

  it('tlink_areq2_a_miss_refreshes_the_directory', async () => {
    const { resolver, calls, setDirectory } = harness();
    setDirectory(undefined);
    // Nothing loaded yet: the first session token asks for the directory.
    expect(await linksOf(resolver, 'see 6c1e2a4f')).toEqual([]);
    expect(calls.refreshDirectory).toBe(1);
    setDirectory(new SessionLinkDirectory([{ id: OTHER }]));
    expect((await linksOf(resolver, 'see 6c1e2a4f')).map(([text]) => text)).toEqual(['6c1e2a4f']);
  });

  it('tlink_areq3_urls_link_without_a_request', async () => {
    const { resolver, calls } = harness();
    expect(
      await linksOf(resolver, 'PR: https://github.com/agent-harbor/agent-harbor/pull/7.'),
    ).toEqual([
      [
        'https://github.com/agent-harbor/agent-harbor/pull/7',
        { kind: 'url', url: 'https://github.com/agent-harbor/agent-harbor/pull/7' },
      ],
    ]);
    expect(calls.resolvePath).toEqual([]);
  });
});

describe('TLINK-AREQ7: ranges and the buffer', () => {
  it('tlink_areq7_wrapped_path_is_one_link_on_both_rows', async () => {
    const { resolver } = harness({
      resolvePath: async (_s, request) => [{ path: request.token, exists: true }],
    });
    const path = 'crates/ah-recorder/src/link_resolver.rs';
    const buffer = modelBuffer([{ text: `⏺ Read(${path})`, cols: 30 }]);
    for (const row of [0, 1]) {
      const links = await resolver.linksForRow(buffer, row);
      expect(links.map(link => [link.text, link.range])).toEqual([
        [path, { start: { x: 8, y: 1 }, end: { x: 16, y: 2 } }],
      ]);
    }
  });

  it('tlink_areq7_provider_reads_the_active_buffer', async () => {
    // The resolver is given whatever buffer is active when xterm asks: the
    // alternate screen's rows are read like the main screen's.
    const { resolver } = harness();
    const main = modelBuffer([{ text: 'main 6c1e2a4f', cols: 40 }]);
    const alternate = modelBuffer([{ text: 'alt https://example.com/a', cols: 40 }]);
    expect((await resolver.linksForRow(main, 0)).map(link => link.text)).toEqual(['6c1e2a4f']);
    expect((await resolver.linksForRow(alternate, 0)).map(link => link.text)).toEqual([
      'https://example.com/a',
    ]);
  });

  it('tlink_areq2_occupied_ranges_win_over_smart_links', async () => {
    // An executor link span (FM4) already covers the path: no smart link,
    // and no request for it.
    const { resolver, calls } = harness();
    const links = await resolver.linksForRow(modelBuffer([{ text: 'x src/lib.rs', cols: 40 }]), 0, [
      { start: { x: 3, y: 1 }, end: { x: 12, y: 1 } },
    ]);
    expect(links).toEqual([]);
    expect(calls.resolvePath).toEqual([]);
  });
});

describe('TLINK-AREQ4: what a link says it does', () => {
  it('tlink_areq4_descriptions', () => {
    const range = { start: { x: 1, y: 1 }, end: { x: 1, y: 1 } };
    expect(
      describeTerminalLink({
        range,
        text: 'src/lib.rs:12',
        action: { kind: 'file', targets: [{ path: 'src/lib.rs', line: 12 }] },
      }),
    ).toBe('Open src/lib.rs:12 in the sidebar');
    expect(
      describeTerminalLink({
        range,
        text: '6c1e2a4f',
        action: { kind: 'session', sessionId: OTHER, label: 'webui-term@agent-upgrades' },
      }),
    ).toBe('Switch to session webui-term@agent-upgrades (6c1e2a4f)');
    expect(
      describeTerminalLink({
        range,
        text: '6c1e2a4f',
        action: { kind: 'session', sessionId: OTHER },
      }),
    ).toBe('Switch to session 6c1e2a4f');
    expect(
      describeTerminalLink({
        range,
        text: 'https://x.dev',
        action: { kind: 'url', url: 'https://x.dev' },
      }),
    ).toBe('Open https://x.dev in a new tab');
  });
});

describe('TLINK-AREQ9: session handles', () => {
  const IDENTITY = '2e2e2e2e-0000-4000-8000-00000000000d';
  const STARTED_LATER = '3f3f3f3f-0000-4000-8000-00000000000e';
  const IMPOSTOR = '4a4a4a4a-0000-4000-8000-00000000000f';
  const handleDirectory = () =>
    new SessionLinkDirectory([
      { id: VIEWED, handle: 'nixos-ci-bare-002:viewed@agent-upgrades' },
      {
        id: IDENTITY,
        label: 'Hub session identity',
        handle: 'nixos-ci-bare-002:hub-session-identity@agent-upgrades',
      },
      { id: OTHER, label: 'webui-term@agent-upgrades', host: 'nixos-ci-bare-003' },
    ]);
  const hubHandles = new Map<string, { id: string; handle?: string } | null>([
    ['nixos-ci-bare-003:hub-launch', { id: STARTED_LATER, handle: 'nixos-ci-bare-003:hub-launch' }],
    // A hub answer for another handle never links this token.
    ['nixos-ci-bare-003:mislabeled', { id: IMPOSTOR, handle: 'nixos-ci-bare-003:other' }],
  ]);

  function handleHarness() {
    const h = harness({
      directory: () => handleDirectory(),
      lookupSession: async id => {
        h.calls.lookupSession.push(id);
        return hubHandles.get(id) ?? null;
      },
    });
    return h;
  }

  it('tlink_areq9_handle_links_switch_sessions', async () => {
    const { resolver, calls } = handleHarness();
    expect(
      await linksOf(
        resolver,
        '⏺ Sent the proposal to nixos-ci-bare-002:hub-session-identity@agent-upgrades.',
      ),
    ).toEqual([
      [
        'nixos-ci-bare-002:hub-session-identity@agent-upgrades',
        {
          kind: 'session',
          sessionId: IDENTITY,
          label: 'nixos-ci-bare-002:hub-session-identity@agent-upgrades',
        },
      ],
    ]);
    // The host:description spelling of a session with no handle, any host case.
    expect(await linksOf(resolver, 'ask NIXOS-CI-BARE-003:webui-term@agent-upgrades')).toEqual([
      [
        'NIXOS-CI-BARE-003:webui-term@agent-upgrades',
        { kind: 'session', sessionId: OTHER, label: 'webui-term@agent-upgrades' },
      ],
    ]);
    // Listed handles need no request; the viewed session does not link.
    expect(await linksOf(resolver, 'me: nixos-ci-bare-002:viewed@agent-upgrades')).toEqual([]);
    expect(calls.lookupSession).toEqual([]);
  });

  it('tlink_areq9_an_unlisted_handle_on_a_known_host_asks_the_hub', async () => {
    const { resolver, calls } = handleHarness();
    const line =
      'e.g. nixos-ci-bare-003:hub-launch, nixos-ci-bare-003:gone, nixos-ci-bare-003:mislabeled';
    expect(await linksOf(resolver, line)).toEqual([
      [
        'nixos-ci-bare-003:hub-launch',
        { kind: 'session', sessionId: STARTED_LATER, label: 'nixos-ci-bare-003:hub-launch' },
      ],
    ]);
    // 404 (gone) and a mismatched answer are answers: not asked again.
    await linksOf(resolver, line);
    expect(calls.lookupSession).toEqual([
      'nixos-ci-bare-003:hub-launch',
      'nixos-ci-bare-003:gone',
      'nixos-ci-bare-003:mislabeled',
    ]);
  });

  it('tlink_areq9_an_unknown_host_is_never_asked', async () => {
    const { resolver, calls } = handleHarness();
    expect(
      await linksOf(
        resolver,
        "tmux 'host:window' slugs, status:proposed, ai:ux-hunt@agent-upgrades",
      ),
    ).toEqual([]);
    expect(calls.lookupSession).toEqual([]);
  });

  it('tlink_areq9_a_handle_claims_the_bare_name_inside_it', async () => {
    const { resolver } = harness({
      directory: () =>
        new SessionLinkDirectory([
          { id: VIEWED },
          { id: OTHER, label: 'webui-term@agent-upgrades', host: 'nixos-ci-bare-003' },
          { id: IDENTITY, handle: 'nixos-ci-bare-002:webui-term@agent-upgrades' },
        ]),
    });
    // The bare label is OTHER's, but the handle names IDENTITY: the handle wins.
    expect(await linksOf(resolver, 'ping nixos-ci-bare-002:webui-term@agent-upgrades')).toEqual([
      [
        'nixos-ci-bare-002:webui-term@agent-upgrades',
        {
          kind: 'session',
          sessionId: IDENTITY,
          label: 'nixos-ci-bare-002:webui-term@agent-upgrades',
        },
      ],
    ]);
    // On a host the list does not name, the text is a handle the hub does not
    // know (Session-Handles.md SH-AREQ7): the name inside it is not a link to
    // a session on another host.
    expect(await linksOf(resolver, 'ping elsewhere:webui-term@agent-upgrades')).toEqual([]);
    // Written on its own, the name is the holder's.
    expect(await linksOf(resolver, 'ping webui-term@agent-upgrades')).toEqual([
      [
        'webui-term@agent-upgrades',
        { kind: 'session', sessionId: IDENTITY, label: 'webui-term@agent-upgrades' },
      ],
    ]);
  });

  it('tlink_areq9_the_viewed_sessions_own_handle_links_nowhere', async () => {
    const handle = 'nixos-ci-bare-003:hub-launch@agent-upgrades';
    const { resolver, calls } = harness({
      directory: () =>
        new SessionLinkDirectory([
          // The window's previous session, described by the window's name.
          {
            id: OTHER,
            label: 'hub-launch@agent-upgrades',
            host: 'nixos-ci-bare-003',
            handle,
            handleSuperseded: true,
          },
          { id: VIEWED, handle },
        ]),
    });
    expect(await linksOf(resolver, `I am ${handle}`)).toEqual([]);
    expect(calls.lookupSession).toEqual([]);
  });

  it('tlink_areq9_a_handle_shape_the_hub_does_not_know_takes_nothing_away', async () => {
    const { resolver, calls } = harness({
      directory: () =>
        new SessionLinkDirectory([
          { id: VIEWED },
          { id: OTHER, label: 'Fix the login bug', host: 'nixos-ci-bare-003' },
          { id: IDENTITY, handle: 'Cargo.toml:x' },
        ]),
      resolvePath: async (_sessionId, request) =>
        request.token === 'Cargo.toml' ? [{ path: 'Cargo.toml', exists: true }] : [],
    });
    // `Cargo.toml` is a listed host here, so `Cargo.toml:dependencies` is
    // asked about only if nothing else claims it: the path does.
    expect(await linksOf(resolver, 'see Cargo.toml:dependencies')).toEqual([
      ['Cargo.toml', { kind: 'file', targets: [{ path: 'Cargo.toml', exists: true }] }],
    ]);
    // A multi-word label in its `<host>:<label>` spelling, on a listed host.
    expect(await linksOf(resolver, 'see nixos-ci-bare-003:Fix the login bug now')).toEqual([
      [
        'nixos-ci-bare-003:Fix the login bug',
        { kind: 'session', sessionId: OTHER, label: 'Fix the login bug' },
      ],
    ]);
    // A short id followed by `:<word>` is still the id.
    expect((await linksOf(resolver, '6c1e2a4f:running')).map(([text]) => text)).toEqual([
      '6c1e2a4f',
    ]);
    expect(calls.lookupSession).not.toContain('nixos-ci-bare-003:Fix');
    expect(calls.lookupSession).not.toContain('Cargo.toml:dependencies');
  });

  it('tlink_areq9_hub_lookups_are_capped', async () => {
    const { resolver, calls } = handleHarness();
    const prompt = Array.from({ length: 10 }, (_, i) => `nixos-ci-bare-003:dir${i}`).join(' ');
    await linksOf(resolver, prompt, 400);
    expect(calls.lookupSession).toHaveLength(MAX_HANDLE_LOOKUPS_PER_ROW);
  });

  it('tlink_areq9_hub_answers_expire_and_hosts_share_one', async () => {
    const clock = { now: 0 };
    const calls: string[] = [];
    const { resolver } = harness(
      {
        directory: () => handleDirectory(),
        lookupSession: async id => {
          calls.push(id);
          return hubHandles.get(id.toLowerCase()) ?? null;
        },
      },
      clock,
    );
    const link = [
      'NIXOS-CI-BARE-003:hub-launch',
      { kind: 'session', sessionId: STARTED_LATER, label: 'nixos-ci-bare-003:hub-launch' },
    ];
    expect(await linksOf(resolver, 'NIXOS-CI-BARE-003:hub-launch')).toEqual([link]);
    expect(await linksOf(resolver, 'nixos-ci-bare-003:hub-launch')).toHaveLength(1);
    expect(calls).toHaveLength(1);
    // A reused window name may name another session after a relaunch.
    clock.now += HANDLE_ANSWER_TTL_MS + 1;
    await linksOf(resolver, 'nixos-ci-bare-003:hub-launch');
    expect(calls).toHaveLength(2);
  });

  it('tlink_areq9_a_handle_loads_the_directory', async () => {
    let refreshes = 0;
    const { resolver } = harness({
      directory: () => undefined,
      refreshDirectory: async () => {
        refreshes += 1;
        return handleDirectory();
      },
    });
    expect(
      (await linksOf(resolver, 'ping nixos-ci-bare-002:hub-session-identity@agent-upgrades')).map(
        ([text]) => text,
      ),
    ).toEqual(['nixos-ci-bare-002:hub-session-identity@agent-upgrades']);
    expect(refreshes).toBeGreaterThan(0);
  });

  it('tlink_areq9_a_name_inside_an_unlisted_handle_is_not_its_link', async () => {
    const OLD = '5b5b5b5b-0000-4000-8000-000000000010';
    const NEW = '5c5c5c5c-0000-4000-8000-000000000011';
    const { resolver, calls } = harness({
      directory: () =>
        new SessionLinkDirectory([
          { id: VIEWED, handle: 'nixos-ci-bare-002:viewed@agent-upgrades' },
          {
            id: OLD,
            label: 'webui-term@agent-upgrades',
            host: 'nixos-ci-bare-003',
            handle: 'nixos-ci-bare-003:webui-term@agent-upgrades',
          },
        ]),
      lookupSession: async id => {
        calls.lookupSession.push(id);
        return id === 'nixos-ci-bare-002:webui-term@agent-upgrades'
          ? { id: NEW, handle: 'nixos-ci-bare-002:webui-term@agent-upgrades' }
          : null;
      },
    });
    // The window was relaunched on another host: the hub names the new session.
    expect(
      await linksOf(resolver, 'relaunched as nixos-ci-bare-002:webui-term@agent-upgrades'),
    ).toEqual([
      [
        'nixos-ci-bare-002:webui-term@agent-upgrades',
        { kind: 'session', sessionId: NEW, label: 'nixos-ci-bare-002:webui-term@agent-upgrades' },
      ],
    ]);
    expect(calls.lookupSession).toEqual(['nixos-ci-bare-002:webui-term@agent-upgrades']);
  });
});

describe('links in plain text (a feedback option description)', () => {
  it('resolves URLs and paths in the named session, leaving the rest out', async () => {
    const { resolver, calls } = harness();
    const text =
      'See src/lib.rs:3 and https://example.com/a?b=1, not missing.rs or 6c1e2a4f-0000-4000-8000-00000000000b.';
    const links = await resolver.linksInText(text, OTHER);
    expect(links.map(link => [link.text, link.action.kind])).toEqual([
      ['src/lib.rs:3', 'file'],
      ['https://example.com/a?b=1', 'url'],
    ]);
    expect(links[0]!.action).toEqual({
      kind: 'file',
      targets: [{ path: 'src/lib.rs', exists: true, line: 3 }],
    });
    expect(text.slice(links[0]!.start, links[0]!.end)).toBe('src/lib.rs:3');
    // Paths resolve in the session that wrote the text, not the viewed one.
    expect(calls.resolvePath.every(call => call.sessionId === OTHER)).toBe(true);
  });

  it('tries resolve-path for another session even when the viewed one withholds its workspace', async () => {
    const { resolver, calls } = harness({ canResolvePaths: () => false });
    await resolver.linksInText('src/lib.rs', OTHER);
    expect(calls.resolvePath.map(call => call.sessionId)).toEqual([OTHER]);
  });

  it('leaves a path whose lookups fail as plain text', async () => {
    const { resolver } = harness({
      resolvePath: async () => {
        throw new Error('offline');
      },
      fileExists: async () => {
        throw new Error('offline');
      },
    });
    expect(await resolver.linksInText('read src/lib.rs')).toEqual([]);
  });
});
