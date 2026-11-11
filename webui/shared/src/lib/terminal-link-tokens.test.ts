// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Matcher tests for the WebUI terminal links (specs/WebUI-Terminal-Links.md,
 * TLINK-AREQ1 and the recognition half of TLINK-AREQ2).
 *
 * The matchers are pure, so nothing is mocked: they run on the agents' real
 * output shapes (`__fixtures__/terminal-output.ts`) and on the two screens the
 * dual-UI parity goldens captured from real Claude Code and Codex sessions.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import { describe, expect, it } from 'vitest';

import {
  AH_SESSION_OUTPUT,
  CLAUDE_CODE_TOOL_OUTPUT,
  CODEX_OUTPUT,
  FLEET_HANDLE_OUTPUT,
  HANDLE_NEAR_MISSES,
  NEAR_MISSES,
  UNIFIED_DIFF,
} from './__fixtures__/terminal-output';
import { findSessionHandles, findTerminalTokens, type TerminalToken } from './terminal-link-tokens';

/** `kind:value[:line[:col]]` for every token of every line, in order. */
function summarize(lines: string[]): string[] {
  return lines.flatMap(line =>
    findTerminalTokens(line).map(token => {
      const location = [token.line, token.col].filter(part => part !== undefined).join(':');
      return `${token.kind}:${token.value}${location ? `:${location}` : ''}`;
    }),
  );
}

/** The token's range must cover exactly the text it reports. */
function expectRangesMatchText(line: string, tokens: TerminalToken[]): void {
  for (const token of tokens) {
    expect(line.slice(token.start, token.end)).toBe(token.text);
  }
}

function golden(agent: 'claude' | 'codex'): string[] {
  const path = fileURLToPath(
    new URL(
      `../../../../crates/ah-tui/tests/__goldens__/dual_ui_parity_${agent}/moment3_end.native.golden`,
      import.meta.url,
    ),
  );
  return readFileSync(path, 'utf8').split('\n');
}

describe('TLINK-AREQ1: recognized tokens', () => {
  it('tlink_areq1_claude_code_tool_output_paths', () => {
    expect(summarize(CLAUDE_CODE_TOOL_OUTPUT)).toEqual([
      'path:src/lib/terminal-links.ts',
      'path:webui/shared/src/lib/hit-test.ts',
      'path:webui/shared/src/lib/hit-test.ts',
      'path:crates/ah-rest-api-contract/src/link_map.rs:116',
      'path:crates/ah-recorder/src/link_resolver.rs:212:17',
      'path:/home/dev/proj/notes/plan.md',
      'path:/home/dev/proj/notes/plan.md',
      'path:~/.claude/settings.json',
      'path:Cargo.toml',
    ]);
    for (const line of CLAUDE_CODE_TOOL_OUTPUT)
      expectRangesMatchText(line, findTerminalTokens(line));
  });

  it('tlink_areq1_claude_code_real_golden_screen', () => {
    const tokens = summarize(golden('claude'));
    expect(tokens).toContain('path:/tmp/.tmpaE7raO');
    expect(tokens).toContain('path:terminal-output.txt');
    // The frame border and the agent's glyphs are boundaries, not path text.
    expect(tokens.every(token => !token.includes('║') && !token.includes('●'))).toBe(true);
  });

  it('tlink_areq1_codex_output_paths', () => {
    expect(summarize(CODEX_OUTPUT)).toEqual([
      'path:TerminalPanel.tsx',
      'path:terminal-links.ts',
      'path:webui/app/src/components/task-details/TerminalPanel.tsx',
      'path:src/lib/terminal-link-tokens.test.ts',
      'path:src/lib/terminal-link-tokens.test.ts',
    ]);
    expect(summarize(golden('codex'))).toContain('path:terminal-output.txt');
  });

  it('tlink_areq1_unified_diff_headers_drop_a_b_prefixes', () => {
    expect(summarize(UNIFIED_DIFF)).toEqual([
      'path:webui/app/src/lib/api.ts',
      'path:webui/app/src/lib/api.ts',
      'path:webui/app/src/lib/api.ts',
      'path:webui/app/src/lib/api.ts',
    ]);
    // The range covers the path, not the `a/` prefix.
    const [first] = findTerminalTokens(UNIFIED_DIFF[2]!);
    expect(first?.text).toBe('webui/app/src/lib/api.ts');
    // Agents show diffs indented under their own glyphs.
    expect(summarize(['  ⎿  diff --git a/src/x.ts b/src/x.ts', '     +++ b/src/x.ts'])).toEqual([
      'path:src/x.ts',
      'path:src/x.ts',
      'path:src/x.ts',
    ]);
    // Outside a diff header `a/` is an ordinary directory.
    expect(summarize(['see a/b/c.txt'])).toEqual(['path:a/b/c.txt']);
  });

  it('tlink_areq1_ah_session_list_short_ids_and_uuids', () => {
    expect(summarize(AH_SESSION_OUTPUT)).toEqual([
      'session-id:6c1e2a4f',
      'session-id:a7342e21',
      'session-id:0f5c77d1',
      'session-id:1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7a8b',
      'session-id:1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7a8b.corner-cases',
      'session-id:0f5c77d1',
    ]);
    for (const line of AH_SESSION_OUTPUT) expectRangesMatchText(line, findTerminalTokens(line));
  });

  it('tlink_areq1_urls_trim_punctuation_and_balance_parens', () => {
    expect(
      summarize([
        'See https://github.com/agent-harbor/agent-harbor/pull/42.',
        'docs (https://xtermjs.org/docs/api/terminal/) and https://en.wikipedia.org/wiki/Tmux_(software)',
        '"http://localhost:3001/api/v1/sessions?per_page=200", then **https://example.com/x**',
      ]),
    ).toEqual([
      'url:https://github.com/agent-harbor/agent-harbor/pull/42',
      'url:https://xtermjs.org/docs/api/terminal/',
      'url:https://en.wikipedia.org/wiki/Tmux_(software)',
      'url:http://localhost:3001/api/v1/sessions?per_page=200',
      'url:https://example.com/x',
    ]);
  });

  it('tlink_areq1_url_paths_are_not_file_paths', () => {
    // The path inside a URL is part of the URL, never a second token.
    expect(summarize(['open https://example.com/src/lib.rs now'])).toEqual([
      'url:https://example.com/src/lib.rs',
    ]);
  });
});

describe('TLINK-AREQ2: near-misses are not tokens', () => {
  it('tlink_areq2_near_misses_are_not_tokens', () => {
    for (const line of NEAR_MISSES) {
      expect(summarize([line]), line).toEqual([]);
    }
  });

  it('tlink_areq2_a_uuid_inside_a_path_is_part_of_the_path', () => {
    expect(
      summarize(['~/.ah/sessions/1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7a8b/recording.ahr']),
    ).toEqual(['path:~/.ah/sessions/1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7a8b/recording.ahr']);
  });
});

describe('TLINK-AREQ9: session handles', () => {
  it('tlink_areq9_fleet_output_handles_are_tokens', () => {
    const handles = FLEET_HANDLE_OUTPUT.flatMap(line => {
      const tokens = findSessionHandles(line);
      expectRangesMatchText(line, tokens);
      return tokens.map(token => `${token.kind}:${token.value}`);
    });
    expect(handles).toEqual([
      'session-handle:nixos-ci-bare-003:webui-term@agent-upgrades',
      'session-handle:nixos-ci-bare-004:webui-taskpage@agent-upgrades',
      'session-handle:nixos-ci-bare-003:inbox@agent-upgrades',
      'session-handle:nixos-ci-bare-001:lu-m3',
      'session-handle:nixos-ci-bare-001:lu-m5',
      'session-handle:nixos-ci-bare-001:lu-m3',
      // Shaped like a handle; it links only if `host` is a host the hub lists.
      'session-handle:host:window',
      'session-handle:nixos-ci-bare-003:hub-launch',
      'session-handle:nixos-ci-bare-002:hub-session-identity@agent-upgrades',
      // The sentence's full stop is not part of the name.
      'session-handle:nixos-ci-bare-002:hub-session-identity@agent-upgrades',
      'session-handle:Nixos-CI-Bare-002:hub-session-identity@agent-upgrades',
    ]);
  });

  it('tlink_areq9_handle_near_misses_are_not_tokens', () => {
    for (const line of [...HANDLE_NEAR_MISSES, ...NEAR_MISSES]) {
      expect(findSessionHandles(line), line).toEqual([]);
    }
    // A letter outside ASCII continues the host, as any word character does.
    expect(findSessionHandles('éfoo:bar')).toEqual([]);
    // A handle inside a URL is part of the URL.
    expect(findSessionHandles('https://hub.example/tasks/nixos-ci-bare-003:hub-launch')).toEqual(
      [],
    );
  });

  it('tlink_areq9_handle_shapes_do_not_take_paths_or_ids_away', () => {
    // Which one links is the resolver's call (the hub may not know the
    // handle); the other tokens are still recognized.
    const lines = [
      'README.md:intro text',
      'see Cargo.toml:dependencies',
      '0f5c77d1:running',
      'ask mac-mini.local:webui-qa@agent-upgrades.',
    ];
    expect(summarize(lines)).toEqual([
      'path:README.md',
      'path:Cargo.toml',
      'session-id:0f5c77d1',
      'path:mac-mini.local',
    ]);
    expect(lines.flatMap(line => findSessionHandles(line).map(token => token.value))).toEqual([
      'README.md:intro',
      'Cargo.toml:dependencies',
      '0f5c77d1:running',
      'mac-mini.local:webui-qa@agent-upgrades',
    ]);
  });

  it('tlink_areq9_handle_names_follow_the_session_handles_grammar', () => {
    // Session-Handles.md SH-AREQ2: a name is lowercase, with at most one
    // inner `@`; a child session adds `.<suffix>` to its parent's handle.
    const line =
      'ask nixos-ci-bare-002:review-2.corner-cases or nixos-ci-bare-003:brisk-otter-42, ' +
      'not build-03:Notes, build-03:a@b@c, build-03:_x or build-03:Hub-launch';
    expect(findSessionHandles(line).map(token => token.value)).toEqual([
      'nixos-ci-bare-002:review-2.corner-cases',
      'nixos-ci-bare-003:brisk-otter-42',
    ]);
  });
});
