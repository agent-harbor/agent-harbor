/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Tests for scripts/verify-docs-sandbox-reference.mjs, the check that keeps the
// sandboxing pages of docs.agent-harbor.com in step with the CLI and
// configuration code. Each negative case is a page fragment the check must
// refuse; each positive case one it must accept. They run against the real
// clap and config sources of this tree, so a renamed flag shows up here too.
//
// Run: node --test tests/docs_sandbox_reference_test.mjs
// Each test writes its findings to its own log file under
// $TMPDIR/docs-sandbox-reference-tests/ and prints the path on failure.

import assert from 'node:assert/strict';
import { mkdir, writeFile } from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { before, test } from 'node:test';

import {
  FORBIDDEN_CLAIMS,
  checkPage,
  loadReference,
  profileKeys,
  tomlKeys,
} from '../scripts/verify-docs-sandbox-reference.mjs';

const logDir = path.join(os.tmpdir(), 'docs-sandbox-reference-tests');
let ref;

before(async () => {
  await mkdir(logDir, { recursive: true });
  ref = await loadReference();
});

/** Run the check on `mdx`, log the findings, and return them. */
async function run(name, mdx) {
  const findings = checkPage(mdx, ref, name);
  const log = path.join(logDir, `${name}.log`);
  await writeFile(log, `${findings.join('\n')}\n`);
  return { findings, log };
}

const fence = (lang, body) => `\`\`\`${lang}\n${body}\n\`\`\`\n`;

test('accepts current ah sandbox flags, launcher flags and keys', async () => {
  const mdx = [
    fence(
      'bash',
      [
        'ah sandbox --mode static --allow-network yes --memory-max 2G -- npm test',
        'ah sandbox --sandbox-profile default-tight --print-sandbox-spec -- true',
        'ah sandbox --via-daemon --ttl 600 --job-name ci-1 --label pool=ci -- make',
        'ah claude --allow-dynamic-domains --sandbox-profile default-tight "fix the build"',
        'ah codex --no-sandbox -- --full-auto',
        'ah goose --mount-rw ~/.cache/goose --pids-max 2048',
      ].join('\n'),
    ),
    fence(
      'toml',
      [
        '[sandbox]',
        'mode = "static"',
        'rw-paths = ["~/.cargo/registry"]',
        '',
        '[sandbox.limits]',
        'memory-max = "8G"',
        '',
        '[sandbox-profiles.ci]',
        'extends = "default-tight"',
        'network = "allowlist"',
        'egress-allowlist = ["registry.npmjs.org"]',
        'limits = { memory-max = "4G", pids-max = 512 }',
        '',
        '[network]',
        'allow-dynamic-domains = true',
      ].join('\n'),
    ),
    'Set `AH_SANDBOX_PROFILE` or pass `--sandbox-profile`; Codex has `--full-auto`.',
  ].join('\n');
  const { findings, log } = await run('accepts-current', mdx);
  assert.deepEqual(findings, [], `unexpected findings, see ${log}`);
});

test('refuses a flag ah sandbox does not define', async () => {
  const { findings, log } = await run(
    'refuses-unknown-sandbox-flag',
    fence('bash', 'ah sandbox --allow-internet yes -- curl https://example.com'),
  );
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /ah sandbox: --allow-internet is not a flag/);
});

test('checks only the flags before a lone --', async () => {
  const { findings, log } = await run(
    'ignores-after-double-dash',
    fence('bash', 'ah sandbox -- some-tool --not-an-ah-flag'),
  );
  assert.deepEqual(findings, [], `see ${log}`);
});

test('refuses an internal (hidden) flag in an example', async () => {
  const { findings, log } = await run(
    'refuses-hidden-flag',
    fence('bash', 'ah sandbox --resolved-sandbox-spec /tmp/spec.json -- true'),
  );
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /internal \(hidden\) flag/);
});

test('refuses the deprecated --sandbox-type and ah sandbox --type in examples', async () => {
  const { findings, log } = await run(
    'refuses-deprecated',
    fence('bash', 'ah claude --sandbox-type local\nah sandbox --type local -- true'),
  );
  assert.equal(findings.filter(f => /deprecated spelling/.test(f)).length, 2, `see ${log}`);
});

test('follows backslash continuations', async () => {
  const { findings, log } = await run(
    'continuations',
    fence('bash', 'ah sandbox --mode static \\\n  --bogus-flag 1 -- true'),
  );
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /--bogus-flag/);
});

test('refuses an inline flag no ah command defines', async () => {
  const { findings, log } = await run(
    'refuses-inline-unknown',
    'Pass `--sandbox-isolation strict` to harden it.',
  );
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /--sandbox-isolation is not a flag of any ah command/);
});

test('skips an inline command line of a third-party agent, not an ah one', async () => {
  const { findings, log } = await run(
    'skips-third-party-inline',
    'Check `claude --version` and `goose --version`; `ah claude --version-bogus` is wrong.',
  );
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /--version-bogus is not a flag of any ah command/);
});

test('refuses unknown [sandbox], [sandbox.limits] and profile keys', async () => {
  const mdx = fence(
    'toml',
    [
      '[sandbox]',
      'allow-internet = true',
      '[sandbox.limits]',
      'disk-max = "10G"',
      '[sandbox-profiles.x]',
      'egress = ["a.example"]',
      'limits = { swap-max = "0" }',
    ].join('\n'),
  );
  const { findings, log } = await run('refuses-unknown-keys', mdx);
  assert.equal(findings.length, 4, `see ${log}`);
  assert.match(findings.join('\n'), /allow-internet is not a key of \[sandbox\]/);
  assert.match(findings.join('\n'), /disk-max is not a key of \[sandbox.limits\]/);
  assert.match(findings.join('\n'), /egress is not a key of \[sandbox-profiles.\*\]/);
  assert.match(findings.join('\n'), /limits.swap-max is not a key of \[sandbox-profiles.\*\]/);
});

test('refuses a TOML table the check does not verify', async () => {
  const { findings, log } = await run(
    'refuses-unverified-table',
    fence('toml', '[sandbox.writable_paths]\npaths = ["~/.cargo"]'),
  );
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /not one this checker verifies/);
});

test('refuses an AH_SANDBOX_ variable ah does not read', async () => {
  const { findings, log } = await run('refuses-unknown-env', 'Set `AH_SANDBOX_ALLOW_INTERNET=1`.');
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /AH_SANDBOX_ALLOW_INTERNET is not a variable/);
});

test('refuses references to internal material', async () => {
  const { findings, log } = await run(
    'refuses-internal-references',
    'See [the spec](https://github.com/agent-harbor/agent-harbor/blob/main/specs/CLI/sandbox.md).',
  );
  assert.equal(findings.length, 1, `see ${log}`);
  assert.match(findings[0], /internal material/);
});

test('reads the profile keys from parse_setting, not the overrides values', () => {
  const keys = profileKeys(`
fn parse_setting(key: &str, value: &Value) -> Result<Setting, FieldError> {
    Ok(match key {
        "kind" => Setting::Kind(x),
        "overrides" => match v {
            "any" => 1,
            "tighten-only" => 2,
        },
        "debug" | "vm" => Setting::Flag(y),
        _ => return Err(e),
    })
}`);
  assert.deepEqual([...keys].sort(), ['debug', 'kind', 'overrides', 'vm']);
});

test('reads inline tables and dotted keys from TOML', () => {
  assert.deepEqual(
    tomlKeys('[sandbox-profiles.a]\nlimits = { memory-max = "1G", pids-max = 9 }\nkind = "local"'),
    [
      { table: 'sandbox-profiles.a', key: 'limits.memory-max', line: 2 },
      { table: 'sandbox-profiles.a', key: 'limits.pids-max', line: 2 },
      { table: 'sandbox-profiles.a', key: 'kind', line: 3 },
    ],
  );
});

// Negative controls for FORBIDDEN_CLAIMS: the wording the pages once used,
// one sentence per entry, wrapped where the page wrapped it. Each must be
// refused by exactly the entry it is listed under.
const OLD_CLAIMS = [
  '| Linux    | user, mount, PID, network and IPC namespaces; cgroups v2; seccomp; nftables |',
  '| Windows  | AppContainer and Job Objects |',
  'macOS uses Seatbelt profiles and Windows uses AppContainer. Both hide the credential\npaths, and offer no network.',
  'They apply the filesystem modes, and offer no network or unrestricted network.',
  '| Hidden credential paths             | Yes   | Yes   | Yes     |',
  'By default the sandbox has no outbound network: its processes reach their own loopback\nonly.',
  'A filesystem, network or nesting setting a platform cannot enforce is refused before\nanything starts.',
  '- The cgroup filesystem is read-only, so a nested runtime runs without cgroup management.',
  "QEMU runs with user-mode networking. Today `ah sandbox` keeps the host's `/dev`, so\n`/dev/kvm` is reachable.",
  '- **Rootless Podman inside the sandbox**, for images whose processes stay root.',
  '| CPU quota | `--cpu-max` | none: CPU is shared by weight |',
  "- **Protected configuration.** Agent Harbor's configuration is read-only inside the\n  sandbox.",
  "The sandbox hides the host's Docker socket, the root-run Podman socket and the other daemons.",
  '| `--seccomp <BOOL>`      | no effect; dynamic mode (`--mode dynamic`) sets it |',
  'Agents run in isolated environments across Linux, macOS, and Windows where they cannot:',
  '- **Read-only baseline** — Host filesystem is protected',
];

test('every forbidden claim has a negative control', () => {
  assert.equal(OLD_CLAIMS.length, FORBIDDEN_CLAIMS.length);
});

for (const [i, sentence] of OLD_CLAIMS.entries()) {
  test(`refuses the old wording of forbidden claim ${i + 1}`, async () => {
    const { findings, log } = await run(`forbidden-claim-${i + 1}`, `${sentence}\n`);
    const claims = findings.filter(f => f.includes('unsupported sandbox claim'));
    assert.ok(claims.length >= 1, `no finding for: ${sentence}; see ${log}`);
    assert.ok(
      claims.some(f => f.endsWith(FORBIDDEN_CLAIMS[i].why)),
      `entry ${i + 1} did not fire; see ${log}`,
    );
  });
}

test('accepts the corrected wording of the forbidden claims', async () => {
  const mdx = [
    '| Linux    | user, mount, PID, network, IPC and UTS namespaces; cgroups v2; nftables |',
    '| Windows  | Detours interposition hooks inside each sandboxed process, and a session Job Object |',
    'Windows uses Detours interposition hooks inside each sandboxed process, and a session',
    'Job Object that ends every process of the session with it. The Job Object sets no memory,',
    'process or CPU limit.',
    '| Hidden credential paths | Yes | `ah sandbox` only | No |',
    '| `static` and `dynamic` modes | Yes | No | No |',
    '- In `static` mode the cgroup filesystem is read-only, so a nested runtime runs without',
    '  cgroup management.',
    'and in `static` mode its cgroup filesystem is read-only, so run each container',
    "Today `ah sandbox` and agent launches keep the host's `/dev`.",
    '- **Rootless Podman under `ah sandbox`**, for images whose processes stay root.',
    '| `--seccomp <BOOL>`      | no effect |',
    'Off Linux, five settings are refused before anything starts.',
    '- **Protected user configuration.** Your user configuration is read-only.',
    'Agents run in a sandbox on Linux, macOS and Windows. On Linux, by default, they cannot:',
  ].join('\n');
  const { findings, log } = await run('forbidden-claims-corrected', `${mdx}\n`);
  assert.deepEqual(findings, [], `see ${log}`);
});
