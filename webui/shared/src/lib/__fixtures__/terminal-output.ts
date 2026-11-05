// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Terminal output fixtures for the WebUI terminal link matchers
 * (specs/WebUI-Terminal-Links.md, TLINK-AREQ1 and TLINK-AREQ2).
 *
 * Each fixture is the text of screen rows as the agents draw them, with the
 * glyphs, indentation and wording of the real TUIs: Claude Code's `⏺ Tool(...)`
 * headers and `⎿` result lines (its edit diffs number lines in a gutter),
 * Codex's `• Edited` / `• Explored` / `└` blocks, a unified diff as `git diff`
 * prints it, rustc's `-->` locations, and `ah session list` rows (specs/CLI/
 * session.md, including the folded children). The two full screens the
 * dual-UI parity goldens captured from real sessions
 * (`crates/ah-tui/tests/__goldens__/dual_ui_parity_{claude,codex}/moment3_end.native.golden`)
 * are read from the repository by the test itself, frame borders included.
 */

export const CLAUDE_CODE_TOOL_OUTPUT = [
  '⏺ Read(src/lib/terminal-links.ts)',
  '  ⎿  Read 160 lines (ctrl+o to expand)',
  '',
  '⏺ Update(webui/shared/src/lib/hit-test.ts)',
  '  ⎿  Updated webui/shared/src/lib/hit-test.ts with 2 additions and 1 removal',
  '       40    /** Workspace-relative path. */',
  '       41 -  path: string;',
  '       41 +  path: string; // see crates/ah-rest-api-contract/src/link_map.rs:116',
  '',
  '⏺ Bash(cargo test -p ah-recorder link_resolver)',
  '  ⎿  error[E0308]: mismatched types',
  '       --> crates/ah-recorder/src/link_resolver.rs:212:17',
  '',
  '⏺ Write(/home/dev/proj/notes/plan.md)',
  '  ⎿  Wrote 12 lines to /home/dev/proj/notes/plan.md',
  '',
  '⏺ Search(pattern: "registerLinkProvider", path: "webui")',
  '  ⎿  Found 3 files (ctrl+o to expand)',
  '',
  '⏺ The config lives in ~/.claude/settings.json and Cargo.toml pins the toolchain.',
];

export const CODEX_OUTPUT = [
  '• Explored',
  '  └ Read TerminalPanel.tsx, terminal-links.ts',
  '    Search registerLinkProvider in webui',
  '',
  '• Edited webui/app/src/components/task-details/TerminalPanel.tsx (+12 -3)',
  '    300 +      // smart links',
  '    301        linkDisposable = term.registerLinkProvider({',
  '',
  '• Ran yarn vitest run src/lib/terminal-link-tokens.test.ts',
  '  └  ✓ src/lib/terminal-link-tokens.test.ts (14 tests) 12ms',
];

export const UNIFIED_DIFF = [
  'diff --git a/webui/app/src/lib/api.ts b/webui/app/src/lib/api.ts',
  'index 3f2a1b0..9c8d7e6 100644',
  '--- a/webui/app/src/lib/api.ts',
  '+++ b/webui/app/src/lib/api.ts',
  '@@ -10,7 +10,8 @@ export const api = createClient();',
];

export const AH_SESSION_OUTPUT = [
  '$ ah session list',
  '6c1e2a4f completed host: build-03',
  '  a7342e21 completed host: build-03',
  '0f5c77d1 running',
  'Session 1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7a8b started',
  'reviewer 1b2c3d4e-5f60-4718-9a2b-3c4d5e6f7a8b.corner-cases finished',
  'attach with: ah session attach 0f5c77d1',
];

/** Text that looks like a token and is not one (TLINK-AREQ2 near-misses). */
export const NEAR_MISSES = [
  'Opus 4.8 (1M context) · ah 0.6.16 · v0.6.16 · 1.2.3',
  'on 2026/11/05 at 12:30:45, 3/4 done, and/or w/o',
  'flags --foo -p --mode=auto ctrl+o 100%',
  'e.g. i.e. etc. U.S.',
  'sha1b2c3d4e5f6 x1b2c3d4e 1b2c3d4 deadbeefcafe0123456789abcdef0123456789',
  'mail dev@example.com or user@host',
  'call term.write(data) and console.log(x)',
  'code: self.config this.state process.env.HOME window.location.href x.y.z',
  'glued _https://example.com',
  'xhttps://example.com ftp://example.com javascript:alert(1)',
  '/** a doc comment */ // and a line comment -->',
];
