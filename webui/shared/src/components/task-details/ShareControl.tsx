/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Share Control (Session-Sharing M7, `Session-Sharing.md` §"The Share Control
 * (WebUI Top Bar)").
 *
 * A labelled **Share** button that lives on the Task Details breadcrumb/top-bar
 * row. Clicking it opens a menu to choose a share **mode** (View only / Can
 * suggest / Can drive — only View for a completed session, with a run-ended
 * note), an audience **scope** (gated by the tenant/operator policy), and a
 * **TTL**, then **Copy link** — which mints the capability grant (`POST
 * /sessions/{id}/shares`) and copies the returned permalink to the clipboard.
 *
 * A **Manage** panel lists the active links (mode/scope/expiry + Revoke) and the
 * live participant roster (`GET /participants`) with per-participant Remove and
 * Downgrade. A small **badge** on the button surfaces active viewers, and a
 * first-time confirmation gates minting an "Anyone with the link" share, which
 * publishes session content beyond the organization.
 */

import { createSignal, createMemo, For, Show, onMount, onCleanup, type JSX } from 'solid-js';
import type {
  ShareMode,
  ShareScope,
  ShareGrant,
  RosterEntry,
  MintShareRequest,
  MintShareResponse,
  ShareListResponse,
  SessionParticipantsResponse,
  DowngradeParticipantRequest,
  CreateAgentHarborFsShareRequest,
  CreateAgentHarborFsShareResponse,
} from '../../api.js';

// =============================================================================
// Types
// =============================================================================

/**
 * The subset of the REST client the Share Control drives. The app host passes
 * the real `@agent-harbor/rest-client` (whose methods match structurally);
 * tests inject a mock.
 */
export interface ShareControlClient {
  mintShare(sessionId: string, request: MintShareRequest): Promise<MintShareResponse>;
  listShares(sessionId: string): Promise<ShareListResponse>;
  revokeShare(sessionId: string, grantId: string): Promise<void>;
  listParticipants(sessionId: string): Promise<SessionParticipantsResponse>;
  removeParticipant(sessionId: string, participantId: string): Promise<void>;
  downgradeParticipant(
    sessionId: string,
    participantId: string,
    request?: DowngradeParticipantRequest,
  ): Promise<RosterEntry>;
  /**
   * Mints a **branch/snapshot** (code-state) share link via `POST
   * /api/v1/agentharborfs/share` — distinct from a session share (Session-Sharing M10,
   * AgentHarborFS Cross-Machine Branch Sharing). Returns an `agent-harbor://fs/...`
   * URL another machine can materialize.
   */
  createAgentHarborFsShare(
    request: CreateAgentHarborFsShareRequest,
  ): Promise<CreateAgentHarborFsShareResponse>;
}

/**
 * The AgentHarborFS branch/snapshot a session exposes, for the "Share the code /
 * branch" menu entry. Either or both may be present; the entry is disabled when
 * neither is.
 */
export interface BranchShareTarget {
  /** The AgentHarborFS branch id, if the session has one. */
  branchId?: string;
  /** The head/base filesystem snapshot id, if the session has one. */
  snapshotId?: string;
}

/** The tenant/operator sharing policy that gates the scope choice. */
export interface SharingPolicy {
  /** The scope pre-selected in the menu. */
  defaultScope: ShareScope;
  /** The broadest scope the operator permits (menu options are capped here). */
  maxScope: ShareScope;
}

/** A time-to-live choice in the menu. */
export type ShareTtl = '1h' | '24h' | '7d' | 'none';

export interface ShareControlProps {
  /** The session being shared. */
  sessionId: string;
  /** Whether the session has ended (completed → only View, with run-ended note). */
  sessionCompleted?: boolean;
  /** The sharing policy gating the scope choice. */
  policy?: SharingPolicy;
  /** The REST client seam. */
  client: ShareControlClient;
  /**
   * The AgentHarborFS branch/snapshot this session exposes, enabling the "Share the
   * code / branch" entry. When omitted, that entry is present but disabled.
   */
  branchShare?: BranchShareTarget;
  /** Clipboard seam (defaults to `navigator.clipboard.writeText`). */
  writeClipboard?: (text: string) => Promise<void>;
  /** Draw the trigger as a 28 px icon button (the page top bar); the label goes to its tooltip. */
  compact?: boolean;
  /** With `compact`: 24 px, as the breadcrumb's small icons (share, open in IDE). */
  small?: boolean;
  /**
   * The Download section at the end of the popup: the page's downloads of
   * what it shows (the conversation as Markdown / HTML / PDF, the terminal's
   * text). Absent: none.
   */
  downloads?: JSX.Element;
}

// =============================================================================
// Constants & helpers
// =============================================================================

const SCOPE_ORDER: ShareScope[] = ['org_members', 'signed_in', 'anyone_with_link'];

const SCOPE_LABEL: Record<ShareScope, string> = {
  org_members: 'People in your org',
  signed_in: 'Signed-in users',
  anyone_with_link: 'Anyone with the link',
};

const MODE_LABEL: Record<ShareMode, string> = {
  view: 'View only',
  suggest: 'Can suggest',
  drive: 'Can drive',
};

const TTL_LABEL: Record<ShareTtl, string> = {
  '1h': '1 hour',
  '24h': '24 hours',
  '7d': '7 days',
  none: 'No expiry',
};

const TTL_SECONDS: Record<ShareTtl, number | null> = {
  '1h': 60 * 60,
  '24h': 24 * 60 * 60,
  '7d': 7 * 24 * 60 * 60,
  none: null,
};

/**
 * The conservative fallback policy (Session-Sharing WS9): both the default and
 * the ceiling are the narrowest scope, so *Anyone with the link* is never a
 * default and stays an explicit opt-in. Used when the server capabilities do
 * not carry a `sharing` policy (older/local deployments, or a failed fetch).
 */
export const DEFAULT_POLICY: SharingPolicy = {
  defaultScope: 'org_members',
  maxScope: 'org_members',
};

/** A valid `ShareScope` string, or `undefined` for anything unrecognized. */
function coerceScope(value: string | undefined): ShareScope | undefined {
  return SCOPE_ORDER.find(s => s === value);
}

/**
 * Map the server capabilities `sharing` policy (Session-Sharing WS9) to a
 * {@link SharingPolicy} for the Share control. Falls back to
 * {@link DEFAULT_POLICY} when the capabilities object is absent or carries an
 * unrecognized scope, so the menu never crashes and stays conservatively capped
 * when the server says nothing.
 */
export function sharingPolicyFromCapabilities(
  sharing: { defaultScope?: string; maxScope?: string } | undefined,
): SharingPolicy {
  if (!sharing) return DEFAULT_POLICY;
  const defaultScope = coerceScope(sharing.defaultScope);
  const maxScope = coerceScope(sharing.maxScope);
  if (defaultScope == null || maxScope == null) return DEFAULT_POLICY;
  return { defaultScope, maxScope };
}

function scopeRank(scope: ShareScope): number {
  return SCOPE_ORDER.indexOf(scope);
}

/** The scopes selectable under a policy (all scopes up to and including max). */
function allowedScopes(policy: SharingPolicy): ShareScope[] {
  const ceiling = scopeRank(policy.maxScope);
  return SCOPE_ORDER.filter(s => scopeRank(s) <= ceiling);
}

/** A grant is active when it is neither revoked nor expired. */
function isActiveGrant(grant: ShareGrant, nowSecs: number): boolean {
  if (grant.revokedAt != null) return false;
  if (grant.expiresAt != null && grant.expiresAt <= nowSecs) return false;
  return true;
}

function formatExpiry(grant: ShareGrant): string {
  if (grant.expiresAt == null) return 'No expiry';
  const date = new Date(grant.expiresAt * 1000);
  return `Expires ${date.toLocaleString()}`;
}

async function defaultClipboard(text: string): Promise<void> {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    return;
  }
  throw new Error('clipboard unavailable');
}

// =============================================================================
// Component
// =============================================================================

export function ShareControl(props: ShareControlProps): JSX.Element {
  const policy = () => props.policy ?? DEFAULT_POLICY;
  const completed = () => props.sessionCompleted ?? false;

  const [menuOpen, setMenuOpen] = createSignal(false);
  const [manageOpen, setManageOpen] = createSignal(false);

  const [mode, setMode] = createSignal<ShareMode>('view');
  const [scope, setScope] = createSignal<ShareScope>(policy().defaultScope);
  const [ttl, setTtl] = createSignal<ShareTtl>('24h');

  const [shares, setShares] = createSignal<ShareGrant[]>([]);
  const [participants, setParticipants] = createSignal<RosterEntry[]>([]);
  const [busy, setBusy] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [copied, setCopied] = createSignal(false);
  const [awaitingAnyoneConfirm, setAwaitingAnyoneConfirm] = createSignal(false);
  const [confirmedAnyone, setConfirmedAnyone] = createSignal(false);

  // In-memory cache of minted permalinks keyed by mode+scope+ttl so a repeated
  // Copy for an identical grant reuses the link instead of re-minting (spec:
  // "mints the permalink (if not already minted for this mode+scope+TTL)").
  const mintedLinks = new Map<string, string>();
  const mintKey = () => `${mode()}|${scope()}|${ttl()}`;

  // ---------------------------------------------------------------------------
  // Branch/snapshot (code-state) share entry (Session-Sharing M10).
  //
  // The menu presents "Share the session" and "Share the code / branch" as two
  // distinct entries that mint and copy *independently*: the session entry mints
  // a `/s/<id>` permalink via `POST /sessions/{id}/shares`; the branch entry
  // mints an `agent-harbor://fs/...` URL via `POST /api/v1/agentharborfs/share`.
  // ---------------------------------------------------------------------------
  const [shareTarget, setShareTarget] = createSignal<'session' | 'branch'>('session');
  const [branchScope, setBranchScope] = createSignal<'branch' | 'snapshot'>('branch');
  const [branchTtl, setBranchTtl] = createSignal<ShareTtl>('24h');
  const [branchBusy, setBranchBusy] = createSignal(false);
  const [branchCopied, setBranchCopied] = createSignal(false);
  const [branchError, setBranchError] = createSignal<string | null>(null);
  const branchLinks = new Map<string, string>();

  /** The branch/snapshot scopes with a concrete identifier available to share. */
  const branchTargets = createMemo<Array<{ scope: 'branch' | 'snapshot'; identifier: string }>>(
    () => {
      const bs = props.branchShare;
      const out: Array<{ scope: 'branch' | 'snapshot'; identifier: string }> = [];
      if (bs?.branchId) out.push({ scope: 'branch', identifier: bs.branchId });
      if (bs?.snapshotId) out.push({ scope: 'snapshot', identifier: bs.snapshotId });
      return out;
    },
  );
  const hasBranchShare = createMemo(() => branchTargets().length > 0);
  const selectedBranchTarget = createMemo(
    () => branchTargets().find(t => t.scope === branchScope()) ?? branchTargets()[0],
  );

  let rootRef: HTMLDivElement | undefined;

  onMount(() => {
    if (typeof document === 'undefined') return;
    const onMouseDown = (e: MouseEvent) => {
      if (!menuOpen()) return;
      if (rootRef?.contains(e.target as Node)) return;
      closeMenu();
    };
    document.addEventListener('mousedown', onMouseDown);
    onCleanup(() => document.removeEventListener('mousedown', onMouseDown));
  });

  const availableModes = (): ShareMode[] => (completed() ? ['view'] : ['view', 'suggest', 'drive']);

  const nowSecs = () => Math.floor(Date.now() / 1000);

  const activeShares = createMemo(() => shares().filter(g => isActiveGrant(g, nowSecs())));

  // The badge counts current viewers (active, non-owner roster entries) and, as
  // a fallback while the roster is empty, the number of active links.
  const activeViewerCount = createMemo(() => {
    const viewers = participants().filter(
      p =>
        p.state === 'active' && p.kind !== 'owner' && p.kind !== 'manager' && p.kind !== 'system',
    ).length;
    return viewers > 0 ? viewers : activeShares().length;
  });

  const hasActiveShare = createMemo(() => activeShares().length > 0);

  async function refreshManage(): Promise<void> {
    try {
      const [shareList, roster] = await Promise.all([
        props.client.listShares(props.sessionId),
        props.client.listParticipants(props.sessionId),
      ]);
      setShares(shareList.shares ?? []);
      setParticipants(roster.participants ?? []);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  }

  function openMenu(): void {
    setMenuOpen(true);
    setError(null);
    setCopied(false);
    // Completed sessions can only be shared View-only.
    if (completed()) setMode('view');
    void refreshManage();
  }

  function closeMenu(): void {
    setMenuOpen(false);
    setManageOpen(false);
    setAwaitingAnyoneConfirm(false);
  }

  function toggleMenu(): void {
    if (menuOpen()) closeMenu();
    else openMenu();
  }

  async function doMintAndCopy(): Promise<void> {
    setBusy(true);
    setError(null);
    setCopied(false);
    try {
      const key = mintKey();
      let permalink = mintedLinks.get(key);
      if (!permalink) {
        const expiresAt = TTL_SECONDS[ttl()];
        const request: MintShareRequest = {
          mode: mode(),
          scope: scope(),
          ...(expiresAt != null ? { expiresAt: nowSecs() + expiresAt } : {}),
        };
        const response = await props.client.mintShare(props.sessionId, request);
        permalink = response.permalink;
        mintedLinks.set(key, permalink);
      }
      const write = props.writeClipboard ?? defaultClipboard;
      await write(permalink);
      setCopied(true);
      setAwaitingAnyoneConfirm(false);
      await refreshManage();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  function onCopyClick(): void {
    // First-time confirmation before publishing beyond the org.
    if (scope() === 'anyone_with_link' && !confirmedAnyone()) {
      setAwaitingAnyoneConfirm(true);
      return;
    }
    void doMintAndCopy();
  }

  function confirmAnyone(): void {
    setConfirmedAnyone(true);
    void doMintAndCopy();
  }

  // AgentHarborFS branch shares are short-lived; there is no "no expiry" option.
  const branchTtlString = (t: ShareTtl): string => (t === 'none' ? '7d' : t);

  async function doBranchMintAndCopy(): Promise<void> {
    const target = selectedBranchTarget();
    if (!target) {
      setBranchError('This session has no AgentHarborFS branch or snapshot to share.');
      return;
    }
    setBranchBusy(true);
    setBranchError(null);
    setBranchCopied(false);
    try {
      const key = `${target.scope}|${branchTtl()}`;
      let url = branchLinks.get(key);
      if (!url) {
        const request: CreateAgentHarborFsShareRequest = {
          identifier: target.identifier,
          scope: target.scope,
          ttl: branchTtlString(branchTtl()),
        };
        const response = await props.client.createAgentHarborFsShare(request);
        url = response.url;
        branchLinks.set(key, url);
      }
      const write = props.writeClipboard ?? defaultClipboard;
      await write(url);
      setBranchCopied(true);
    } catch (e) {
      setBranchError(e instanceof Error ? e.message : String(e));
    } finally {
      setBranchBusy(false);
    }
  }

  async function onRevoke(grantId: string): Promise<void> {
    setBusy(true);
    setError(null);
    try {
      await props.client.revokeShare(props.sessionId, grantId);
      await refreshManage();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  async function onRemoveParticipant(participantId: string): Promise<void> {
    setBusy(true);
    setError(null);
    try {
      await props.client.removeParticipant(props.sessionId, participantId);
      await refreshManage();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  async function onDowngradeParticipant(participantId: string): Promise<void> {
    setBusy(true);
    setError(null);
    try {
      await props.client.downgradeParticipant(props.sessionId, participantId, { toMode: 'view' });
      await refreshManage();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div
      ref={el => {
        rootRef = el;
      }}
      class="relative flex-shrink-0"
      data-testid="share-control"
    >
      <button
        type="button"
        onClick={toggleMenu}
        class={
          props.compact
            ? `relative inline-flex ${props.small ? 'h-6 w-6' : 'h-7 w-7'} flex-none items-center justify-center rounded-md transition-colors duration-150 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand/60 ${
                hasActiveShare() || menuOpen()
                  ? 'bg-brand/10 text-brand hover:bg-brand/15'
                  : 'text-secondary hover:bg-surface-hover hover:text-heading'
              }`
            : `flex flex-shrink-0 items-center gap-1.5 rounded border px-2 py-1 text-xs font-medium transition-colors ${
                hasActiveShare()
                  ? 'border-cyan-400/40 bg-cyan-500/10 text-cyan-200 hover:bg-cyan-500/15'
                  : 'border-bdr bg-surface-hover text-secondary hover:text-heading hover:bg-surface-card'
              }`
        }
        aria-label={props.compact ? 'Share this session' : undefined}
        aria-haspopup="dialog"
        aria-expanded={menuOpen() ? 'true' : 'false'}
        title="Share this session"
        data-testid="share-button"
      >
        <svg
          class={props.compact && !props.small ? 'h-4 w-4' : 'h-3.5 w-3.5'}
          fill="none"
          stroke="currentColor"
          viewBox="0 0 24 24"
          aria-hidden="true"
        >
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M8.684 13.342C8.886 12.938 9 12.482 9 12c0-.482-.114-.938-.316-1.342m0 2.684a3 3 0 110-2.684m0 2.684l6.632 3.316m-6.632-6l6.632-3.316m0 0a3 3 0 105.367-2.684 3 3 0 00-5.367 2.684zm0 9.316a3 3 0 105.368 2.684 3 3 0 00-5.368-2.684z"
          />
        </svg>
        <Show when={!props.compact}>
          <span>Share</span>
        </Show>
        <Show when={hasActiveShare()}>
          <span
            class={`${props.compact ? 'absolute -right-0.5 -top-0.5 h-3.5 min-w-3.5 text-[8px]' : 'ml-0.5 min-w-[1.1rem] text-[9px]'} inline-flex items-center justify-center rounded-full bg-cyan-400/30 px-1 font-semibold text-cyan-100`}
            data-testid="share-badge"
            aria-label={`${activeViewerCount()} active viewers`}
          >
            {activeViewerCount()}
          </span>
        </Show>
      </button>

      <Show when={menuOpen()}>
        <div
          // The breadcrumb's small trigger sits mid-bar: on a phone the menu spans
          // the viewport under the bar instead of running off its right edge.
          class={`absolute ${props.small ? 'left-0 max-sm:fixed max-sm:inset-x-2 max-sm:top-12 max-sm:w-auto' : 'right-0'} top-full z-50 mt-1 w-80 rounded-lg border border-bdr bg-surface-card p-3 shadow-lg shadow-black/40`}
          role="dialog"
          aria-label="Share session"
          data-testid="share-menu"
        >
          {/* What to share: the session vs. the code/branch — two distinct
              entries producing distinct links (Session-Sharing M10). */}
          <div class="mb-3">
            <div class="mb-1 text-[10px] font-semibold uppercase tracking-wider text-muted">
              What to share
            </div>
            <div
              class="flex gap-1"
              role="group"
              aria-label="What to share"
              data-testid="share-target-group"
            >
              <button
                type="button"
                onClick={() => setShareTarget('session')}
                class={`flex-1 rounded border px-2 py-1 text-xs transition-colors ${
                  shareTarget() === 'session'
                    ? 'border-cyan-400/50 bg-cyan-500/15 text-cyan-100'
                    : 'border-bdr bg-surface-hover text-secondary hover:text-heading'
                }`}
                aria-pressed={shareTarget() === 'session' ? 'true' : 'false'}
                data-testid="share-target-session"
              >
                Share the session
              </button>
              <button
                type="button"
                onClick={() => setShareTarget('branch')}
                disabled={!hasBranchShare()}
                class={`flex-1 rounded border px-2 py-1 text-xs transition-colors disabled:opacity-40 ${
                  shareTarget() === 'branch'
                    ? 'border-cyan-400/50 bg-cyan-500/15 text-cyan-100'
                    : 'border-bdr bg-surface-hover text-secondary hover:text-heading'
                }`}
                aria-pressed={shareTarget() === 'branch' ? 'true' : 'false'}
                title={
                  hasBranchShare()
                    ? 'Share the code / branch (filesystem state)'
                    : 'This session has no AgentHarborFS branch or snapshot to share'
                }
                data-testid="share-target-branch"
              >
                Share the code / branch
              </button>
            </div>
            <p class="mt-1 text-[10px] text-muted" data-testid="share-target-help">
              <Show
                when={shareTarget() === 'session'}
                fallback="Shares the code / branch — the filesystem state — so another machine can materialize it. This is a separate link from the session share."
              >
                Shares the live run and its conversation. Use "Share the code / branch" to hand out
                the filesystem state instead.
              </Show>
            </p>
          </div>

          <Show when={shareTarget() === 'branch'}>
            <div data-testid="share-branch-panel">
              {/* Branch/snapshot scope */}
              <Show when={branchTargets().length > 1}>
                <div class="mb-3">
                  <label class="mb-1 block text-[10px] font-semibold uppercase tracking-wider text-muted">
                    What code state
                  </label>
                  <select
                    class="w-full rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none"
                    value={branchScope()}
                    onInput={e => setBranchScope(e.currentTarget.value as 'branch' | 'snapshot')}
                    data-testid="share-branch-scope-select"
                  >
                    <For each={branchTargets()}>
                      {t => (
                        <option value={t.scope}>
                          {t.scope === 'branch' ? 'Branch' : 'Snapshot'}
                        </option>
                      )}
                    </For>
                  </select>
                </div>
              </Show>

              {/* Branch TTL */}
              <div class="mb-3">
                <label class="mb-1 block text-[10px] font-semibold uppercase tracking-wider text-muted">
                  Expiry
                </label>
                <select
                  class="w-full rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none"
                  value={branchTtl()}
                  onInput={e => setBranchTtl(e.currentTarget.value as ShareTtl)}
                  data-testid="share-branch-ttl-select"
                >
                  <For each={['1h', '24h', '7d'] as ShareTtl[]}>
                    {t => <option value={t}>{TTL_LABEL[t]}</option>}
                  </For>
                </select>
              </div>

              <button
                type="button"
                onClick={() => void doBranchMintAndCopy()}
                disabled={branchBusy() || !hasBranchShare()}
                class="w-full rounded bg-cyan-500/80 px-2 py-1.5 text-xs font-medium text-black transition-colors hover:bg-cyan-400 disabled:opacity-50"
                data-testid="share-branch-copy-link"
              >
                {branchCopied() ? 'Link copied' : 'Copy code / branch link'}
              </button>

              <Show when={branchError()}>
                <p class="mt-2 text-[10px] text-red-400" data-testid="share-branch-error">
                  {branchError()}
                </p>
              </Show>
            </div>
          </Show>

          <Show when={shareTarget() === 'session'}>
            {/* Share mode */}
            <div class="mb-3">
              <div class="mb-1 text-[10px] font-semibold uppercase tracking-wider text-muted">
                Share mode
              </div>
              <div
                class="flex gap-1"
                role="group"
                aria-label="Share mode"
                data-testid="share-mode-group"
              >
                <For each={availableModes()}>
                  {m => (
                    <button
                      type="button"
                      onClick={() => setMode(m)}
                      class={`flex-1 rounded border px-2 py-1 text-xs transition-colors ${
                        mode() === m
                          ? 'border-cyan-400/50 bg-cyan-500/15 text-cyan-100'
                          : 'border-bdr bg-surface-hover text-secondary hover:text-heading'
                      }`}
                      aria-pressed={mode() === m ? 'true' : 'false'}
                      data-testid={`share-mode-${m}`}
                    >
                      {MODE_LABEL[m]}
                    </button>
                  )}
                </For>
              </div>
              <Show when={completed()}>
                <p class="mt-1 text-[10px] text-muted" data-testid="share-run-ended-note">
                  The run has ended — viewers replay the recording.
                </p>
              </Show>
            </div>

            {/* Scope */}
            <div class="mb-3">
              <label class="mb-1 block text-[10px] font-semibold uppercase tracking-wider text-muted">
                Who can open the link
              </label>
              <select
                class="w-full rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none"
                value={scope()}
                onInput={e => {
                  setScope(e.currentTarget.value as ShareScope);
                  setAwaitingAnyoneConfirm(false);
                }}
                data-testid="share-scope-select"
              >
                <For each={allowedScopes(policy())}>
                  {s => <option value={s}>{SCOPE_LABEL[s]}</option>}
                </For>
              </select>
            </div>

            {/* TTL */}
            <div class="mb-3">
              <label class="mb-1 block text-[10px] font-semibold uppercase tracking-wider text-muted">
                Expiry
              </label>
              <select
                class="w-full rounded border border-bdr bg-surface-hover px-2 py-1 text-xs text-secondary focus:border-brand/50 focus:outline-none"
                value={ttl()}
                onInput={e => setTtl(e.currentTarget.value as ShareTtl)}
                data-testid="share-ttl-select"
              >
                <For each={Object.keys(TTL_LABEL) as ShareTtl[]}>
                  {t => <option value={t}>{TTL_LABEL[t]}</option>}
                </For>
              </select>
            </div>

            {/* First-time "Anyone with the link" confirmation */}
            <Show when={awaitingAnyoneConfirm()}>
              <div
                class="mb-3 rounded border border-amber-400/40 bg-amber-500/10 p-2"
                data-testid="share-anyone-confirm"
              >
                <p class="text-[11px] text-amber-100">
                  This publishes session content to <strong>anyone with the link</strong>, beyond
                  your organization. Secrets and credentials are redacted. Continue?
                </p>
                <div class="mt-2 flex justify-end gap-1">
                  <button
                    type="button"
                    onClick={() => setAwaitingAnyoneConfirm(false)}
                    class="rounded border border-bdr px-2 py-0.5 text-[11px] text-secondary hover:text-heading"
                    data-testid="share-anyone-cancel"
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    onClick={confirmAnyone}
                    class="rounded bg-amber-500/80 px-2 py-0.5 text-[11px] font-medium text-black hover:bg-amber-400"
                    data-testid="share-anyone-continue"
                  >
                    Share anyway
                  </button>
                </div>
              </div>
            </Show>

            {/* Copy link */}
            <button
              type="button"
              onClick={onCopyClick}
              disabled={busy()}
              class="w-full rounded bg-cyan-500/80 px-2 py-1.5 text-xs font-medium text-black transition-colors hover:bg-cyan-400 disabled:opacity-50"
              data-testid="share-copy-link"
            >
              {copied() ? 'Link copied' : 'Copy link'}
            </button>

            <Show when={error()}>
              <p class="mt-2 text-[10px] text-red-400" data-testid="share-error">
                {error()}
              </p>
            </Show>

            {/* Manage toggle */}
            <button
              type="button"
              onClick={() => setManageOpen(v => !v)}
              class="mt-3 flex w-full items-center justify-between rounded px-1 py-1 text-[11px] text-secondary hover:text-heading"
              data-testid="share-manage-toggle"
            >
              <span>Manage participants &amp; links</span>
              <span class="text-muted">{manageOpen() ? '▲' : '▼'}</span>
            </button>

            <Show when={manageOpen()}>
              <div class="mt-1 border-t border-bdr-subtle pt-2" data-testid="share-manage-panel">
                {/* Active links */}
                <div class="mb-2 text-[10px] font-semibold uppercase tracking-wider text-muted">
                  Active links
                </div>
                <Show
                  when={activeShares().length > 0}
                  fallback={<p class="text-[11px] text-muted">No active links.</p>}
                >
                  <ul class="space-y-1" data-testid="share-links-list">
                    <For each={activeShares()}>
                      {grant => (
                        <li
                          class="flex items-center justify-between gap-2 rounded bg-surface-hover px-2 py-1"
                          data-testid={`share-link-${grant.id}`}
                        >
                          <div class="min-w-0">
                            <div class="truncate text-[11px] text-secondary">
                              {MODE_LABEL[grant.mode]} · {SCOPE_LABEL[grant.scope]}
                            </div>
                            <div class="truncate text-[9px] text-muted">{formatExpiry(grant)}</div>
                          </div>
                          <button
                            type="button"
                            onClick={() => void onRevoke(grant.id)}
                            disabled={busy()}
                            class="flex-shrink-0 rounded border border-red-400/40 px-1.5 py-0.5 text-[10px] text-red-300 hover:bg-red-500/10 disabled:opacity-50"
                            data-testid={`share-revoke-${grant.id}`}
                          >
                            Revoke
                          </button>
                        </li>
                      )}
                    </For>
                  </ul>
                </Show>

                {/* Participants */}
                <div class="mb-2 mt-3 text-[10px] font-semibold uppercase tracking-wider text-muted">
                  Participants
                </div>
                <Show
                  when={participants().length > 0}
                  fallback={<p class="text-[11px] text-muted">No participants yet.</p>}
                >
                  <ul class="space-y-1" data-testid="share-participants-list">
                    <For each={participants()}>
                      {p => (
                        <li
                          class="flex items-center justify-between gap-2 rounded bg-surface-hover px-2 py-1"
                          data-testid={`share-participant-${p.participant_id}`}
                        >
                          <div class="min-w-0">
                            <div class="truncate text-[11px] text-secondary">{p.display_name}</div>
                            <div class="truncate text-[9px] text-muted">
                              {p.kind} · {p.state}
                              {p.trust === 'untrusted' ? ' · view' : ''}
                            </div>
                          </div>
                          <Show when={p.kind !== 'owner' && p.state !== 'left'}>
                            <div class="flex flex-shrink-0 gap-1">
                              <Show when={p.trust !== 'untrusted'}>
                                <button
                                  type="button"
                                  onClick={() => void onDowngradeParticipant(p.participant_id)}
                                  disabled={busy()}
                                  class="rounded border border-bdr px-1.5 py-0.5 text-[10px] text-secondary hover:text-heading disabled:opacity-50"
                                  data-testid={`share-downgrade-${p.participant_id}`}
                                >
                                  Downgrade
                                </button>
                              </Show>
                              <button
                                type="button"
                                onClick={() => void onRemoveParticipant(p.participant_id)}
                                disabled={busy()}
                                class="rounded border border-red-400/40 px-1.5 py-0.5 text-[10px] text-red-300 hover:bg-red-500/10 disabled:opacity-50"
                                data-testid={`share-remove-${p.participant_id}`}
                              >
                                Remove
                              </button>
                            </div>
                          </Show>
                        </li>
                      )}
                    </For>
                  </ul>
                </Show>
              </div>
            </Show>
          </Show>
          {/* The downloads of what the centre shows (the operator, 2026-11-19: "The
              download buttons are nested under the share popup"). */}
          <Show when={props.downloads}>
            <section
              class="mt-3 border-t border-bdr-subtle pt-2"
              aria-label="Download"
              data-testid="share-downloads"
            >
              <div class="mb-1 text-[10px] font-semibold uppercase tracking-wider text-muted">
                Download
              </div>
              <div class="flex flex-wrap items-center gap-1">{props.downloads}</div>
            </section>
          </Show>
        </div>
      </Show>
    </div>
  );
}

export default ShareControl;
