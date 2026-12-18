// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Develop-set overlap: what adding sibling repositories (their sources and
 * their dev shells) to a repository's develop set adds to its bundle, counted
 * over the exact union of Nix store paths, so a path two siblings share is
 * counted once. specs/Workspace-Cloud-Fit-Monitor.md § Develop set and
 * dependency overlap.
 *
 * The data is a closures document (`ah.cloud-fit.closures.v1`): one shared
 * table of store paths with their NAR sizes (`nix path-info --recursive
 * --json`, field `narSize`; https://nix.dev/manual/nix/latest/command-ref/new-cli/nix3-path-info),
 * and per repository the indexes of its dev shell's closure, the size of its
 * sources and its direct sibling dependencies.
 *
 * A store path's base name is `<32-character hash>-<name>`
 * (https://nix.dev/manual/nix/latest/store/store-path). Two paths with the
 * same versioned package name and different hashes are one package at two
 * pins ("pin drift"), e.g. `webkitgtk-2.44.1` built from two nixpkgs revisions.
 *
 * Pure: every function takes data and returns data.
 */

/** The closures document's schema id. */
export const CLOSURES_SCHEMA = 'ah.cloud-fit.closures.v1';

/** Bounds on a document (a workspace export, not a stream). */
export const MAX_STORE_PATHS = 500_000;
export const MAX_CLOSURE_REPOS = 5_000;
export const MAX_DIRECT_DEPS = 64;

/** How many of a sibling's heaviest added paths the panel names. */
export const TOP_ADDED = 3;

const MAX_BYTES = Number.MAX_SAFE_INTEGER;
const NAME_RE = /^[A-Za-z0-9._/-]{1,128}$/;
const COMMIT_RE = /^[0-9a-f]{7,64}$/;
/** Nix's store path base name: 32 base-32 characters, `-`, a name of `[A-Za-z0-9+._?=-]`. */
const BASE_RE = /^[0-9a-df-np-sv-z]{32}-[A-Za-z0-9+._?=-]{1,211}$/;
const STORE_DIR = '/nix/store/';

/**
 * @typedef {{ base: string, name: string, pkg: string | null, bytes: number }} StorePath
 *   `pkg`: the package name without its version tokens, or null for a name
 *   that carries no version (such a name never counts as pin drift).
 * @typedef {{
 *   key: string,
 *   repo: string,
 *   scope: string,
 *   commit?: string,
 *   measuredAt: number,
 *   sourceBytes: number,
 *   directDeps: string[],
 *   paths: number[],
 * }} RepoClosure
 *   `paths`: indexes into the set's `paths`, unique and ascending.
 * @typedef {{ paths: StorePath[], repos: Map<string, RepoClosure> }} ClosureSet
 * @typedef {{ line: number, reason: string }} Rejection
 */

/** The empty set. @returns {ClosureSet} */
export function emptyClosures() {
  return { paths: [], repos: new Map() };
}

/** @param {{ repo: string, scope: string }} r */
function keyOf(r) {
  return r.scope ? `${r.scope}:${r.repo}` : r.repo;
}

/**
 * A store path's base name from a full path (`/nix/store/<hash>-<name>`) or a
 * base name, or null when it is neither.
 *
 * @param {unknown} p
 */
export function storeBase(p) {
  if (typeof p !== 'string') return null;
  const base = p.startsWith(STORE_DIR) ? p.slice(STORE_DIR.length) : p;
  return BASE_RE.test(base) ? base : null;
}

/**
 * The package a store path's name belongs to: the name with every
 * `-`-separated token that starts with a digit removed (`openssl-3.0.13-dev`
 * gives `openssl-dev`, `python3.12-numpy-1.26.4` gives `python3.12-numpy`),
 * or null when no token was removed (`source`, `hook`): an unversioned name
 * says nothing about a pin.
 *
 * @param {string} name
 * @returns {string | null}
 */
export function packageOf(name) {
  const tokens = name.split('-');
  const kept = tokens.filter(t => !/^[0-9]/.test(t));
  return kept.length < tokens.length && kept.length > 0 ? kept.join('-') : null;
}

/** @param {string} base @param {number} bytes @returns {StorePath} */
function storePath(base, bytes) {
  const name = base.slice(33);
  return { base, name, pkg: packageOf(name), bytes };
}

/** @param {unknown} v */
const isBytes = v => typeof v === 'number' && Number.isInteger(v) && v >= 0 && v <= MAX_BYTES;

/**
 * Read a closures document. A malformed table or document rejects the whole
 * document (line 0); a malformed repository entry rejects that entry only
 * (its line is its 1-based position in `repos`).
 *
 * @param {unknown} doc
 * @param {number} nowMs
 * @returns {{ closures: ClosureSet, rejected: Rejection[] }}
 */
export function parseClosures(doc, nowMs) {
  const d = /** @type {Record<string, unknown>} */ (doc ?? {});
  const fail = (/** @type {string} */ reason) => ({ closures: emptyClosures(), rejected: [{ line: 0, reason }] });
  if (d.schema !== CLOSURES_SCHEMA) return fail(`not a ${CLOSURES_SCHEMA} document`);
  const at = typeof d.measuredAt === 'string' ? Date.parse(d.measuredAt) : NaN;
  if (!Number.isFinite(at) || at > nowMs + 86_400_000) return fail('measuredAt is missing or in the future');
  if (!Array.isArray(d.storePaths) || d.storePaths.length > MAX_STORE_PATHS) {
    return fail(`storePaths must be an array of at most ${MAX_STORE_PATHS} entries`);
  }
  if (!Array.isArray(d.repos) || d.repos.length > MAX_CLOSURE_REPOS) {
    return fail(`repos must be an array of at most ${MAX_CLOSURE_REPOS} entries`);
  }
  /** @type {StorePath[]} */
  const paths = [];
  /** @type {Map<string, number>} */
  const seen = new Map();
  for (const [i, raw] of d.storePaths.entries()) {
    const e = /** @type {Record<string, unknown>} */ (raw ?? {});
    const base = storeBase(e.path);
    if (!base || !isBytes(e.bytes)) return fail(`storePaths[${i}] needs a store path and its bytes`);
    if (seen.has(base)) return fail(`storePaths[${i}] repeats ${base}`);
    seen.set(base, paths.length);
    paths.push(storePath(base, /** @type {number} */ (e.bytes)));
  }
  /** @type {Map<string, RepoClosure>} */
  const repos = new Map();
  /** @type {Rejection[]} */
  const rejected = [];
  for (const [i, raw] of d.repos.entries()) {
    const r = /** @type {Record<string, unknown>} */ (raw ?? {});
    const why = repoProblem(r, paths.length);
    if (why) {
      rejected.push({ line: i + 1, reason: why });
      continue;
    }
    const repo = /** @type {string} */ (r.repo);
    const scope = typeof r.scope === 'string' ? r.scope : '';
    const ids = [...new Set(/** @type {number[]} */ (r.pathIds))].sort((a, b) => a - b);
    const entry = {
      key: keyOf({ repo, scope }),
      repo,
      scope,
      ...(typeof r.commit === 'string' ? { commit: r.commit } : {}),
      measuredAt: at,
      sourceBytes: /** @type {number} */ (r.sourceBytes),
      directDeps: [...new Set(/** @type {string[] | undefined} */ (r.directDeps) ?? [])].filter(n => n !== repo),
      paths: ids,
    };
    repos.set(entry.key, entry);
  }
  return { closures: { paths, repos }, rejected };
}

/**
 * Why a repository entry is malformed, or ''.
 *
 * @param {Record<string, unknown>} r
 * @param {number} nPaths
 */
function repoProblem(r, nPaths) {
  if (typeof r.repo !== 'string' || !NAME_RE.test(r.repo)) return 'repo is missing or not allowed';
  if (r.scope !== undefined && (typeof r.scope !== 'string' || !NAME_RE.test(r.scope))) return 'scope is not allowed';
  if (r.commit !== undefined && (typeof r.commit !== 'string' || !COMMIT_RE.test(r.commit))) return 'commit is not allowed';
  if (!isBytes(r.sourceBytes)) return 'sourceBytes must be a byte count';
  if (!Array.isArray(r.pathIds) || r.pathIds.some(n => !Number.isInteger(n) || n < 0 || n >= nPaths)) {
    return 'pathIds must index storePaths';
  }
  if (
    r.directDeps !== undefined &&
    (!Array.isArray(r.directDeps) ||
      r.directDeps.length > MAX_DIRECT_DEPS ||
      r.directDeps.some(n => typeof n !== 'string' || !NAME_RE.test(n)))
  ) {
    return `directDeps must be at most ${MAX_DIRECT_DEPS} repository names`;
  }
  return '';
}

/**
 * The set after `next`: each repository `next` names replaces the older
 * entry unless that one is newer; the path table keeps only the paths some
 * repository references.
 *
 * @param {ClosureSet} prev
 * @param {ClosureSet} next
 * @returns {ClosureSet}
 */
export function mergeClosures(prev, next) {
  /** @type {{ entry: RepoClosure, table: StorePath[] }[]} */
  const kept = [];
  for (const [key, entry] of prev.repos) {
    const newer = next.repos.get(key);
    if (!newer || newer.measuredAt < entry.measuredAt) kept.push({ entry, table: prev.paths });
  }
  for (const [key, entry] of next.repos) {
    const older = prev.repos.get(key);
    if (!older || entry.measuredAt >= older.measuredAt) kept.push({ entry, table: next.paths });
  }
  /** @type {StorePath[]} */
  const paths = [];
  /** @type {Map<string, number>} */
  const index = new Map();
  /** @type {Map<string, RepoClosure>} */
  const repos = new Map();
  for (const { entry, table } of kept) {
    const ids = entry.paths.map(i => {
      const p = /** @type {StorePath} */ (table[i]);
      let j = index.get(p.base);
      if (j === undefined) {
        j = paths.length;
        index.set(p.base, j);
        paths.push(p);
      }
      return j;
    });
    repos.set(entry.key, { ...entry, paths: ids.sort((a, b) => a - b) });
  }
  return { paths, repos };
}

/**
 * The set as a closures document (what the worker keeps on disk); one
 * document per `measuredAt`, since the format carries one time per document.
 *
 * @param {ClosureSet} set
 * @returns {object[]}
 */
export function closuresDocs(set) {
  /** @type {Map<number, RepoClosure[]>} */
  const byTime = new Map();
  for (const r of set.repos.values()) byTime.set(r.measuredAt, [...(byTime.get(r.measuredAt) ?? []), r]);
  return [...byTime.entries()]
    .sort((a, b) => a[0] - b[0])
    .map(([at, repos]) => {
      /** @type {Map<number, number>} */
      const local = new Map();
      /** @type {{ path: string, bytes: number }[]} */
      const storePaths = [];
      const idOf = (/** @type {number} */ i) => {
        let j = local.get(i);
        if (j === undefined) {
          j = storePaths.length;
          local.set(i, j);
          const p = /** @type {StorePath} */ (set.paths[i]);
          storePaths.push({ path: `${STORE_DIR}${p.base}`, bytes: p.bytes });
        }
        return j;
      };
      return {
        schema: CLOSURES_SCHEMA,
        measuredAt: new Date(at).toISOString(),
        storePaths,
        repos: repos.map(r => ({
          repo: r.repo,
          ...(r.scope ? { scope: r.scope } : {}),
          ...(r.commit ? { commit: r.commit } : {}),
          sourceBytes: r.sourceBytes,
          directDeps: r.directDeps,
          pathIds: r.paths.map(idOf),
        })),
      };
    });
}

/**
 * `nix path-info --recursive --json` output as `[base name, NAR bytes]`
 * pairs. Reads the three shapes Nix has printed: an array of
 * `{ path, narSize }` (before 2.19), an object keyed by full path
 * (`--json-format 1`), and `{ info: { <base name>: { narSize } } }`
 * (`--json-format 2`). A path without a NAR size (not valid in the store) is
 * an error.
 *
 * @param {unknown} json
 * @returns {[string, number][]}
 */
export function pathInfoEntries(json) {
  /** @type {[unknown, unknown][]} */
  let raw;
  if (Array.isArray(json)) raw = json.map(e => [e?.path, e?.narSize]);
  else if (json && typeof json === 'object') {
    const o = /** @type {Record<string, any>} */ (json);
    const table = o.info && typeof o.info === 'object' && !Array.isArray(o.info) ? o.info : o;
    raw = Object.entries(table).map(([p, v]) => [p, v?.narSize]);
  } else throw new Error('nix path-info output is not JSON of store paths');
  return raw.map(([p, n]) => {
    const base = storeBase(p);
    if (!base) throw new Error(`not a store path: ${String(p).slice(0, 120)}`);
    if (!isBytes(n)) throw new Error(`${base} has no NAR size (is it in the store?)`);
    return [base, /** @type {number} */ (n)];
  });
}

// ---- the overlap -------------------------------------------------------------------

/**
 * @typedef {{ name: string, bytes: number, drift: boolean }} AddedPath
 * @typedef {{
 *   key: string,
 *   repo: string,
 *   available: boolean,
 *   checked: boolean,
 *   shellBytes: number,
 *   shared: number,
 *   drift: number,
 *   unique: number,
 *   sourceBytes: number,
 *   delta: number,
 *   top: AddedPath[],
 * }} SiblingOverlap
 *   Against the develop set without this sibling: `shared` are its dev shell's
 *   bytes the set already holds, `drift` the bytes of packages the set holds
 *   at another pin, `unique` the bytes of packages the set lacks; `delta` =
 *   `drift` + `unique` + `sourceBytes` is what the sibling adds (or, when
 *   checked, what unchecking it removes). `available` is false when the
 *   sibling has no closure recorded; its figures are then 0.
 * @typedef {{
 *   key: string,
 *   repo: string,
 *   shellBytes: number,
 *   sourceBytes: number,
 *   siblings: SiblingOverlap[],
 *   checked: string[],
 *   total: { shellBytes: number, sourceBytes: number, bytes: number, drift: number },
 *   added: { shellBytes: number, sourceBytes: number, bytes: number },
 * }} Overlap
 *   `total`: the develop set (the repository and its checked siblings), the
 *   union of their dev shells plus every sources tree; `drift` is how much of
 *   that union is second copies of a package (all copies of a package but
 *   its largest). `added`: `total` minus the repository alone.
 */

/** The sibling's key, resolved in the repository's scope first, then unscoped. @param {ClosureSet} set @param {RepoClosure} of @param {string} name */
function siblingKey(set, of, name) {
  const scoped = keyOf({ repo: name, scope: of.scope });
  if (set.repos.has(scoped)) return scoped;
  return set.repos.has(name) ? name : scoped;
}

/**
 * The develop-set candidates of a repository: its direct dependencies, as
 * keys (a sibling with no closure keeps the key it would have).
 *
 * @param {ClosureSet} set
 * @param {string} key
 * @returns {{ key: string, repo: string, available: boolean }[]}
 */
export function candidates(set, key) {
  const own = set.repos.get(key);
  if (!own) return [];
  return own.directDeps.map(name => {
    const k = siblingKey(set, own, name);
    return { key: k, repo: name, available: set.repos.has(k) };
  });
}

/**
 * The overlap view of a repository with the given siblings checked, or null
 * when the repository has no closure recorded. Checked keys that are not
 * available candidates are ignored.
 *
 * @param {ClosureSet} set
 * @param {string} key
 * @param {readonly string[]} checkedKeys
 * @returns {Overlap | null}
 */
export function overlapFor(set, key, checkedKeys) {
  const own = set.repos.get(key);
  if (!own) return null;
  const cands = candidates(set, key);
  const checked = cands.filter(c => c.available && checkedKeys.includes(c.key)).map(c => c.key);
  const closureOf = (/** @type {string} */ k) => /** @type {RepoClosure} */ (set.repos.get(k));
  const bytesOf = (/** @type {Iterable<number>} */ ids) => {
    let n = 0;
    for (const i of ids) n += /** @type {StorePath} */ (set.paths[i]).bytes;
    return n;
  };
  /** The union of the repository's closure and the given siblings'. @param {string[]} keys */
  const unionOf = keys => {
    const u = new Set(own.paths);
    for (const k of keys) for (const i of closureOf(k).paths) u.add(i);
    return u;
  };
  const siblings = cands.map(c => {
    if (!c.available) {
      return { key: c.key, repo: c.repo, available: false, checked: false, shellBytes: 0, shared: 0, drift: 0, unique: 0, sourceBytes: 0, delta: 0, top: [] };
    }
    const sib = closureOf(c.key);
    const base = unionOf(checked.filter(k => k !== c.key));
    /** @type {Set<string>} */
    const pkgs = new Set();
    for (const i of base) {
      const p = /** @type {StorePath} */ (set.paths[i]);
      if (p.pkg) pkgs.add(p.pkg);
    }
    let shared = 0;
    let drift = 0;
    let unique = 0;
    /** @type {AddedPath[]} */
    const added = [];
    for (const i of sib.paths) {
      const p = /** @type {StorePath} */ (set.paths[i]);
      if (base.has(i)) shared += p.bytes;
      else if (p.pkg && pkgs.has(p.pkg)) {
        drift += p.bytes;
        added.push({ name: p.name, bytes: p.bytes, drift: true });
      } else {
        unique += p.bytes;
        added.push({ name: p.name, bytes: p.bytes, drift: false });
      }
    }
    added.sort((a, b) => b.bytes - a.bytes || (a.name < b.name ? -1 : 1));
    return {
      key: c.key,
      repo: c.repo,
      available: true,
      checked: checked.includes(c.key),
      shellBytes: shared + drift + unique,
      shared,
      drift,
      unique,
      sourceBytes: sib.sourceBytes,
      delta: drift + unique + sib.sourceBytes,
      top: added.slice(0, TOP_ADDED),
    };
  });
  const union = unionOf(checked);
  const shellBytes = bytesOf(own.paths);
  const totalShell = bytesOf(union);
  const totalSources = own.sourceBytes + checked.reduce((n, k) => n + closureOf(k).sourceBytes, 0);
  return {
    key,
    repo: own.repo,
    shellBytes,
    sourceBytes: own.sourceBytes,
    siblings,
    checked,
    total: { shellBytes: totalShell, sourceBytes: totalSources, bytes: totalShell + totalSources, drift: driftOf(set, union) },
    added: {
      shellBytes: totalShell - shellBytes,
      sourceBytes: totalSources - own.sourceBytes,
      bytes: totalShell + totalSources - shellBytes - own.sourceBytes,
    },
  };
}

/**
 * The bytes of second copies in a set of paths: for each package present at
 * more than one pin, every copy but the largest.
 *
 * @param {ClosureSet} set
 * @param {Set<number>} ids
 */
function driftOf(set, ids) {
  /** @type {Map<string, { sum: number, max: number, n: number }>} */
  const byPkg = new Map();
  for (const i of ids) {
    const p = /** @type {StorePath} */ (set.paths[i]);
    if (!p.pkg) continue;
    const g = byPkg.get(p.pkg) ?? { sum: 0, max: 0, n: 0 };
    g.sum += p.bytes;
    g.max = Math.max(g.max, p.bytes);
    g.n += 1;
    byPkg.set(p.pkg, g);
  }
  let n = 0;
  for (const g of byPkg.values()) if (g.n > 1) n += g.sum - g.max;
  return n;
}

/**
 * The repository's figures with the develop set's additions: the added dev
 * shell bytes go to the Nix half, the added sources to the sources half, and
 * both to the steady disk need and the restore peak when those are given.
 * Without a bundle figure, the repository's own dev shell and sources stand
 * in for the halves. The compressed halves are left as they are: the added
 * paths' compressed size is not known.
 *
 * @param {Readonly<Record<string, number | undefined>>} figures
 * @param {Overlap} o
 * @returns {Record<string, number>}
 */
export function figuresWithDevelopSet(figures, o) {
  /** @type {Record<string, number>} */
  const f = {};
  for (const [k, v] of Object.entries(figures)) if (typeof v === 'number') f[k] = v;
  f['bundle.nixUnpacked'] = (f['bundle.nixUnpacked'] ?? o.shellBytes) + o.added.shellBytes;
  f['bundle.sourcesUnpacked'] = (f['bundle.sourcesUnpacked'] ?? o.sourceBytes) + o.added.sourceBytes;
  if (typeof f['disk.steady'] === 'number') f['disk.steady'] += o.added.bytes;
  if (typeof f['bundle.restorePeak'] === 'number') f['bundle.restorePeak'] += o.added.bytes;
  return f;
}
