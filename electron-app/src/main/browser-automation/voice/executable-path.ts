/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Find a program in PATH from Node, before starting it by absolute path.
 *
 * Why not let child_process do it: on macOS libuv starts a child with
 * posix_spawn(2) and, for a bare name, searches PATH by calling posix_spawn
 * once per PATH entry until one does not fail with ENOENT
 * (`uv__spawn_resolve_and_spawn`,
 * https://github.com/libuv/libuv/blob/v1.x/src/unix/process.c). Every failed
 * attempt costs the kernel a process setup, and the whole search runs
 * synchronously on the caller's thread. In agent-harbor's dev shell PATH has
 * about 220 entries; on a loaded m4 a bare `execFile('pmset')` blocked Node
 * for 1-3 s (load 40-60) and a PATH of 200 missing directories for 5-8 s,
 * which also ran out a 5 s `execFileSync` timeout before the program
 * started. A stat(2) per entry here costs microseconds.
 */

import { accessSync, constants, statSync } from 'fs';
import { delimiter, isAbsolute, join } from 'path';

const cache = new Map<string, string | null>();

/**
 * The absolute path of the executable `name` in `searchPath` (default: this
 * process's PATH), or null when no entry has it. A name with a path separator
 * is returned as is, and so is any name on Windows, where libuv searches PATH
 * itself (with PATHEXT) without starting a process per entry. Results are
 * cached per name and PATH.
 *
 * An empty PATH entry is skipped. execvp(3) and libuv's search read it as
 * the working directory; here a program in the working directory is found
 * only when PATH names that directory (e.g. `.`), so a bare name never
 * resolves to whatever the caller's working directory happens to hold.
 */
export function findExecutable(
  name: string,
  searchPath: string = process.env.PATH ?? '',
  platform: NodeJS.Platform = process.platform,
): string | null {
  if (platform === 'win32' || name.includes('/') || isAbsolute(name)) return name;
  const key = `${name}\0${searchPath}`;
  const known = cache.get(key);
  if (known !== undefined) return known;
  let found: string | null = null;
  for (const dir of searchPath.split(delimiter)) {
    if (!dir) continue;
    const candidate = join(dir, name);
    try {
      if (!statSync(candidate).isFile()) continue;
      accessSync(candidate, constants.X_OK);
      found = candidate;
      break;
    } catch {
      // Not here (or not executable): the next entry.
    }
  }
  cache.set(key, found);
  return found;
}
