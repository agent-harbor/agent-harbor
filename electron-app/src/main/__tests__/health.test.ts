/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the Health page's main-process contract (`src/main/health/health-model.ts`,
 * M9 / HLTH-AREQ3; `specs/Agent-Harbor-GUI.md` § "Health Page").
 *
 * Mock justification: the `ah` command runner is replaced by a scripted fake
 * (`ScriptedRunner`) that answers each argv with a canned exit status and stdout. The
 * contract under test is what the main process sends (the argv, `--json --yes`, the
 * re-check) and how it reads the reply (validation, field filtering, the state each
 * outcome maps to, the timeout and kill). A real `ah health` would read this host's
 * grants, daemon and proxy CAs, and on a Mac would raise the TCC prompt, so it cannot
 * run in a hermetic test. The JSON shapes the fakes print are the ones the GA8 Rust code
 * emits (`crates/ah-cli/src/health/checks.rs`, `grant_fix.rs`, `daemon_fix.rs`,
 * `proxy_trust/repair.rs`) and are pinned by `crates/ah-cli/tests/health_registry_json.rs`.
 * Every path, token, account name and host in the fixtures is an invented value.
 */

import { expect, test } from '@playwright/test';

import {
  type CommandResult,
  type RunningCommand,
  HEALTH_COMMAND_TIMEOUT_MS,
  HEALTH_FIX_ACTIONS,
  HealthController,
  parseHealthReply,
  toRendererIssue,
} from '../health/health-model';

const AH = '/opt/invented/ah';

/** One scripted answer: an exit status with stdout, a spawn failure, or no exit at all. */
type Answer = { code: number; stdout: string } | { spawnFailed: string } | 'hang';

/**
 * Answers `ah` invocations from a script keyed by the argv (joined with spaces). A key
 * with several answers gives them in order and then repeats the last one. Records every
 * spawn and every kill so tests can assert the exact argv and the kill.
 */
class ScriptedRunner {
  readonly calls: { program: string; args: string[] }[] = [];
  kills = 0;
  private readonly script = new Map<string, Answer[]>();

  constructor(entries: [string, Answer | Answer[]][]) {
    for (const [key, answers] of entries) {
      this.script.set(key, Array.isArray(answers) ? [...answers] : [answers]);
    }
  }

  start = (program: string, args: readonly string[]): RunningCommand => {
    this.calls.push({ program, args: [...args] });
    const key = args.join(' ');
    const queue = this.script.get(key);
    const answer = queue ? (queue.length > 1 ? queue.shift()! : queue[0]) : undefined;
    if (answer === undefined) {
      throw new Error(`unscripted ah invocation: ${key}`);
    }
    if (answer === 'hang') {
      return {
        done: new Promise<CommandResult>(() => undefined),
        kill: () => {
          this.kills += 1;
        },
      };
    }
    if ('spawnFailed' in answer) {
      return {
        done: Promise.resolve({ kind: 'spawn-failed', reason: answer.spawnFailed }),
        kill: () => undefined,
      };
    }
    return {
      done: Promise.resolve({ kind: 'exited', code: answer.code, stdout: answer.stdout }),
      kill: () => undefined,
    };
  };
}

// Invented issue fixtures. Summaries and details are what the GA8 registry writes.
const ACCESSIBILITY_ISSUE = {
  id: 'desktop.accessibility-grant-missing',
  severity: 'error',
  summary: 'Agent Harbor does not have the Accessibility permission.',
  detail: 'Run `ah health fix-accessibility`, then switch on Agent Harbor in System Settings.',
  fix: {
    action: 'fix-accessibility',
    argv: ['ah', 'health', 'fix-accessibility'],
    interactive: true,
    privileged: false,
  },
};

const SCREEN_ISSUE = {
  id: 'desktop.screen-recording-grant-missing',
  severity: 'error',
  summary: 'Agent Harbor does not have the Screen Recording permission.',
  fix: {
    action: 'fix-screen-recording',
    argv: ['ah', 'health', 'fix-screen-recording'],
    interactive: true,
    privileged: false,
  },
};

const DAEMON_MISMATCH_ISSUE = {
  id: 'daemon.build-mismatch',
  severity: 'error',
  summary: 'The Agent Harbor daemon is running another build.',
  fix: {
    action: 'fix-daemon',
    argv: ['ah', 'health', 'fix-daemon'],
    interactive: true,
    privileged: false,
  },
};

const DAEMON_UNREACHABLE_ISSUE = {
  id: 'daemon.unreachable',
  severity: 'warning',
  summary: 'The Agent Harbor daemon does not answer on its control socket.',
};

const PROXY_ISSUE = {
  id: 'proxy-trust.local.not-trusted',
  severity: 'warning',
  summary: 'The local proxy CA is not trusted.',
  fix: {
    action: 'fix-proxy-trust',
    argv: ['ah', 'health', 'fix-proxy-trust'],
    interactive: true,
    privileged: true,
  },
};

function reply(issues: unknown[], checks: unknown[] = []): string {
  return JSON.stringify({ schemaVersion: 1, checks, issues });
}

const OK_REPLY = reply([]);

/** Each fix action's JSON when the fix succeeds, as GA8 prints it. */
const SUCCESS_JSON: Record<string, string> = {
  'fix-accessibility': JSON.stringify({
    grant: 'accessibility',
    applicable: true,
    before: 'denied',
    after: 'granted',
    outcome: 'granted',
    holder: 'Agent Harbor',
    restart_required: false,
    changes: [{ action: 'raise-accessibility-prompt', outcome: 'done' }],
    next_steps: [],
  }),
  'fix-screen-recording': JSON.stringify({
    grant: 'screen-recording',
    applicable: true,
    before: 'denied',
    after: 'granted',
    outcome: 'granted',
    holder: 'Agent Harbor',
    restart_required: false,
    changes: [{ action: 'raise-screen-recording-prompt', outcome: 'done' }],
    next_steps: [],
  }),
  'fix-daemon': JSON.stringify({
    action: 'fix-daemon',
    before: 'other',
    eligible_before: true,
    outcome: 'restarted',
    changes: [{ action: 'restart-daemon', outcome: 'done' }],
    next_steps: [],
  }),
  'fix-proxy-trust': JSON.stringify({
    checks: [],
    changes: [{ ca: 'local', sha256: null, action: 'trust', outcome: 'done' }],
  }),
};

/** The issue and the check each fix action repairs. */
const FIX_CASES = [
  { action: 'fix-accessibility', issue: ACCESSIBILITY_ISSUE, check: 'desktop' },
  { action: 'fix-screen-recording', issue: SCREEN_ISSUE, check: 'desktop' },
  { action: 'fix-daemon', issue: DAEMON_MISMATCH_ISSUE, check: 'daemon' },
  { action: 'fix-proxy-trust', issue: PROXY_ISSUE, check: 'proxy-trust' },
] as const;

function controllerWith(
  runner: ScriptedRunner,
  extra: { timeoutMs?: number } = {},
): HealthController {
  return new HealthController({
    ahBinary: AH,
    appVersion: '0.0.0-test',
    start: runner.start,
    ...extra,
  });
}

/** Secret-shaped values in the fixtures. Invented, and never allowed to reach the renderer. */
const HOSTILE_SECRETS = [
  'sk-test-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
  'AhUiToken invented-token-value-0123456789abcdef',
  'Bearer invented-bearer-0123456789abcdefghijk',
  'alice.invented@example.test',
  '/home/invented-user/.config/agent-harbor/keys/device-ca.key',
];

test.describe('HLTH-AREQ3 main-process health contract', () => {
  test('the reply is read as the GA8 contract: schemaVersion 1, issues with a fix', () => {
    const parsed = parseHealthReply(
      reply([ACCESSIBILITY_ISSUE], [{ id: 'desktop', status: 'failed' }]),
    );
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.issues.map(issue => issue.id)).toEqual([ACCESSIBILITY_ISSUE.id]);
    expect(toRendererIssue(parsed.issues[0]!).fix).toEqual({
      action: 'fix-accessibility',
      interactive: true,
    });
  });

  test('the renderer receives only the allow-listed fields of an issue', () => {
    const hostile = {
      ...ACCESSIBILITY_ISSUE,
      privileged: true,
      path: '/home/invented-user/key.pem',
      account: 'alice.invented@example.test',
      fix: { ...ACCESSIBILITY_ISSUE.fix, privileged: true },
    };
    const parsed = parseHealthReply(
      JSON.stringify({
        schemaVersion: 1,
        checks: [],
        issues: [hostile],
        binaryPath: AH,
        token: 'x',
      }),
    );
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const rendered = toRendererIssue(parsed.issues[0]!);
    expect(Object.keys(rendered).sort()).toEqual(['detail', 'fix', 'id', 'severity', 'summary']);
    expect(Object.keys(rendered.fix!).sort()).toEqual(['action', 'interactive']);
  });

  test('a fix action outside the allow-list is refused: the issue stays, without a button', () => {
    const issue = {
      id: 'desktop.something-else',
      severity: 'error',
      summary: 'Something else.',
      fix: {
        action: 'fix-everything',
        argv: ['ah', 'health', 'fix-everything'],
        interactive: false,
      },
    };
    const parsed = parseHealthReply(reply([issue]));
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.issues).toHaveLength(1);
    expect(toRendererIssue(parsed.issues[0]!).fix).toBeUndefined();
  });

  test('a fix whose argv is not `ah health <action>` is refused', () => {
    const issue = {
      ...ACCESSIBILITY_ISSUE,
      fix: { ...ACCESSIBILITY_ISSUE.fix, argv: ['sh', '-c', 'rm -rf ~'] },
    };
    const parsed = parseHealthReply(reply([issue]));
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(toRendererIssue(parsed.issues[0]!).fix).toBeUndefined();
  });

  test('a fix whose argv names another action than its own is refused', () => {
    // An allow-listed action, but not the one this issue's fix is: the argv must match.
    const issue = {
      ...ACCESSIBILITY_ISSUE,
      fix: { ...ACCESSIBILITY_ISSUE.fix, argv: ['ah', 'health', 'fix-daemon'] },
    };
    const parsed = parseHealthReply(reply([issue]));
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(toRendererIssue(parsed.issues[0]!).fix).toBeUndefined();
  });

  test('every allow-listed action is one the GA8 registry emits', () => {
    expect([...HEALTH_FIX_ACTIONS].sort()).toEqual([
      'fix-accessibility',
      'fix-daemon',
      'fix-proxy-trust',
      'fix-screen-recording',
    ]);
  });

  test('strings are capped and control characters removed', () => {
    const long = 'x'.repeat(10_000);
    const parsed = parseHealthReply(
      reply([
        { id: 'desktop.long', severity: 'info', summary: `${long}\u0007\u001b[31m`, detail: long },
      ]),
    );
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const rendered = toRendererIssue(parsed.issues[0]!);
    expect(rendered.summary.length).toBeLessThanOrEqual(300);
    expect(rendered.detail!.length).toBeLessThanOrEqual(1000);
    expect(rendered.summary).not.toContain('\u0007');
    expect(rendered.summary).not.toContain('\u001b');
  });

  test('an issue id that is not a plain id is dropped', () => {
    const parsed = parseHealthReply(
      reply([{ id: 'desktop accessibility/../../x', severity: 'error', summary: 'Bad id.' }]),
    );
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    expect(parsed.issues).toEqual([]);
  });

  test('secret-shaped values, paths and e-mail addresses are redacted from the text', () => {
    const parsed = parseHealthReply(
      reply([
        {
          id: 'proxy-trust.local.key-in-file',
          severity: 'warning',
          summary: `Key at ${HOSTILE_SECRETS[4]} uses ${HOSTILE_SECRETS[0]}`,
          detail: `${HOSTILE_SECRETS[1]} ${HOSTILE_SECRETS[2]} owner ${HOSTILE_SECRETS[3]}`,
        },
      ]),
    );
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const serialized = JSON.stringify(toRendererIssue(parsed.issues[0]!));
    for (const secret of HOSTILE_SECRETS) {
      expect(serialized).not.toContain(secret);
    }
    expect(serialized).toContain('[redacted]');
  });

  test('short paths are redacted too, not only long ones', () => {
    // Short enough that the long-token rule does not catch them: only the path rule does.
    const parsed = parseHealthReply(
      reply([
        {
          id: 'proxy-trust.local.short-path',
          severity: 'warning',
          summary: 'Key at /tmp/k.pem and ~/ssh.key',
          detail: 'See /var/x',
        },
      ]),
    );
    expect(parsed.ok).toBe(true);
    if (!parsed.ok) return;
    const issue = toRendererIssue(parsed.issues[0]!);
    expect(issue.summary).not.toContain('/tmp/k.pem');
    expect(issue.summary).not.toContain('~/ssh.key');
    expect(issue.detail).not.toContain('/var/x');
  });

  test('output that is not JSON, or has another schema version, is not a reply', () => {
    expect(parseHealthReply('not json at all').ok).toBe(false);
    expect(parseHealthReply(JSON.stringify({ schemaVersion: 2, issues: [] })).ok).toBe(false);
    expect(parseHealthReply(JSON.stringify({ schemaVersion: 1, issues: 'nope' })).ok).toBe(false);
  });
});

test.describe('HLTH-AREQ3 snapshot of `ah health --checks all --json`', () => {
  test('the snapshot runs the registry checks with --json and nothing else', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: OK_REPLY }],
    ]);
    const snapshot = await controllerWith(runner).snapshot();
    expect(snapshot.status).toBe('ok');
    expect(snapshot.appVersion).toBe('0.0.0-test');
    expect(runner.calls).toEqual([{ program: AH, args: ['health', '--checks', 'all', '--json'] }]);
  });

  test('a daemon of another build, or an unreachable daemon, still lists its issues', async () => {
    const runner = new ScriptedRunner([
      [
        'health --checks all --json',
        {
          code: 0,
          stdout: reply(
            [DAEMON_MISMATCH_ISSUE, DAEMON_UNREACHABLE_ISSUE],
            [{ id: 'daemon', status: 'failed' }],
          ),
        },
      ],
    ]);
    const snapshot = await controllerWith(runner).snapshot();
    expect(snapshot.status).toBe('ok');
    expect(snapshot.issues.map(issue => issue.id)).toEqual([
      'daemon.build-mismatch',
      'daemon.unreachable',
    ]);
    expect(snapshot.issues[0]!.fix).toEqual({ action: 'fix-daemon', interactive: true });
    expect(snapshot.issues[1]!.fix).toBeUndefined();
  });

  test('a binary that cannot be run gives one synthetic issue with the reason and the version', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { spawnFailed: 'spawn /opt/invented/ah ENOENT' }],
    ]);
    const snapshot = await controllerWith(runner).snapshot();
    expect(snapshot.status).toBe('cli-unavailable');
    expect(snapshot.appVersion).toBe('0.0.0-test');
    expect(snapshot.issues).toHaveLength(1);
    expect(snapshot.issues[0]!.id).toBe('health.cli-unavailable');
    expect(snapshot.issues[0]!.summary).toBe("Agent Harbor's command-line tool could not be run");
    expect(snapshot.issues[0]!.detail).toContain('ENOENT');
  });

  test('output that is not a valid reply gives the synthetic issue, never an empty page', async () => {
    const runner = new ScriptedRunner([['health --checks all --json', { code: 0, stdout: '{' }]]);
    const snapshot = await controllerWith(runner).snapshot();
    expect(snapshot.status).toBe('cli-unavailable');
    expect(snapshot.issues.map(issue => issue.id)).toEqual(['health.cli-unavailable']);
  });

  test('a hostile reply never sends a secret-shaped value to the renderer', async () => {
    const runner = new ScriptedRunner([
      [
        'health --checks all --json',
        {
          code: 0,
          stdout: JSON.stringify({
            schemaVersion: 1,
            checks: [],
            issues: [
              {
                id: 'proxy-trust.remote.key-in-file',
                severity: 'warning',
                summary: `CA key kept in ${HOSTILE_SECRETS[4]} with ${HOSTILE_SECRETS[0]}`,
                detail: HOSTILE_SECRETS.join(' '),
                token: HOSTILE_SECRETS[1],
              },
            ],
            webui_token: HOSTILE_SECRETS[2],
          }),
        },
      ],
    ]);
    const snapshot = await controllerWith(runner).snapshot();
    const serialized = JSON.stringify(snapshot);
    for (const secret of HOSTILE_SECRETS) {
      expect(serialized).not.toContain(secret);
    }
  });
});

test.describe('HLTH-AREQ3 Fix action invokes `ah health fix-*` with --json --yes', () => {
  for (const fixCase of FIX_CASES) {
    test(`${fixCase.action} runs the expected argv, parses its JSON and re-checks its check`, async () => {
      const runner = new ScriptedRunner([
        ['health --checks all --json', { code: 0, stdout: reply([fixCase.issue]) }],
        [
          `health ${fixCase.action} --json --yes`,
          { code: 0, stdout: SUCCESS_JSON[fixCase.action]! },
        ],
        [`health --checks ${fixCase.check} --json`, { code: 0, stdout: reply([]) }],
      ]);
      const controller = controllerWith(runner);
      await controller.snapshot();

      const result = await controller.fix(fixCase.issue.id);

      expect(result.state).toBe('succeeded');
      expect(runner.calls[1]).toEqual({
        program: AH,
        args: ['health', fixCase.action, '--json', '--yes'],
      });
      expect(runner.calls[2]).toEqual({
        program: AH,
        args: ['health', '--checks', fixCase.check, '--json'],
      });
      expect(runner.calls).toHaveLength(3);
    });
  }

  test('an issue that is still reported after a successful fix is a failure', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([ACCESSIBILITY_ISSUE]) }],
      [
        'health fix-accessibility --json --yes',
        { code: 0, stdout: SUCCESS_JSON['fix-accessibility']! },
      ],
      ['health --checks desktop --json', { code: 0, stdout: reply([ACCESSIBILITY_ISSUE]) }],
    ]);
    const controller = controllerWith(runner);
    await controller.snapshot();
    const result = await controller.fix(ACCESSIBILITY_ISSUE.id);
    expect(result.state).toBe('failed');
    expect(result.reason).toBe('still-reported');
  });

  test('needs-user-action is reported with the next steps the command printed', async () => {
    const stdout = JSON.stringify({
      grant: 'accessibility',
      applicable: true,
      before: 'not-determined',
      after: 'not-determined',
      outcome: 'needs-user-action',
      holder: 'Agent Harbor',
      restart_required: false,
      changes: [{ action: 'raise-accessibility-prompt', outcome: 'done' }],
      next_steps: [
        'Switch on Agent Harbor in System Settings → Privacy & Security → Accessibility.',
      ],
    });
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([ACCESSIBILITY_ISSUE]) }],
      ['health fix-accessibility --json --yes', { code: 1, stdout }],
    ]);
    const controller = controllerWith(runner);
    await controller.snapshot();
    const result = await controller.fix(ACCESSIBILITY_ISSUE.id);
    expect(result.state).toBe('needs-user-action');
    expect(result.nextSteps).toEqual([
      'Switch on Agent Harbor in System Settings → Privacy & Security → Accessibility.',
    ]);
    expect(runner.calls).toHaveLength(2);
  });

  test('a non-zero exit with a failed change is failed, with no raw output in the result', async () => {
    const stdout = JSON.stringify({
      grant: 'screen-recording',
      applicable: true,
      before: 'denied',
      after: 'denied',
      outcome: 'failed',
      changes: [
        { action: 'raise-screen-recording-prompt', outcome: 'failed', detail: 'request failed' },
      ],
      next_steps: [],
    });
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([SCREEN_ISSUE]) }],
      ['health fix-screen-recording --json --yes', { code: 1, stdout }],
    ]);
    const controller = controllerWith(runner);
    await controller.snapshot();
    const result = await controller.fix(SCREEN_ISSUE.id);
    expect(result.state).toBe('failed');
    expect(result.reason).toBe('change-failed');
    expect(JSON.stringify(result)).not.toContain('"changes"');
  });

  test('proxy trust that needs the user at the Mac is needs-user-action', async () => {
    const stdout = JSON.stringify({
      checks: [],
      changes: [
        {
          ca: 'local',
          sha256: null,
          action: 'trust',
          outcome: 'failed',
          reason: 'needs-console-user',
        },
      ],
    });
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([PROXY_ISSUE]) }],
      ['health fix-proxy-trust --json --yes', { code: 1, stdout }],
    ]);
    const controller = controllerWith(runner);
    await controller.snapshot();
    expect((await controller.fix(PROXY_ISSUE.id)).state).toBe('needs-user-action');
  });

  test('output that does not parse is failed, and the raw output is not returned', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([DAEMON_MISMATCH_ISSUE]) }],
      [
        'health fix-daemon --json --yes',
        {
          code: 0,
          stdout: 'Restarting the daemon, token=sk-test-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
        },
      ],
    ]);
    const controller = controllerWith(runner);
    await controller.snapshot();
    const result = await controller.fix(DAEMON_MISMATCH_ISSUE.id);
    expect(result.state).toBe('failed');
    expect(result.reason).toBe('unparsable-output');
    expect(JSON.stringify(result)).not.toContain('sk-test-');
  });

  test('a fix that does not finish within the timeout is killed and reported failed', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([DAEMON_MISMATCH_ISSUE]) }],
      ['health fix-daemon --json --yes', 'hang'],
    ]);
    const controller = controllerWith(runner, { timeoutMs: 10 });
    await controller.snapshot();
    const result = await controller.fix(DAEMON_MISMATCH_ISSUE.id);
    expect(result.state).toBe('failed');
    expect(result.reason).toBe('timed-out');
    expect(runner.kills).toBe(1);
  });

  test('the spec timeout is 120 seconds', () => {
    expect(HEALTH_COMMAND_TIMEOUT_MS).toBe(120_000);
  });

  test('a fix for an issue the last reply did not name is refused without a spawn', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: OK_REPLY }],
    ]);
    const controller = controllerWith(runner);
    await controller.snapshot();
    const result = await controller.fix('desktop.accessibility-grant-missing');
    expect(result.state).toBe('failed');
    expect(result.reason).toBe('unknown-issue');
    expect(runner.calls).toHaveLength(1);
  });

  test('an action outside the allow-list is refused without a spawn', async () => {
    const issue = {
      id: 'desktop.something-else',
      severity: 'error',
      summary: 'Something else.',
      fix: {
        action: 'fix-everything',
        argv: ['ah', 'health', 'fix-everything'],
        interactive: false,
      },
    };
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([issue]) }],
    ]);
    const controller = controllerWith(runner);
    await controller.snapshot();
    const result = await controller.fix('desktop.something-else');
    expect(result.state).toBe('failed');
    expect(result.reason).toBe('unknown-issue');
    expect(runner.calls).toHaveLength(1);
  });

  test('at most one fix runs per issue at a time', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([DAEMON_MISMATCH_ISSUE]) }],
      ['health fix-daemon --json --yes', 'hang'],
    ]);
    const controller = controllerWith(runner, { timeoutMs: 20 });
    await controller.snapshot();
    const first = controller.fix(DAEMON_MISMATCH_ISSUE.id);
    const second = await controller.fix(DAEMON_MISMATCH_ISSUE.id);
    expect(second.state).toBe('failed');
    expect(second.reason).toBe('already-running');
    expect(runner.calls.filter(call => call.args[1] === 'fix-daemon')).toHaveLength(1);
    expect((await first).reason).toBe('timed-out');
  });

  test('interactive fixes run one at a time', async () => {
    const runner = new ScriptedRunner([
      [
        'health --checks all --json',
        { code: 0, stdout: reply([ACCESSIBILITY_ISSUE, SCREEN_ISSUE]) },
      ],
      ['health fix-accessibility --json --yes', 'hang'],
      [
        'health fix-screen-recording --json --yes',
        { code: 0, stdout: SUCCESS_JSON['fix-screen-recording']! },
      ],
    ]);
    const controller = controllerWith(runner, { timeoutMs: 20 });
    await controller.snapshot();
    const first = controller.fix(ACCESSIBILITY_ISSUE.id);
    const second = await controller.fix(SCREEN_ISSUE.id);
    expect(second.state).toBe('failed');
    expect(second.reason).toBe('another-fix-running');
    expect((await first).reason).toBe('timed-out');
    expect(runner.calls.some(call => call.args[1] === 'fix-screen-recording')).toBe(false);
  });

  test('a snapshot carries no argv and no binary path for the renderer to name', async () => {
    const runner = new ScriptedRunner([
      ['health --checks all --json', { code: 0, stdout: reply([ACCESSIBILITY_ISSUE]) }],
    ]);
    const snapshot = await controllerWith(runner).snapshot();
    const serialized = JSON.stringify(snapshot);
    expect(serialized).not.toContain(AH);
    expect(serialized).not.toContain('argv');
  });
});
