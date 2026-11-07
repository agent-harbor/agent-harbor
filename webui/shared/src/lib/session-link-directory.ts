// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The sessions a terminal link may name (specs/WebUI-Terminal-Links.md,
 * TLINK-AREQ2 and § "Session directory").
 *
 * Built from the hub's session list (`GET /api/v1/sessions`): each entry is a
 * session id, the label the hub knows it by (`description`, set with
 * `ah --description`; `ai --ah-lite` sets it from `--as` / `-w`, e.g.
 * `webui-term@agent-upgrades`) and the host it runs on (`workspace.host`).
 *
 * Ids resolve the way specs/CLI/session.md § "Session id prefixes" resolves
 * an abbreviated id argument, with one difference: text in a terminal was not
 * typed as an id, so a prefix needs 8 characters (what the task feed and
 * `ah session list` print) instead of 4. Names match exactly. A label links in
 * its bare spelling only when it has the fleet's `name@manager` or
 * `host:name` shape; any other label (`review`, `e2e`, `agent-harbor`, "Fix the
 * login bug") links only as `@label` or `<host>:label`, so ordinary words,
 * paths and repository names never link because a session is named after
 * them.
 *
 * Pure: no framework and no network. The WebUI's store
 * (`webui/app/src/state/session-link-directory-store.ts`) builds one from each
 * successful list read.
 */

/** One session of the hub's list, as far as links need it. */
export interface SessionDirectoryEntry {
  id: string;
  /** The session's `description`, when it has one. */
  label?: string;
  /** The session's `workspace.host`, when it names one. */
  host?: string;
  /**
   * The session's handle, `<host>:<name>` (the tmux `host:window` slug,
   * TLINK-AREQ9; the hub's `handle.display`).
   */
  handle?: string;
  /**
   * The handle moved to another session (Session-Handles.md SH-AREQ5): it
   * names that session now, and this one is no longer reached by it.
   */
  handleSuperseded?: boolean;
}

/** What an id-shaped token names. */
export type SessionIdResolution =
  | { kind: 'match'; id: string }
  | { kind: 'ambiguous' }
  | { kind: 'none' }
  /** A canonical UUID the list does not hold: ask the hub (`GET /sessions/{id}`). */
  | { kind: 'ask-hub'; id: string };

/** What a `<host>:<name>` token names (TLINK-AREQ9). */
export type SessionHandleResolution =
  | { kind: 'match'; id: string }
  | { kind: 'ambiguous' }
  | { kind: 'none' }
  /** The host is one the list names, the name is not: ask the hub (`GET /sessions/{handle}`). */
  | { kind: 'ask-hub'; handle: string };

/** A session name found in a line of text. */
export interface SessionNameMatch {
  /** Start offset (UTF-16) of the spelling in the text. */
  start: number;
  /** End offset (exclusive). */
  end: number;
  id: string;
  /** The label itself, without `@` or `<host>:`. */
  label: string;
}

export interface SessionLinkOptions {
  /** The session the page shows: never a link to itself. */
  excludeId?: string;
}

/** The shortest prefix the terminal treats as a session id (see the module doc). */
export const MIN_SESSION_PREFIX = 8;
/** A label shorter than this is too likely to be a word fragment. */
const MIN_LABEL_LENGTH = 3;

const CANONICAL_UUID_RE =
  /^[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}$/;
const HEX_ID_RE = /^[0-9A-Fa-f-]+$/;
// The fleet's labels (`webui-term@agent-upgrades`, `nixos-ci-bare-003:x`): one
// word holding `@` or `:`, which no prose word or path segment does.
const FLEET_LABEL_RE = /^[^\s/]*[@:][^\s/]*$/;
// Characters that would continue a name on either side, so a match next to
// one is part of a longer word or a path. `:` may precede a name (`host:name`).
const NAME_CONTINUES_BEFORE = /[A-Za-z0-9_@./~-]/;
const NAME_CONTINUES_AFTER = /[A-Za-z0-9_@/-]/;
const WORD_CHAR = /[A-Za-z0-9_]/;
const LETTERS_ONLY_RE = /^[a-z]+$/;

/** `<parent>.<suffix>` split at the first dot (a child id: `<uuid>.corner-cases`). */
function splitId(id: string): { parent: string; suffix: string | undefined } {
  const dot = id.indexOf('.');
  return dot < 0
    ? { parent: id, suffix: undefined }
    : { parent: id.slice(0, dot), suffix: id.slice(dot + 1) };
}

/**
 * Whether `parent` (an id's parent segment) begins with `head`. A head spelled
 * only in hex digits and `-` is an abbreviated UUID and matches
 * case-insensitively, as git matches an abbreviated sha; any other id
 * (`ses_1`, a branch name) is case-sensitive.
 */
function parentStartsWith(parent: string, head: string): boolean {
  return HEX_ID_RE.test(head)
    ? parent.toLowerCase().startsWith(head.toLowerCase())
    : parent.startsWith(head);
}

function sameId(listed: string, token: string): boolean {
  if (listed === token) return true;
  const a = splitId(listed);
  const b = splitId(token);
  return (
    a.suffix === b.suffix &&
    HEX_ID_RE.test(b.parent) &&
    a.parent.toLowerCase() === b.parent.toLowerCase()
  );
}

/** `<host>:<name>` split at the first `:`, or undefined when there is none. */
function splitHandle(handle: string): { host: string; name: string } | undefined {
  const colon = handle.indexOf(':');
  if (colon <= 0 || colon === handle.length - 1) return undefined;
  return { host: handle.slice(0, colon), name: handle.slice(colon + 1) };
}

/**
 * Whether two handles name the same session: hosts compare
 * case-insensitively (DNS names do), names exactly (tmux window names are
 * case-sensitive). The rule the hub-session-identity spec gives the hub.
 */
export function sameSessionHandle(a: string, b: string): boolean {
  const x = splitHandle(a);
  const y = splitHandle(b);
  return (
    x !== undefined &&
    y !== undefined &&
    x.name === y.name &&
    x.host.toLowerCase() === y.host.toLowerCase()
  );
}

export class SessionLinkDirectory {
  private readonly entries: SessionDirectoryEntry[];
  /** Label → the ids that carry it. */
  private readonly byLabel = new Map<string, Set<string>>();
  /** The name of a held handle (after `<host>:`) → the ids that hold it. */
  private readonly byHandleName = new Map<string, Set<string>>();
  /** Every held handle, its host lower-cased: spellings no description takes. */
  private readonly heldHandles = new Set<string>();
  /** Every host the list names, lower-cased: the hosts a handle may be asked about. */
  private readonly hosts = new Set<string>();

  constructor(entries: readonly SessionDirectoryEntry[]) {
    const seen = new Set<string>();
    this.entries = [];
    for (const entry of entries) {
      if (!entry.id || seen.has(entry.id)) continue;
      seen.add(entry.id);
      this.entries.push(entry);
      const host = entry.host?.trim();
      if (host) this.hosts.add(host.toLowerCase());
      const handle = entry.handle ? splitHandle(entry.handle.trim()) : undefined;
      if (handle) {
        this.hosts.add(handle.host.toLowerCase());
        if (!entry.handleSuperseded) {
          addTo(this.byHandleName, handle.name, entry.id);
          this.heldHandles.add(handleKey(handle));
        }
      }
      const label = entry.label?.trim();
      if (label && label.length >= MIN_LABEL_LENGTH) addTo(this.byLabel, label, entry.id);
    }
  }

  /** How many sessions the directory holds. */
  get size(): number {
    return this.entries.length;
  }

  /** The entry for an id the directory holds exactly. */
  entry(id: string): SessionDirectoryEntry | undefined {
    return this.entries.find(entry => entry.id === id);
  }

  /** Resolve an id-shaped token (TLINK-AREQ2). */
  resolveId(token: string, options: SessionLinkOptions = {}): SessionIdResolution {
    const resolved = this.resolveIdIncludingSelf(token);
    if (resolved.kind === 'match' || resolved.kind === 'ask-hub') {
      return resolved.id === options.excludeId ? { kind: 'none' } : resolved;
    }
    return resolved;
  }

  private resolveIdIncludingSelf(token: string): SessionIdResolution {
    // An id the list holds as given is never reinterpreted as a prefix.
    const exact = this.entries.find(entry => sameId(entry.id, token));
    if (exact) return { kind: 'match', id: exact.id };

    const { parent: head, suffix: rest } = splitId(token);
    // A full id is used as given: the hub is asked whether it knows it.
    if (CANONICAL_UUID_RE.test(head)) {
      if (rest === undefined || rest.length > 0) return { kind: 'ask-hub', id: token };
    }
    if (head.length < MIN_SESSION_PREFIX) return { kind: 'none' };

    let candidates: SessionDirectoryEntry[];
    if (rest !== undefined) {
      // Segment-wise: the head prefixes the parent, the rest the suffix.
      candidates = this.entries.filter(entry => {
        const id = splitId(entry.id);
        return (
          id.suffix !== undefined && parentStartsWith(id.parent, head) && id.suffix.startsWith(rest)
        );
      });
    } else {
      // Top-level sessions first, so a parent's short id is not ambiguous
      // with its own children; children only when no top-level id matches.
      const matching = this.entries.filter(entry =>
        parentStartsWith(splitId(entry.id).parent, head),
      );
      const topLevel = matching.filter(entry => !entry.id.includes('.'));
      candidates = topLevel.length > 0 ? topLevel : matching;
    }
    if (candidates.length === 0) return { kind: 'none' };
    if (candidates.length > 1) return { kind: 'ambiguous' };
    return { kind: 'match', id: candidates[0]!.id };
  }

  /**
   * Resolve a `<host>:<name>` token (TLINK-AREQ9): a listed `handle`, then
   * `<workspace.host>:<description>` of a session with no handle, then —
   * only for a host the list names — the hub.
   */
  resolveHandle(token: string, options: SessionLinkOptions = {}): SessionHandleResolution {
    const parts = splitHandle(token);
    if (!parts) return { kind: 'none' };
    let candidates = this.entries.filter(
      entry =>
        entry.handle !== undefined &&
        !entry.handleSuperseded &&
        sameSessionHandle(entry.handle.trim(), token),
    );
    if (candidates.length === 0) {
      // A label two sessions share names neither (TLINK-AREQ2).
      const labelled = this.byLabel.get(parts.name);
      candidates =
        labelled?.size === 1
          ? this.entries.filter(
              entry =>
                !entry.handle &&
                labelled.has(entry.id) &&
                entry.host?.trim().toLowerCase() === parts.host.toLowerCase(),
            )
          : [];
    }
    if (candidates.length > 1) return { kind: 'ambiguous' };
    const [only] = candidates;
    if (only)
      return only.id === options.excludeId ? { kind: 'none' } : { kind: 'match', id: only.id };
    return this.hosts.has(parts.host.toLowerCase())
      ? { kind: 'ask-hub', handle: token }
      : { kind: 'none' };
  }
  /**
   * The session names in `text`, left to right and never overlapping
   * (TLINK-AREQ1, TLINK-AREQ2). Of overlapping spellings the longer wins, so
   * `host:label` is one name, not a host and a name.
   */
  findNames(text: string, options: SessionLinkOptions = {}): SessionNameMatch[] {
    // Each spelling, with the sessions it would name and the label it spells.
    // A handle's name claims its spellings first: the description of an older
    // session in the same tmux window often reads the same.
    const spellings = new Map<string, { ids: Set<string>; label: string }>();
    const spell = (spelling: string, id: string, label: string): void => {
      const entry = spellings.get(spelling) ?? { ids: new Set<string>(), label };
      entry.ids.add(id);
      spellings.set(spelling, entry);
    };
    // A handle's name written short (Session-Handles.md SH-AREQ7): `@<name>`,
    // or the bare name when it holds `@` (`<base>@<manager>`). A name held
    // on two hosts names neither, as the hub answers it ambiguous.
    for (const [name, ids] of this.byHandleName) {
      // A letters-only window name (`main`, `test`) written `@main` is a
      // decorator, a JSDoc tag or a git ref far more often than a session.
      if (name.length < MIN_LABEL_LENGTH || LETTERS_ONLY_RE.test(name)) continue;
      for (const id of ids) {
        spell(`@${name}`, id, name);
        if (name.includes('@')) spell(name, id, name);
      }
    }
    const claimed = new Set(spellings.keys());
    const spellLabel = (spelling: string, id: string, label: string): void => {
      if (!claimed.has(spelling)) spell(spelling, id, label);
    };
    for (const [label, ids] of this.byLabel) {
      // A label two sessions share names neither.
      if (ids.size !== 1) continue;
      const id = ids.values().next().value as string;
      const host = this.entry(id)?.host?.trim();
      spellLabel(`@${label}`, id, label);
      // A session with a handle is spelled `<host>:<name>` by its handle
      // (resolveHandle), never by its description.
      if (
        host &&
        !this.entry(id)?.handle &&
        !this.heldHandles.has(handleKey({ host, name: label }))
      )
        spellLabel(`${host}:${label}`, id, label);
      if (FLEET_LABEL_RE.test(label)) spellLabel(label, id, label);
    }
    const found: SessionNameMatch[] = [];
    for (const [spelling, { ids, label }] of spellings) {
      // A spelling two sessions share names neither.
      if (ids.size !== 1) continue;
      const id = ids.values().next().value as string;
      if (id === options.excludeId) continue;
      for (let at = text.indexOf(spelling); at >= 0; at = text.indexOf(spelling, at + 1)) {
        const end = at + spelling.length;
        if (isBounded(text, at, end)) found.push({ start: at, end, id, label });
      }
    }
    found.sort((a, b) => b.end - b.start - (a.end - a.start) || a.start - b.start);
    const chosen: SessionNameMatch[] = [];
    for (const match of found) {
      if (chosen.some(other => match.start < other.end && other.start < match.end)) continue;
      chosen.push(match);
    }
    return chosen.sort((a, b) => a.start - b.start);
  }
}

/** A handle as a set key: the host compares case-insensitively, the name exactly. */
function handleKey(handle: { host: string; name: string }): string {
  return `${handle.host.toLowerCase()}:${handle.name}`;
}

/** Record that `id` carries `key`. */
function addTo(map: Map<string, Set<string>>, key: string, id: string): void {
  const ids = map.get(key) ?? new Set<string>();
  ids.add(id);
  map.set(key, ids);
}

/**
 * Whether `[start, end)` is a whole name in `text`: nothing on either side
 * continues it. A `.` after it ends a sentence unless a word character
 * follows the dot (`name.suffix` is a longer name).
 */
function isBounded(text: string, start: number, end: number): boolean {
  const before = text[start - 1];
  if (before !== undefined && NAME_CONTINUES_BEFORE.test(before)) return false;
  const after = text[end];
  if (after === undefined) return true;
  if (after === '.') {
    const next = text[end + 1];
    return next === undefined || !WORD_CHAR.test(next);
  }
  return !NAME_CONTINUES_AFTER.test(after);
}
