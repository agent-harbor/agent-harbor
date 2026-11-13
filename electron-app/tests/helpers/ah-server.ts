/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Spawn a REAL `ah server` for tests that need one.
 *
 * The other helpers here start a mock. Fleet-Connect M6's onboarding endpoints
 * answer from the shared backend — the autostart engine, the enrollment
 * registry, the fleet reconciler — and a mock of those would be a mock of the
 * thing under test, so this starts the real binary instead.
 *
 * The REST listener takes an ephemeral port and publishes it in the PID file,
 * which is how the port is discovered rather than by parsing stdout or
 * guessing a fixed one. See docs/contributors/how-to-solve-test-concurrency-issues.md
 */

import { spawn, type ChildProcess } from 'child_process';
import { mkdirSync, readFileSync, existsSync, realpathSync, mkdtempSync } from 'fs';
import { join } from 'path';

export interface AhServer {
  /** Base URL of the REST listener, e.g. http://127.0.0.1:54321. */
  url: string;
  /** The scoped home this server was given. */
  home: string;
  /** The scoped `AH_HOME` profile. */
  ahHome: string;
  kill: () => void;
}

/** Where the built `ah` binary lives. */
function ahBinary(): string {
  if (process.env.AH_BIN) return process.env.AH_BIN;
  const target = process.env.CARGO_TARGET_DIR;
  if (target) return join(target, 'debug', 'ah');
  return join(process.cwd(), '..', 'target', 'debug', 'ah');
}

/**
 * Start `ah server start` on an ephemeral port, in a scoped home.
 *
 * Everything the server touches is inside a fresh temporary directory, so a
 * test can never read the developer's real profile, session or fleet — and,
 * more importantly, can never write to them. `_AH_TEST_HOME` is set as well as
 * `HOME`, because the autostart engine deliberately resolves the real user's
 * home out of the passwd database and would otherwise file a login item
 * outside the sandbox.
 */
export interface AhServerOptions {
  /**
   * Bind the fleet QUIC listener on this port.
   *
   * Without it the server starts with `--no-access-point-loop` and serves REST
   * only — enough for a machine that just needs the onboarding endpoints, but
   * NOT enough to be a platform other machines enroll with: the enrollment
   * lands over the fleet transport, so a platform started without this shows an
   * unchanged executor roster no matter how many machines sign in to it.
   */
  fleetPort?: number;
  env?: Record<string, string>;
  /**
   * Run in this existing directory instead of a fresh temporary one, so a test
   * can stage files the server must find at startup (a vault's wrapped key,
   * agent shims on `PATH`) under the same `home` / `ah-home` layout. It must
   * be short and canonical, for the reasons given where the default is made.
   */
  root?: string;
}

/** The `home` and `ah-home` directories a server rooted at `root` uses. */
export function ahServerLayout(root: string): { home: string; ahHome: string } {
  return { home: join(root, 'home'), ahHome: join(root, 'ah-home') };
}

export async function spawnAhServer(
  extraEnv: Record<string, string> = {},
  options: AhServerOptions = {},
): Promise<AhServer> {
  // Canonicalized, and that is load-bearing on macOS. The log-directory
  // opener walks each path component with `O_NOFOLLOW` — a hardening measure
  // against a symlinked log path — and `mkdtemp` hands back a path under
  // `/var`, which is a symlink to `/private/var`. Uncanonicalized, the server
  // refuses to start with a bare `Not a directory (os error 20)` naming a
  // directory that plainly exists. The Rust fleet harness canonicalizes for
  // the same reason.
  // Rooted at `/tmp` rather than `os.tmpdir()`, and canonicalized. Both are
  // load-bearing on macOS.
  //
  // Canonical, because the log-directory opener walks each path component with
  // `O_NOFOLLOW` — hardening against a symlinked log path — and the temp path
  // sits behind the `/var` -> `/private/var` symlink. Uncanonicalized, the
  // server refuses to start with a bare `Not a directory` naming a directory
  // that plainly exists.
  //
  // Short, because the server derives Unix socket paths from `HOME`, and
  // `os.tmpdir()` on macOS is `/var/folders/<two long opaque segments>` —
  // enough that `<home>/Library/Caches/io.agentharbor/<id>/acp.sock` exceeds
  // the ~104-byte `SUN_LEN` cap and the listener cannot bind.
  const root = options.root ?? realpathSync(mkdtempSync(join('/tmp', 'ah-e2e-')));
  const { home, ahHome } = ahServerLayout(root);
  // macOS writes logs under ~/Library/Logs; create it so startup does not fail
  // on a home that has never been used.
  mkdirSync(join(home, 'Library', 'Logs'), { recursive: true });
  mkdirSync(ahHome, { recursive: true });

  const socketDir = join(root, 's');
  mkdirSync(socketDir, { recursive: true });
  const pidFile = join(ahHome, 'server.pid');
  const child: ChildProcess = spawn(
    ahBinary(),
    options.fleetPort
      ? ['server', 'start', '--rest-port', '0', '--fleet-listen', `127.0.0.1:${options.fleetPort}`]
      : ['server', 'start', '--rest-port', '0', '--no-access-point-loop'],
    {
      env: {
        ...process.env,
        HOME: home,
        _AH_TEST_HOME: home,
        AH_HOME: ahHome,
        AH_DAEMON_PID_FILE: pidFile,
        AH_SOCKET_DIR: socketDir,
        AH_DAEMON_CONTROL_SOCK: join(socketDir, 'c.sock'),
        AH_REST_PORT: '0',
        AH_PREWARM_ENABLED: 'false',
        ...extraEnv,
      },
      // Captured rather than discarded: a server that fails to start says why
      // exactly once, and a test that threw away that line would report only
      // "exited early with code 1".
      stdio: ['ignore', 'pipe', 'pipe'],
      detached: false,
    },
  );

  let output = '';
  child.stdout?.on('data', chunk => {
    output += chunk.toString();
  });
  child.stderr?.on('data', chunk => {
    output += chunk.toString();
  });

  const kill = () => {
    try {
      child.kill('SIGTERM');
    } catch {
      /* already gone */
    }
  };
  process.on('exit', kill);

  // The server publishes its REST endpoint in the PID file once it is
  // listening; polling that is what makes this deterministic rather than a
  // sleep long enough to usually work.
  const deadline = Date.now() + 120_000;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      kill();
      throw new Error(
        `ah server exited early with code ${child.exitCode}. Its output was:\n${output}`,
      );
    }
    if (existsSync(pidFile)) {
      try {
        const parsed = JSON.parse(readFileSync(pidFile, 'utf8'));
        if (parsed?.rest?.port) {
          return {
            url: `http://${parsed.rest.host}:${parsed.rest.port}`,
            home,
            ahHome,
            kill,
          };
        }
      } catch {
        // The file is written atomically, but a partial read is still possible
        // on some filesystems; try again rather than failing the test.
      }
    }
    await new Promise(resolve => setTimeout(resolve, 200));
  }

  kill();
  throw new Error(
    `ah server did not publish a REST endpoint within 120s. Its output was:\n${output}`,
  );
}
