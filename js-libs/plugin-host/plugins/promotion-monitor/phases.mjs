// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion phase model: one repository's forge facts -> where its
 * `agents` -> `dev` promotion stands.
 *
 * A port of `classify` from dotfiles `bin/promotion-status` (the playground this
 * plugin replaces; see milestones/2026-11-04-Promotion-Monitor.milestones.org
 * PMON-M1). The rules are the procedure in metacraft-dev-guidelines
 * `policies/how-to-promote-agents-to-dev.md`; each phase maps onto one of its
 * steps:
 *
 *   in-sync              `agents` holds nothing `dev` lacks
 *   to-promote           `agents` is ahead; no stabilisation branch is open (Step 1)
 *   step5-owed           `dev` has commits `agents` lacks: a landed promotion skipped Step 5
 *   stabilising          one unlanded `agents-to-dev-*` branch, no pull request yet (Step 3)
 *   stale-stabilising    the same, with its tip AND its name date both older than 48 h
 *   pr-pending / pr-red / pr-green
 *                        that branch's pull request into `dev` is open (Step 4)
 *   pr-closed-unmerged   its pull request was closed without merging (retired?)
 *   anomaly-several-open more than one unlanded branch (Step 1: report)
 *
 * The module is pure: it takes the facts and the current time and does no I/O,
 * so it is shared by the plugin worker and the tests unchanged.
 *
 * The facts are a GitHub GraphQL `repository` node of the shape of
 * promotion-status's `REPO_FIELDS`, which `forge-reader.mjs` builds from the
 * `forge.provider@1.1` answers.
 * The `compare` field semantics are GitHub's `Ref.compare(headRef)`: with the
 * ref as base, `aheadBy` counts commits the head has and the base lacks, and
 * `behindBy` commits the base has and the head lacks.
 * https://docs.github.com/en/graphql/reference/objects#comparison
 */

/** Every phase, in the urgency order promotion-status prints them. */
export const PHASES = Object.freeze([
  'anomaly-several-open',
  'pr-red',
  'pr-closed-unmerged',
  'step5-owed',
  'stale-stabilising',
  'pr-pending',
  'stabilising',
  'pr-green',
  'to-promote',
  'in-sync',
]);

/**
 * Why a repository has no phase. promotion-status prints these two in the phase
 * column; here they are kept apart so a phase is always one of {@link PHASES}.
 * `no-agents-branch`: the repository lacks `agents` or `dev`.
 * `unknown`: the forge returned no repository (not found, or no access).
 * Listed in promotion-status's print order.
 */
export const UNCLASSIFIED = Object.freeze(['no-agents-branch', 'unknown']);

/** A branch untouched longer than this is stale (guide: retire or resume). */
export const STALE_HOURS = 48;

/** The stabilisation branch name prefix (guide, Step 1). */
export const BRANCH_PREFIX = 'agents-to-dev-';

const MS_PER_HOUR = 3_600_000;

/**
 * Hours from an ISO-8601 timestamp to `nowMs`. A missing or unparseable
 * timestamp is infinitely old, as in promotion-status, so it never makes a
 * branch look fresh.
 *
 * @param {string | null | undefined} iso
 * @param {number} nowMs
 * @returns {number}
 */
export function hoursSince(iso, nowMs) {
  if (!iso) return Infinity;
  const t = Date.parse(iso);
  return Number.isNaN(t) ? Infinity : (nowMs - t) / MS_PER_HOUR;
}

/**
 * The creation date a stabilisation branch carries in its name:
 * `agents-to-dev-<YYYY-MM-DD>[suffix]` -> that day at 00:00 UTC (ISO), else null.
 * The guide names the branch after the UTC day it was created.
 *
 * @param {string} branch
 * @returns {string | null}
 */
export function nameDate(branch) {
  if (!branch.startsWith(BRANCH_PREFIX)) return null;
  const d = branch.slice(BRANCH_PREFIX.length, BRANCH_PREFIX.length + 10);
  if (!/^\d{4}-\d{2}-\d{2}$/.test(d)) return null;
  const iso = `${d}T00:00:00Z`;
  // Reject calendar-invalid dates (2026-02-30) the way Python's strptime does:
  // Date.parse would silently roll them over into the next month.
  const t = new Date(iso);
  return !Number.isNaN(t.getTime()) && t.toISOString().slice(0, 10) === d ? iso : null;
}

/**
 * The combined check state of a pull request's head commit
 * (`StatusCheckRollup.state`: SUCCESS, FAILURE, ERROR, PENDING, EXPECTED), or
 * null when it has no checks.
 *
 * @param {any} pr a `PullRequest` node
 * @returns {string | null}
 */
export function checksOf(pr) {
  const node = pr?.commits?.nodes?.[0];
  return node?.commit?.statusCheckRollup?.state ?? null;
}

/**
 * The committer date of a pull request's head commit (ISO-8601), or null when
 * the facts do not carry it (the recorded 2026-11-04 capture predates the
 * field; the provider reads it, see `forge-reader.mjs`).
 *
 * @param {any} pr a `PullRequest` node
 * @returns {string | null}
 */
export function headCommittedAtOf(pr) {
  const date = pr?.commits?.nodes?.[0]?.commit?.committedDate;
  return typeof date === 'string' ? date : null;
}

/**
 * How long a pull request's head has gone without a push, in hours: the age of
 * its head commit's committer date, bounded by the date in its branch's name
 * (a branch cut today from an older `agents` tip was pushed today, although its
 * tip commit is days old: the same bound `tipAgeHours` uses). Null when the
 * facts carry no head commit date, so the caller can tell "unknown" from "old".
 *
 * GitHub no longer serves a commit's push time (`Commit.pushedDate`), so the
 * committer date is the closest the forge offers: a new commit pushed, or a
 * rebase, sets it to the time of that work.
 *
 * @param {any} pr a `PullRequest` node
 * @param {number} nowMs
 * @returns {number | null}
 */
export function prQuietHours(pr, nowMs) {
  const head = headCommittedAtOf(pr);
  if (head === null) return null;
  const branch = typeof pr?.headRefName === 'string' ? pr.headRefName : '';
  return Math.min(hoursSince(head, nowMs), hoursSince(nameDate(branch), nowMs));
}

/**
 * The phase a single open pull request puts its repository in.
 *
 * @param {string | null} checks
 */
function openPrPhase(checks) {
  if (checks === 'SUCCESS') return 'pr-green';
  if (checks === 'FAILURE' || checks === 'ERROR') return 'pr-red';
  return 'pr-pending';
}

/**
 * Classify one repository.
 *
 * Returns a row shaped like promotion-status's `--json` row: `phase` is one of
 * {@link PHASES}, or null with `unclassified` set to one of {@link UNCLASSIFIED}.
 * `branches` lists every `agents-to-dev-*` branch with its age, whether it has
 * landed, and its pull request.
 *
 * Two deliberate differences from promotion-status (both recorded in the
 * milestone's Implementation Details):
 *  - When several of the last pull requests share a head branch, the NEWEST
 *    one is that branch's pull request. promotion-status builds a dict over
 *    the newest-first list, so the oldest one wins there.
 *  - Only names starting with `agents-to-dev-` count. GitHub's `refs(query:)`
 *    argument is a substring filter, so it may return other names.
 *
 * @param {string} repo the repository name, for the row
 * @param {any} facts the GraphQL `repository` node, or null
 * @param {number} nowMs the current time (ms since the epoch)
 */
export function classify(repo, facts, nowMs) {
  if (!facts) return { repo, phase: null, unclassified: 'unknown' };
  if (!facts.agents || !facts.dev) return { repo, phase: null, unclassified: 'no-agents-branch' };

  const ahead = facts.dev.compare.aheadBy; // agents commits dev lacks
  const behind = facts.dev.compare.behindBy; // dev commits agents lacks

  // The pull requests are newest first (CREATED_AT DESC); keep the first per head.
  /** @type {Map<string, any>} */
  const prByHead = new Map();
  for (const pr of facts.prs?.nodes ?? []) {
    if (!prByHead.has(pr.headRefName)) prByHead.set(pr.headRefName, pr);
  }

  const branches = (facts.a2d?.nodes ?? [])
    .filter(b => b.name.startsWith(BRANCH_PREFIX))
    .map(b => {
      const pr = prByHead.get(b.name) ?? null;
      // A branch is cut from an agents tip that may be days old, so its tip
      // commit date alone would make a fresh branch look stale: it is as young
      // as the younger of its tip and the date in its name.
      const tipAgeHours = Math.min(
        hoursSince(b.target?.committedDate, nowMs),
        hoursSince(nameDate(b.name), nowMs),
      );
      return {
        name: b.name,
        tipAgeHours,
        // Not landed: its tip is not in dev, or it has an open pull request
        // (guide, Step 1). `toDev` compares dev against the branch, so its
        // `behindBy` counts branch commits dev lacks.
        landed: b.toDev.behindBy === 0 && !(pr && pr.state === 'OPEN'),
        pr: pr && {
          number: pr.number,
          state: pr.state,
          url: pr.url,
          checks: checksOf(pr),
          // Hours since the head's last push (null when the facts lack the
          // head commit date); the inbox's pr-red condition waits on it.
          quietHours: prQuietHours(pr, nowMs),
        },
      };
    });

  const open = branches.filter(b => !b.landed);
  const row = {
    repo,
    phase: /** @type {string | null} */ (null),
    agentsAhead: ahead,
    devAhead: behind,
    stabilisation: /** @type {string | null} */ (null),
    pr: /** @type {any} */ (null),
    branches,
  };

  if (open.length > 1) {
    row.phase = 'anomaly-several-open';
  } else if (open.length === 1) {
    const b = /** @type {(typeof branches)[number]} */ (open[0]);
    row.stabilisation = b.name;
    row.pr = b.pr;
    if (b.pr && b.pr.state === 'OPEN') {
      row.phase = openPrPhase(b.pr.checks);
    } else if (b.pr && b.pr.state === 'CLOSED') {
      row.phase = 'pr-closed-unmerged';
    } else {
      // No pull request, or one MERGED although the tip is not in dev (a squash
      // or rebase merge): the guide's definition says the branch is unlanded.
      row.phase = b.tipAgeHours > STALE_HOURS ? 'stale-stabilising' : 'stabilising';
    }
  } else if (behind > 0) {
    row.phase = 'step5-owed';
  } else if (ahead > 0) {
    row.phase = 'to-promote';
  } else {
    row.phase = 'in-sync';
  }
  return row;
}

/** Plain code-unit order, as Python compares strings (not locale order). */
function compareCodeUnits(/** @type {string} */ a, /** @type {string} */ b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

/**
 * Order rows by urgency (the {@link PHASES} order), then by repository name, as
 * promotion-status prints them; unclassified rows come last.
 *
 * @template {{ repo: string, phase: string | null, unclassified?: string }} R
 * @param {R[]} rows
 * @returns {R[]}
 */
export function byUrgency(rows) {
  const rank = (/** @type {R} */ r) =>
    r.phase !== null
      ? PHASES.indexOf(r.phase)
      : PHASES.length + UNCLASSIFIED.indexOf(r.unclassified ?? 'unknown');
  return rows.slice().sort((a, b) => rank(a) - rank(b) || compareCodeUnits(a.repo, b.repo));
}
