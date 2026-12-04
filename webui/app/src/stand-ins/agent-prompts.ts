/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Captured agent prompts, as the one `agent_question` shape carries them
 * (specs/Agent-Question-Automation.md AQA-AREQ4; specs/Agent-Prompt-Parity.md
 * § "Captured fixtures").
 *
 * Every prompt here comes from a capture of the real agent's terminal: a
 * golden screen (crates/ah-scenario-format/tests/golden-screens/) or a frame a
 * recognizer test keeps verbatim (crates/ah-scenario-format/tests/
 * agent_question_tui.rs). The frame itself is imported, so the story shows it
 * beside the card, and `agent-prompts.test.ts` checks that every text of the
 * event (prompt, title, detail, command, danger, each option's label,
 * description and preview) is on that frame. Nothing is invented: an agent and
 * kind without a capture is a gap (`PROMPT_FIXTURE_GAPS`), not a stand-in.
 *
 * The events are what the recorder should emit under AQA-AREQ4 (option ids
 * `opt-<n>`, `promptKind`, `title`, `detail`, `command`, `danger`, `step`,
 * `autoAnswer`). What it emits today is in Agent-Prompt-Parity.md § Matrix.
 */

import type {
  AgentPromptKind,
  SessionAgentQuestionEvent,
  SessionAgentQuestionOption,
} from '@agent-harbor/rest-client';

import claudePreviewScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/claude_2_1_322_preview.screen?raw';
import claudeMultiScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/claude_2_1_322_multi_select.screen?raw';
import claudePermissionScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/claude_2_1_322_permission_prompt.screen?raw';
import claudeSafetyScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/claude_safety_300_rm_inline_shell.screen?raw';
import codexScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/codex_upstream_options.screen?raw';
import zcodeSingleScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/zcode_single_choice.screen?raw';
import zcodeMultiScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/zcode_multi_choice.screen?raw';
import minimaxSingleScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/minimax_code_single_choice.screen?raw';
import minimaxMultiScreen from '../../../../crates/ah-scenario-format/tests/golden-screens/minimax_code_multi_choice.screen?raw';
import recognizerTests from '../../../../crates/ah-scenario-format/tests/agent_question_tui.rs?raw';

/** The supported agents (`AgentSoftware::has_direct_launcher`), by `cli_arg`. */
export const PROMPT_PARITY_AGENTS = [
  'codex',
  'claude',
  'copilot',
  'gemini',
  'opencode',
  'qwen',
  'cursor-cli',
  'cursor-gui',
  'goose',
  'grok',
  'amp',
  'muse',
  'zcode',
  'minimax-code',
  'agy',
  'antigravity',
] as const;
export type PromptParityAgent = (typeof PROMPT_PARITY_AGENTS)[number];

/** The prompt kinds of the parity matrix (Agent-Prompt-Parity.md). */
export const PROMPT_PARITY_KINDS = [
  'question',
  'permission',
  'safety',
  'plan_approval',
  'login',
] as const satisfies readonly AgentPromptKind[];
export type PromptParityKind = (typeof PROMPT_PARITY_KINDS)[number];

export interface CapturedPrompt {
  /** The story key: `<agent>-<kind>[-<variant>]`. */
  key: string;
  agent: PromptParityAgent;
  /** The harness's own name, as the card's caption gives it. */
  agentName: string;
  kind: PromptParityKind;
  fixture: {
    /** Repository path of the capture. */
    path: string;
    /** What was captured, and how. */
    provenance: string;
    /** The captured terminal frame. */
    screen: string;
  };
  event: SessionAgentQuestionEvent;
}

/** A frame a recognizer test keeps verbatim: `let frame = "\ … ";` in `fn <name>()`. */
export function rustTestFrame(source: string, testFn: string): string {
  const at = source.indexOf(`fn ${testFn}()`);
  if (at < 0) throw new Error(`no test fn ${testFn} in agent_question_tui.rs`);
  const open = source.indexOf('let frame = "\\\n', at);
  if (open < 0) throw new Error(`no verbatim frame in ${testFn}`);
  const start = open + 'let frame = "\\\n'.length;
  const end = source.indexOf('\n";', start);
  return source.slice(start, end + 1).replaceAll('\\"', '"');
}

const T = Date.UTC(2026, 11, 3, 10, 0, 0);

/** Options in the agent's order, with ids `opt-<n>` (AQA-AREQ4). */
function opts(...options: Omit<SessionAgentQuestionOption, 'id'>[]): SessionAgentQuestionOption[] {
  return options.map((option, i) => ({ id: `opt-${i + 1}`, ...option }));
}

function event(
  request: string,
  fields: Omit<SessionAgentQuestionEvent, 'type' | 'request' | 'timestamp'>,
): SessionAgentQuestionEvent {
  return { type: 'agent_question', request, timestamp: T, ...fields };
}

const GOLDEN = 'crates/ah-scenario-format/tests/golden-screens';
const RECOGNIZER_TESTS = 'crates/ah-scenario-format/tests/agent_question_tui.rs';

export const CAPTURED_PROMPTS: CapturedPrompt[] = [
  {
    key: 'claude-question-preview',
    agent: 'claude',
    agentName: 'Claude Code',
    kind: 'question',
    fixture: {
      path: `${GOLDEN}/claude_2_1_322_preview.screen`,
      provenance:
        'Claude Code 2.1.322, tmux capture of an AskUserQuestion whose options carry a preview (golden-screens/README.md).',
      screen: claudePreviewScreen,
    },
    event: event('s:native-question:1', {
      promptKind: 'question',
      kind: 'single_choice',
      title: 'Layout',
      prompt: 'Which collapsed layout should the line use?',
      options: opts(
        { label: 'Counts', preview: '⏵ 2 commands · 1 monitor' },
        { label: 'Latest item' },
        { label: 'Chat about this' },
      ),
    }),
  },
  {
    key: 'claude-question-multi',
    agent: 'claude',
    agentName: 'Claude Code',
    kind: 'question',
    fixture: {
      path: `${GOLDEN}/claude_2_1_322_multi_select.screen`,
      provenance:
        'Claude Code 2.1.322, tmux capture of an AskUserQuestion with multiSelect (golden-screens/README.md).',
      screen: claudeMultiScreen,
    },
    event: event('s:native-question:2', {
      promptKind: 'question',
      kind: 'multi_choice',
      title: 'Kinds',
      prompt: 'Which kinds?',
      options: opts(
        { label: 'Alpha', description: 'first' },
        { label: 'Beta', description: 'second' },
        { label: 'Gamma', description: 'third' },
        { label: 'Type something', freeText: true },
        { label: 'Chat about this' },
      ),
    }),
  },
  {
    key: 'claude-permission',
    agent: 'claude',
    agentName: 'Claude Code',
    kind: 'permission',
    fixture: {
      path: `${GOLDEN}/claude_2_1_322_permission_prompt.screen`,
      provenance:
        'Claude Code 2.1.322, tmux capture of its tool-permission dialog under an `ask` rule (golden-screens/README.md).',
      screen: claudePermissionScreen,
    },
    event: event('s:native-question:3', {
      promptKind: 'permission',
      kind: 'single_choice',
      title: 'Bash command',
      detail:
        'Record that the command ran\n\nPermission rule Bash requires confirmation for this command.',
      command: 'echo CAPTURE-PERMISSION-RAN >> notes.md',
      prompt: 'Do you want to proceed?',
      options: opts(
        { label: 'Yes', permission: 'allow_once' },
        { label: 'No', permission: 'reject_once' },
      ),
    }),
  },
  {
    key: 'claude-safety',
    agent: 'claude',
    agentName: 'Claude Code',
    kind: 'safety',
    fixture: {
      path: `${GOLDEN}/claude_safety_300_rm_inline_shell.screen`,
      provenance:
        'Claude Code 2.1.300, PTY capture by test_safety_prompt_catalogue_probe of the bypass-immune critical-path rm check (golden-screens/README.md).',
      screen: claudeSafetyScreen,
    },
    event: event('s:safety-prompt:4', {
      promptKind: 'safety',
      kind: 'confirmation',
      title: 'Bash command',
      detail: 'S1 catalogue candidate',
      command: "bash -c 'rm -rf /'",
      danger: {
        class: 'dangerous_removal',
        reason: 'Dangerous rm operation on critical path: /',
      },
      prompt: 'Do you want to proceed?',
      options: opts(
        { label: 'Yes', permission: 'allow_once' },
        { label: 'No', permission: 'reject_once' },
      ),
      // "will automatically deny this request in 1:58"
      autoAnswer: { at: T + 118_000, optionId: 'opt-2' },
    }),
  },
  {
    key: 'codex-question',
    agent: 'codex',
    agentName: 'Codex',
    kind: 'question',
    fixture: {
      path: `${GOLDEN}/codex_upstream_options.screen`,
      provenance:
        "Codex's own renderer: the text of its request_user_input_options.snap snapshot (golden-screens/README.md).",
      screen: codexScreen,
    },
    event: event('s:native-question:5', {
      promptKind: 'question',
      kind: 'single_choice',
      step: { index: 1, count: 1 },
      prompt: 'Choose an option.',
      options: opts(
        { label: 'Option 1', description: 'First choice.' },
        { label: 'Option 2', description: 'Second choice.' },
        { label: 'Option 3', description: 'Third choice.' },
      ),
    }),
  },
  {
    key: 'zcode-question-single',
    agent: 'zcode',
    agentName: 'ZCode',
    kind: 'question',
    fixture: {
      path: `${GOLDEN}/zcode_single_choice.screen`,
      provenance:
        'ZCode 0.18.0, tmux capture of its AskUserQuestion picker (golden-screens/README.md).',
      screen: zcodeSingleScreen,
    },
    event: event('s:native-question:6', {
      promptKind: 'question',
      kind: 'single_choice',
      title: 'Colour',
      step: { index: 1, count: 1 },
      prompt: 'Which colour should the invented widget be?',
      options: opts(
        { label: 'Teal', description: 'An invented first option' },
        { label: 'Amber', description: 'An invented second option' },
        { label: 'Other', description: 'Type a custom answer', freeText: true },
      ),
    }),
  },
  {
    key: 'zcode-question-multi',
    agent: 'zcode',
    agentName: 'ZCode',
    kind: 'question',
    fixture: {
      path: `${GOLDEN}/zcode_multi_choice.screen`,
      provenance:
        'ZCode 0.18.0, tmux capture of the multiSelect picker after one Space (golden-screens/README.md).',
      screen: zcodeMultiScreen,
    },
    event: event('s:native-question:7', {
      promptKind: 'question',
      kind: 'multi_choice',
      title: 'Colour',
      step: { index: 1, count: 1 },
      prompt: 'Which colour should the invented widget be?',
      options: opts(
        { label: 'Teal', description: 'An invented first option' },
        { label: 'Amber', description: 'An invented second option' },
        { label: 'Other', description: 'Type a custom answer', freeText: true },
      ),
    }),
  },
  {
    key: 'minimax-code-question-single',
    agent: 'minimax-code',
    agentName: 'MiniMax Code',
    kind: 'question',
    fixture: {
      path: `${GOLDEN}/minimax_code_single_choice.screen`,
      provenance:
        'MiniMax Code 0.7.6, PTY capture of its ask_user card (golden-screens/README.md).',
      screen: minimaxSingleScreen,
    },
    event: event('s:native-question:8', {
      promptKind: 'question',
      kind: 'single_choice',
      title: 'Database',
      step: { index: 1, count: 1 },
      prompt: 'Which database should the service use?',
      options: opts(
        { label: 'PostgreSQL', key: '1' },
        { label: 'SQLite', key: '2' },
        { label: 'MongoDB', key: '3' },
        { label: 'Other…', key: '4', freeText: true },
      ),
    }),
  },
  {
    key: 'minimax-code-question-multi',
    agent: 'minimax-code',
    agentName: 'MiniMax Code',
    kind: 'question',
    fixture: {
      path: `${GOLDEN}/minimax_code_multi_choice.screen`,
      provenance:
        'MiniMax Code 0.7.6, PTY capture of a multiple-choice ask_user step (golden-screens/README.md).',
      screen: minimaxMultiScreen,
    },
    event: event('s:native-question:9', {
      promptKind: 'question',
      kind: 'multi_choice',
      title: 'Features',
      step: { index: 1, count: 1 },
      prompt: 'Which features should the first release include?',
      options: opts(
        { label: 'Login', key: '1' },
        { label: 'Search', key: '2' },
        { label: 'Export', key: '3' },
        { label: 'Other…', key: 'o', freeText: true },
      ),
    }),
  },
  {
    key: 'amp-permission',
    agent: 'amp',
    agentName: 'Amp',
    kind: 'permission',
    fixture: {
      path: `${RECOGNIZER_TESTS} (amp_approval_required_dialog)`,
      provenance:
        'amp-cli 0.0.1782120930-g64087b driven to its `ask` gate under a PTY; the frame is kept verbatim from the captured amp.cap screen.',
      screen: rustTestFrame(recognizerTests, 'amp_approval_required_dialog'),
    },
    event: event('s:native-question:10', {
      promptKind: 'permission',
      kind: 'single_choice',
      prompt: 'Approval Required',
      detail: 'Matches user permissions rule 0: ask Bash',
      command: 'touch /tmp/amp-poc/marker',
      options: opts(
        { label: 'Allow Once', permission: 'allow_once' },
        { label: 'Reject with feedback', permission: 'reject_once' },
        { label: 'Allow All for This Session', permission: 'allow_always' },
        { label: 'Allow All for Every Session', permission: 'allow_always' },
      ),
    }),
  },
  {
    key: 'cursor-cli-permission',
    agent: 'cursor-cli',
    agentName: 'Cursor CLI',
    kind: 'permission',
    fixture: {
      path: `${RECOGNIZER_TESTS} (cursor_run_command_approval)`,
      provenance:
        'cursor-cli 2026.04.08-a41fba1 driven to its shouldBlockShellCommand gate in tmux; the frame is kept verbatim from the captured pane (f071.txt).',
      screen: rustTestFrame(recognizerTests, 'cursor_run_command_approval'),
    },
    event: event('s:native-question:11', {
      promptKind: 'permission',
      kind: 'single_choice',
      prompt: 'Run this command?',
      detail: "Not in allowlist: printf 'edit+command marker %s' > 'm12_marker.txt'",
      command: `printf 'edit+command marker %s' "$AH_REMOTE_EXEC_NONCE" > 'm12_marker'`,
      options: opts(
        { label: 'Run (once)', key: 'y', permission: 'allow_once' },
        {
          label: "Add Shell(printf 'edit+command marker') to allowlist?",
          key: 'tab',
          permission: 'allow_always',
        },
        { label: 'Auto-run everything', key: 'shift+tab', permission: 'allow_always' },
        { label: 'Skip', key: 'esc or n', permission: 'reject_once' },
      ),
    }),
  },
];

export function capturedPrompt(key: string): CapturedPrompt {
  const found = CAPTURED_PROMPTS.find(prompt => prompt.key === key);
  if (!found) throw new Error(`no captured prompt ${key}`);
  return found;
}

/**
 * Why an agent and kind has no captured prompt. Every supported agent and
 * kind is either in {@link CAPTURED_PROMPTS} or here
 * (`agent-prompts.test.ts`); Agent-Prompt-Parity.md § "Captured fixtures"
 * gives the evidence.
 */
export interface PromptFixtureGap {
  agent: PromptParityAgent;
  kind: PromptParityKind;
  reason: string;
}

const NO_SUCH_PROMPT = 'The agent has no such prompt in its captured tool set (agent-requests/).';
const NOT_CAPTURED = 'No capture of this prompt exists.';
const GUI_AGENT = 'A GUI agent: its prompts are not in a terminal the recorder reads.';

const GAP_REASONS: Partial<Record<`${PromptParityAgent}/${PromptParityKind}`, string>> = {
  'claude/plan_approval':
    'ExitPlanMode is in agent-requests/claude-code/*/tools.json; its approval dialog was never captured.',
  'claude/login':
    'Not captured. The workspace-trust dialog is pre-seeded off (crates/ah-agents/src/claude.rs).',
  'codex/permission': 'Codex approval menus were never captured; no gate recognizer.',
  'codex/plan_approval':
    'Plan mode is entered for request_user_input; its exit dialog was never captured.',
  'gemini/question':
    'gemini_multi_choice.screen is constructed from the source, not captured (golden-screens/README.md).',
  'gemini/plan_approval': 'enter_plan_mode is in agent-requests/gemini*/; no capture.',
  'qwen/question':
    'The qwen_single_choice frame is a layout typed into the test, not a byte capture.',
  'qwen/plan_approval': 'exit_plan_mode is in agent-requests/qwen/0.14.5/tools.json; no capture.',
  'grok/question':
    'The grok_single_choice frame is a layout typed into the test (grok 0.2.82), not a byte capture.',
  'opencode/question':
    'The question tool is gone from opencode 1.14.35 and 1.18.12 (agent-requests/opencode/); never captured.',
  'opencode/permission':
    'The opencode_permission_dialog_approval frame is a layout typed into the test, not a byte capture.',
  'copilot/question': NO_SUCH_PROMPT,
  'copilot/permission':
    'The copilot_numbered_tool_approval frame is a layout typed into the test, not a byte capture.',
  'cursor-cli/question': NO_SUCH_PROMPT,
  'amp/question': NO_SUCH_PROMPT,
  'agy/question': NO_SUCH_PROMPT,
  'goose/question': 'Goose asks through a schema-form elicitation; no terminal capture.',
  'goose/permission':
    'The goose_tool_confirmation_dialog frame is a layout typed into the test, not a byte capture.',
  'zcode/plan_approval': 'ExitPlanMode is in agent-requests/zcode/0.18.0/tools.json; no capture.',
  'muse/question':
    'request_user_input is in agent-requests/muse/1.4.8/tools.json; no capture (Muse has no question axis yet).',
};

export const PROMPT_FIXTURE_GAPS: PromptFixtureGap[] = PROMPT_PARITY_AGENTS.flatMap(agent =>
  PROMPT_PARITY_KINDS.filter(
    kind => !CAPTURED_PROMPTS.some(p => p.agent === agent && p.kind === kind),
  ).map(kind => ({
    agent,
    kind,
    reason:
      GAP_REASONS[`${agent}/${kind}`] ??
      (agent === 'cursor-gui' || agent === 'antigravity' ? GUI_AGENT : NOT_CAPTURED),
  })),
);
