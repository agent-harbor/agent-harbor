// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Node.js workload for the deny-risky seccomp filter
// (sandbox_seccomp::build_deny_risky_seccomp_program), run with `node -e` under
// the filter by deny_risky_filter_enforcement.rs.
//
// The filter answers every clone3(2) with ENOSYS, so glibc's pthread_create
// and process creation must fall back to clone(2). Node exercises both on
// start-up (V8 platform and libuv threads) and here: a worker_threads Worker,
// libuv thread-pool work (crypto.pbkdf2), and child processes through
// spawn, spawnSync and execFile. Prints `seccomp=<mode>` from
// /proc/self/status (2 when a filter is installed), then `<label>=ok` or
// `<label>=<error>` per check, and exits 0 unless the probe itself breaks.
'use strict';
const childProcess = require('node:child_process');
const crypto = require('node:crypto');
const fs = require('node:fs');
const { Worker } = require('node:worker_threads');

const mode = /^Seccomp:\s*(\d+)/m.exec(fs.readFileSync('/proc/self/status', 'utf8'));
console.log(`seccomp=${mode ? mode[1] : 'unknown'}`);

async function attempt(label, action) {
  try {
    await action();
    console.log(`${label}=ok`);
  } catch (error) {
    // Report and go on, so one failure does not hide the remaining checks.
    console.log(`${label}=${(error && error.code) || 'error'}: ${error && error.message}`);
  }
}

function worker() {
  return new Promise((resolve, reject) => {
    const thread = new Worker('require("node:worker_threads").parentPort.postMessage(42)', {
      eval: true,
    });
    thread.once('message', value =>
      value === 42 ? resolve() : reject(new Error(`unexpected message ${value}`)),
    );
    thread.once('error', reject);
    thread.once('exit', code => code === 0 || reject(new Error(`worker exited with ${code}`)));
  });
}

function threadpool() {
  // Several jobs at once, so libuv starts more than one pool thread.
  const job = () =>
    new Promise((resolve, reject) =>
      crypto.pbkdf2('password', 'salt', 20000, 32, 'sha256', error =>
        error ? reject(error) : resolve(),
      ),
    );
  return Promise.all([job(), job(), job(), job()]);
}

function spawn() {
  return new Promise((resolve, reject) => {
    const child = childProcess.spawn(process.execPath, ['-e', 'process.exit(7)']);
    child.once('error', reject);
    child.once('exit', code => (code === 7 ? resolve() : reject(new Error(`exit ${code}`))));
  });
}

function spawnSync() {
  const result = childProcess.spawnSync(process.execPath, ['-e', 'process.stdout.write("x")']);
  if (result.error) throw result.error;
  if (result.status !== 0 || result.stdout.toString() !== 'x') {
    throw new Error(`status ${result.status}, output ${JSON.stringify(result.stdout.toString())}`);
  }
}

function execFile(file, args) {
  return new Promise((resolve, reject) =>
    childProcess.execFile(file, args, error => (error ? reject(error) : resolve())),
  );
}

(async () => {
  await attempt('worker', worker);
  await attempt('threadpool', threadpool);
  await attempt('spawn', spawn);
  await attempt('spawn_sync', spawnSync);
  await attempt('exec_file', () => execFile(process.execPath, ['-e', '0']));
  // Resolved on PATH, as an agent's tool calls are.
  await attempt('git', () => execFile('git', ['--version']));
})().catch(error => {
  console.error(error);
  process.exit(1);
});
