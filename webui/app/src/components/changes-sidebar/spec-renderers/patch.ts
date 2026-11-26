/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A spec file before the session's change, from the file as it is now and
 * the record's unified diff (specs/Specialized-Spec-Renderers.md § Changes):
 * the review record carries the patch, the session file route the head, so
 * the base is the head with the patch undone. Pure.
 */

interface Hunk {
  oldStart: number;
  newStart: number;
  lines: string[];
}

/** The hunks of a unified diff; a hunk ends when its header's line counts are used up. */
function hunks(patch: string): Hunk[] {
  const out: Hunk[] = [];
  let current: (Hunk & { oldLeft: number; newLeft: number }) | undefined;
  for (const line of patch.replace(/\r\n?/g, '\n').split('\n')) {
    const h = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
    if (h) {
      current = {
        oldStart: Number(h[1]),
        newStart: Number(h[3]),
        lines: [],
        oldLeft: h[2] === undefined ? 1 : Number(h[2]),
        newLeft: h[4] === undefined ? 1 : Number(h[4]),
      };
      out.push(current);
      continue;
    }
    if (!current || (current.oldLeft <= 0 && current.newLeft <= 0)) continue;
    if (line.startsWith('\\')) continue; // "\ No newline at end of file"
    // A blank context line whose space a tool stripped is still a context line.
    const l = line === '' ? ' ' : line;
    if (l[0] === '-') current.oldLeft -= 1;
    else if (l[0] === '+') current.newLeft -= 1;
    else if (l[0] === ' ') {
      current.oldLeft -= 1;
      current.newLeft -= 1;
    } else continue;
    current.lines.push(l);
  }
  return out.map(({ oldStart, newStart, lines }) => ({ oldStart, newStart, lines }));
}

/** The file's lines a patch adds, when it creates the file (`@@ -0,0 +1,n @@`). */
export function addedFileFromPatch(patch: string | undefined): string | undefined {
  if (!patch) return undefined;
  const hs = hunks(patch);
  if (hs.length !== 1 || hs[0]!.oldStart !== 0) return undefined;
  return hs[0]!.lines
    .filter(l => l[0] === '+')
    .map(l => l.slice(1))
    .join('\n');
}

/** The file's lines a patch removes, when it deletes the file (`@@ -1,n +0,0 @@`). */
export function deletedFileFromPatch(patch: string | undefined): string | undefined {
  if (!patch) return undefined;
  const hs = hunks(patch);
  if (hs.length !== 1 || hs[0]!.newStart !== 0) return undefined;
  return hs[0]!.lines
    .filter(l => l[0] === '-')
    .map(l => l.slice(1))
    .join('\n');
}

/**
 * `head` with `patch` undone, or undefined when the patch does not apply to
 * it (the file moved on since the record was computed): the renderer then
 * marks the file edited without field-level changes, never a wrong diff.
 */
export function reversePatch(head: string, patch: string): string | undefined {
  const lines = head.replace(/\r\n?/g, '\n').split('\n');
  const out: string[] = [];
  let at = 0;
  for (const h of hunks(patch)) {
    const start = Math.max(0, h.newStart - 1);
    if (start < at) return undefined;
    out.push(...lines.slice(at, start));
    at = start;
    for (const l of h.lines) {
      const text = l.slice(1);
      if (l[0] === '-') {
        out.push(text);
        continue;
      }
      if (lines[at] !== text) return undefined;
      if (l[0] === ' ') out.push(text);
      at += 1;
    }
  }
  out.push(...lines.slice(at));
  return out.join('\n');
}
