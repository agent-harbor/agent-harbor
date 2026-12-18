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

import {
  createEffect,
  createSignal,
  createMemo,
  For,
  Show,
  onMount,
  onCleanup,
  type JSX,
} from 'solid-js';
import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '../../lib/popup-position.js';
import { currentLocalizer, format, t, tn, useProvidedLocalizer } from '../../l10n';
import { MESSAGE_SLOT, aroundSlot } from '../common/message-slot.js';
import { barIconButtonClass } from './bar-icon-button.js';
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

/** The share menu's width (w-80; clamped to the viewport by the popup helper). */
const SHARE_MENU_WIDTH_PX = 320;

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

/** Who can open a link of a scope, as the menu and the links list say it. */
function scopeLabel(scope: ShareScope): string {
  switch (scope) {
    case 'org_members':
      return format(t`People in your org`);
    case 'signed_in':
      return format(t`Signed-in users`);
    case 'anyone_with_link':
      return format(t`Anyone with the link`);
  }
}

/** What a share mode lets its holder do. */
function modeLabel(mode: ShareMode): string {
  switch (mode) {
    case 'view':
      return format(t`View only`);
    case 'suggest':
      return format(t`Can suggest`);
    case 'drive':
      return format(t`Can drive`);
  }
}

/** A link that never expires (the TTL choice, a listed link). */
const noExpiryLabel = () => format(t`No expiry`);

/** A time-to-live of whole hours. */
function hoursLabel(count: number): string {
  return format(tn('{$count} hour', '{$count} hours', { count }));
}

/** A dialog's dismiss button (the confirmation here, the snapshot browser's dialogs). */
export const cancelLabel = () => format(t({ ctx: 'dismiss a dialog' })`Cancel`);

/** A time-to-live choice as the menu lists it. */
function ttlLabel(ttl: ShareTtl): string {
  switch (ttl) {
    case '1h':
      return hoursLabel(1);
    case '24h':
      return hoursLabel(24);
    case '7d': {
      const count = 7;
      return format(tn('{$count} day', '{$count} days', { count }));
    }
    case 'none':
      return noExpiryLabel();
  }
}

/** The TTL choices, in the menu's order. */
const TTL_ORDER: readonly ShareTtl[] = ['1h', '24h', '7d', 'none'];

/**
 * A roster participant's kind as the roster shows it: the server's word,
 * which a translation may say in its own words.
 */
function participantKindLabel(kind: string): string {
  switch (kind) {
    case 'owner':
      return format(t({ ctx: 'session participant kind' })`owner`);
    case 'collaborator':
      return format(t({ ctx: 'session participant kind' })`collaborator`);
    case 'manager':
      return format(t({ ctx: 'session participant kind' })`manager`);
    case 'channel_participant':
      return format(
        t({
          ctx: 'session participant kind',
          comment:
            'A participant who joined through a chat channel; shown as the identifier in English',
        })`channel_participant`,
      );
    case 'peer_agent':
      return format(
        t({
          ctx: 'session participant kind',
          comment: 'Another agent taking part; shown as the identifier in English',
        })`peer_agent`,
      );
    case 'system':
      return format(t({ ctx: 'session participant kind' })`system`);
    default:
      return kind;
  }
}

/** A roster participant's liveness as the roster shows it. */
function participantStateLabel(state: string): string {
  switch (state) {
    case 'active':
      return format(t({ ctx: 'session participant state' })`active`);
    case 'idle':
      return format(t({ ctx: 'session participant state' })`idle`);
    case 'left':
      return format(t({ ctx: 'session participant state' })`left`);
    default:
      return state;
  }
}

/** The share button's name and tooltip. */
const shareThisSessionLabel = () => format(t`Share this session`);
/** The target switch's heading and group name. */
const whatToShareLabel = () => format(t`What to share`);
/** The mode switch's heading and group name. */
const shareModeLabel = () => format(t`Share mode`);
/** The TTL select's label. */
const expiryLabel = () => format(t`Expiry`);
/** A copy button after its link was copied. */
const linkCopiedLabel = () => format(t`Link copied`);
/** The downloads section's heading and name. */
const downloadLabel = () => format(t({ ctx: 'noun' })`Download`);
/** The branch target is offered with nothing to share. */
const noBranchToShare = () =>
  format(t`This session has no AgentHarborFS branch or snapshot to share.`);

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
  if (grant.expiresAt == null) return noExpiryLabel();
  const locale = (useProvidedLocalizer() ?? currentLocalizer()).locale;
  const date = new Date(grant.expiresAt * 1000).toLocaleString(locale);
  return format(t({ comment: 'date: the date and time the link expires' })`Expires ${date}`);
}

async function defaultClipboard(text: string): Promise<void> {
  if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    return;
  }
  // Shown in the menu as the copy's error.
  throw new Error(format(t`clipboard unavailable`));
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
    () => branchTargets().find(target => target.scope === branchScope()) ?? branchTargets()[0],
  );

  let rootRef: HTMLDivElement | undefined;
  let buttonRef: HTMLButtonElement | undefined;
  let menuRef: HTMLDivElement | undefined;
  // The menu is placed by the shared popup helper (POP-11, POP-54): under the
  // trigger, start-aligned for the crumb trigger, end-aligned otherwise, its
  // edges settled against the columns and cards under it.
  const [menuAt, setMenuAt] = createSignal<AnchoredPopupPosition | null>(null);
  createEffect(() => {
    if (!menuOpen()) {
      setMenuAt(null);
      return;
    }
    const place = (height?: number) => {
      if (!buttonRef) return;
      setMenuAt(
        anchoredPopupPosition(buttonRef, SHARE_MENU_WIDTH_PX, {
          side: 'below',
          align: props.small ? 'start' : 'end',
          ...(height !== undefined ? { height } : {}),
        }),
      );
    };
    place();
    onCleanup(
      followAnchor(
        () => buttonRef,
        place,
        () => menuRef,
      ),
    );
  });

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
  const activeViewersLabel = () => {
    const count = activeViewerCount();
    return format(tn('{$count} active viewer', '{$count} active viewers', { count }));
  };
  // The first-time confirmation, one sentence with its audience in bold.
  const anyoneConfirmText = () => {
    const audience = MESSAGE_SLOT;
    return aroundSlot(
      format(
        t({
          comment: 'audience: "anyone with the link", drawn in bold (translated on its own)',
        })`This publishes session content to ${audience}, beyond your organization. Secrets and credentials are redacted. Continue?`,
      ),
    );
  };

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
  const branchTtlString = (choice: ShareTtl): string => (choice === 'none' ? '7d' : choice);

  async function doBranchMintAndCopy(): Promise<void> {
    const target = selectedBranchTarget();
    if (!target) {
      setBranchError(noBranchToShare());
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
        ref={el => {
          buttonRef = el;
        }}
        type="button"
        onClick={toggleMenu}
        class={
          props.compact
            ? `relative ${barIconButtonClass({ size: props.small ? 'sm' : 'md', on: hasActiveShare() || menuOpen() })}`
            : `flex flex-shrink-0 items-center gap-1.5 rounded border px-2 py-1 text-xs font-medium transition-colors ${
                hasActiveShare()
                  ? 'border-brand-primary/50 bg-brand-primary/10 text-brand-primary hover:bg-brand-primary/15'
                  : 'border-bdr bg-surface-hover text-secondary hover:text-heading hover:bg-surface-card'
              }`
        }
        aria-label={props.compact ? shareThisSessionLabel() : undefined}
        aria-haspopup="dialog"
        aria-expanded={menuOpen() ? 'true' : 'false'}
        title={shareThisSessionLabel()}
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
          <span>{format(t({ ctx: 'verb' })`Share`)}</span>
        </Show>
        <Show when={hasActiveShare()}>
          <span
            class={`${props.compact ? 'absolute -end-1 -top-1 h-4 min-w-4' : 'ms-0.5 h-4 min-w-4'} inline-flex items-center justify-center rounded-full bg-brand-primary px-1 text-[11px] font-semibold leading-none tabular-nums text-inverse`}
            data-testid="share-badge"
            aria-label={activeViewersLabel()}
          >
            {activeViewerCount()}
          </span>
        </Show>
      </button>

      <Show when={menuOpen()}>
        <div
          ref={el => {
            menuRef = el;
          }}
          // `fixed` at the helper's place (clamped 8 px inside the viewport, so
          // on a phone it spans the viewport under the bar); until it is
          // measured, under the trigger.
          class={`z-50 overflow-y-auto popup-surface p-3 ${
            menuAt() ? 'fixed' : `absolute top-full mt-1 w-80 ${props.small ? 'start-0' : 'end-0'}`
          }`}
          style={menuAt() ? anchoredPopupStyle(menuAt()!) : undefined}
          role="dialog"
          aria-label={format(t`Share session`)}
          data-testid="share-menu"
        >
          {/* What to share: the session vs. the code/branch — two distinct
              entries producing distinct links (Session-Sharing M10). */}
          <div class="mb-3">
            <div class="popup-section-label mb-1 px-0 pt-0">{whatToShareLabel()}</div>
            <div
              class="segmented flex w-full"
              role="group"
              aria-label={whatToShareLabel()}
              data-testid="share-target-group"
            >
              <button
                type="button"
                onClick={() => setShareTarget('session')}
                class="segmented-item"
                aria-pressed={shareTarget() === 'session' ? 'true' : 'false'}
                data-testid="share-target-session"
              >
                {format(t`Share the session`)}
              </button>
              <button
                type="button"
                onClick={() => setShareTarget('branch')}
                disabled={!hasBranchShare()}
                class="segmented-item"
                aria-pressed={shareTarget() === 'branch' ? 'true' : 'false'}
                title={
                  hasBranchShare()
                    ? format(t`Share the code / branch (filesystem state)`)
                    : format(t`This session has no AgentHarborFS branch or snapshot to share`)
                }
                data-testid="share-target-branch"
              >
                {format(t`Share the code / branch`)}
              </button>
            </div>
            <p class="popup-item-meta mt-1" data-testid="share-target-help">
              <Show
                when={shareTarget() === 'session'}
                fallback={format(
                  t`Shares the code / branch — the filesystem state — so another machine can materialize it. This is a separate link from the session share.`,
                )}
              >
                {format(
                  t`Shares the live run and its conversation. Use "Share the code / branch" to hand out the filesystem state instead.`,
                )}
              </Show>
            </p>
          </div>

          <Show when={shareTarget() === 'branch'}>
            <div data-testid="share-branch-panel">
              {/* Branch/snapshot scope */}
              <Show when={branchTargets().length > 1}>
                <div class="mb-3">
                  <label class="popup-section-label mb-1 px-0 pt-0 block">
                    {format(t`What code state`)}
                  </label>
                  <select
                    class="w-full"
                    value={branchScope()}
                    onInput={e => setBranchScope(e.currentTarget.value as 'branch' | 'snapshot')}
                    data-testid="share-branch-scope-select"
                  >
                    <For each={branchTargets()}>
                      {target => (
                        <option value={target.scope}>
                          {target.scope === 'branch'
                            ? format(t({ ctx: 'code state to share' })`Branch`)
                            : format(t({ ctx: 'code state to share' })`Snapshot`)}
                        </option>
                      )}
                    </For>
                  </select>
                </div>
              </Show>

              {/* Branch TTL */}
              <div class="mb-3">
                <label class="popup-section-label mb-1 px-0 pt-0 block">{expiryLabel()}</label>
                <select
                  class="w-full"
                  value={branchTtl()}
                  onInput={e => setBranchTtl(e.currentTarget.value as ShareTtl)}
                  data-testid="share-branch-ttl-select"
                >
                  <For each={['1h', '24h', '7d'] as ShareTtl[]}>
                    {choice => <option value={choice}>{ttlLabel(choice)}</option>}
                  </For>
                </select>
              </div>

              <button
                type="button"
                onClick={() => void doBranchMintAndCopy()}
                disabled={branchBusy() || !hasBranchShare()}
                class="btn btn-primary w-full"
                data-testid="share-branch-copy-link"
              >
                {branchCopied() ? linkCopiedLabel() : format(t`Copy code / branch link`)}
              </button>

              <Show when={branchError()}>
                <p class="mt-2 text-xs text-status-error" data-testid="share-branch-error">
                  {branchError()}
                </p>
              </Show>
            </div>
          </Show>

          <Show when={shareTarget() === 'session'}>
            {/* Share mode */}
            <div class="mb-3">
              <div class="popup-section-label mb-1 px-0 pt-0">{shareModeLabel()}</div>
              <div
                class="segmented flex w-full"
                role="group"
                aria-label={shareModeLabel()}
                data-testid="share-mode-group"
              >
                <For each={availableModes()}>
                  {m => (
                    <button
                      type="button"
                      onClick={() => setMode(m)}
                      class="segmented-item"
                      aria-pressed={mode() === m ? 'true' : 'false'}
                      data-testid={`share-mode-${m}`}
                    >
                      {modeLabel(m)}
                    </button>
                  )}
                </For>
              </div>
              <Show when={completed()}>
                <p class="popup-item-meta mt-1" data-testid="share-run-ended-note">
                  {format(t`The run has ended — viewers replay the recording.`)}
                </p>
              </Show>
            </div>

            {/* Scope */}
            <div class="mb-3">
              <label class="popup-section-label mb-1 px-0 pt-0 block">
                {format(t`Who can open the link`)}
              </label>
              <select
                class="w-full"
                value={scope()}
                onInput={e => {
                  setScope(e.currentTarget.value as ShareScope);
                  setAwaitingAnyoneConfirm(false);
                }}
                data-testid="share-scope-select"
              >
                <For each={allowedScopes(policy())}>
                  {s => <option value={s}>{scopeLabel(s)}</option>}
                </For>
              </select>
            </div>

            {/* TTL */}
            <div class="mb-3">
              <label class="popup-section-label mb-1 px-0 pt-0 block">{expiryLabel()}</label>
              <select
                class="w-full"
                value={ttl()}
                onInput={e => setTtl(e.currentTarget.value as ShareTtl)}
                data-testid="share-ttl-select"
              >
                <For each={TTL_ORDER}>
                  {choice => <option value={choice}>{ttlLabel(choice)}</option>}
                </For>
              </select>
            </div>

            {/* First-time "Anyone with the link" confirmation */}
            <Show when={awaitingAnyoneConfirm()}>
              <div
                class="mb-3 rounded-md border border-status-warning/50 bg-status-warning/10 p-2"
                data-testid="share-anyone-confirm"
              >
                <p class="text-xs text-primary">
                  {anyoneConfirmText()[0]}
                  <strong>
                    {format(t({ ctx: 'share audience, inside a sentence' })`anyone with the link`)}
                  </strong>
                  {anyoneConfirmText()[1]}
                </p>
                <div class="mt-2 flex justify-end gap-1">
                  <button
                    type="button"
                    onClick={() => setAwaitingAnyoneConfirm(false)}
                    class="btn btn-secondary btn-sm"
                    data-testid="share-anyone-cancel"
                  >
                    {cancelLabel()}
                  </button>
                  <button
                    type="button"
                    onClick={confirmAnyone}
                    class="btn btn-danger btn-sm"
                    data-testid="share-anyone-continue"
                  >
                    {format(t`Share anyway`)}
                  </button>
                </div>
              </div>
            </Show>

            {/* Copy link */}
            <button
              type="button"
              onClick={onCopyClick}
              disabled={busy()}
              class="btn btn-primary w-full"
              data-testid="share-copy-link"
            >
              {copied() ? linkCopiedLabel() : format(t`Copy link`)}
            </button>

            <Show when={error()}>
              <p class="mt-2 text-xs text-status-error" data-testid="share-error">
                {error()}
              </p>
            </Show>

            {/* Manage toggle */}
            <button
              type="button"
              onClick={() => setManageOpen(v => !v)}
              class="popup-item mt-3 justify-between px-1 text-xs text-secondary"
              aria-expanded={manageOpen()}
              data-testid="share-manage-toggle"
            >
              <span>{format(t`Manage participants & links`)}</span>
              <svg
                class={`h-3.5 w-3.5 flex-none text-muted transition-transform ${manageOpen() ? 'rotate-180' : ''}`}
                fill="none"
                viewBox="0 0 24 24"
                stroke="currentColor"
                stroke-width="2"
                aria-hidden="true"
              >
                <path stroke-linecap="round" stroke-linejoin="round" d="M19 9l-7 7-7-7" />
              </svg>
            </button>

            <Show when={manageOpen()}>
              <div class="mt-1 border-t border-bdr-subtle pt-2" data-testid="share-manage-panel">
                {/* Active links */}
                <div class="popup-section-label mb-1 px-0 pt-0">{format(t`Active links`)}</div>
                <Show
                  when={activeShares().length > 0}
                  fallback={<p class="popup-item-meta">{format(t`No active links.`)}</p>}
                >
                  <ul class="space-y-1" data-testid="share-links-list">
                    <For each={activeShares()}>
                      {grant => (
                        <li
                          class="flex items-center justify-between gap-2 rounded bg-surface-hover px-2 py-1"
                          data-testid={`share-link-${grant.id}`}
                        >
                          <div class="min-w-0">
                            <div class="truncate text-xs text-secondary">
                              {modeLabel(grant.mode)} · {scopeLabel(grant.scope)}
                            </div>
                            <div class="popup-item-meta truncate text-[11px]">
                              {formatExpiry(grant)}
                            </div>
                          </div>
                          <button
                            type="button"
                            onClick={() => void onRevoke(grant.id)}
                            disabled={busy()}
                            class="btn btn-danger btn-sm flex-shrink-0"
                            data-testid={`share-revoke-${grant.id}`}
                          >
                            {format(t`Revoke`)}
                          </button>
                        </li>
                      )}
                    </For>
                  </ul>
                </Show>

                {/* Participants */}
                <div class="popup-section-label mb-1 mt-3 px-0 pt-0">{format(t`Participants`)}</div>
                <Show
                  when={participants().length > 0}
                  fallback={<p class="popup-item-meta">{format(t`No participants yet.`)}</p>}
                >
                  <ul class="space-y-1" data-testid="share-participants-list">
                    <For each={participants()}>
                      {p => (
                        <li
                          class="flex items-center justify-between gap-2 rounded bg-surface-hover px-2 py-1"
                          data-testid={`share-participant-${p.participant_id}`}
                        >
                          <div class="min-w-0">
                            <div class="truncate text-xs text-secondary" dir="auto">
                              {p.display_name}
                            </div>
                            <div class="popup-item-meta truncate text-[11px]">
                              {participantKindLabel(p.kind)} · {participantStateLabel(p.state)}
                              {p.trust === 'untrusted'
                                ? ` · ${format(t({ ctx: 'an untrusted participant can only view' })`view`)}`
                                : ''}
                            </div>
                          </div>
                          <Show when={p.kind !== 'owner' && p.state !== 'left'}>
                            <div class="flex flex-shrink-0 gap-1">
                              <Show when={p.trust !== 'untrusted'}>
                                <button
                                  type="button"
                                  onClick={() => void onDowngradeParticipant(p.participant_id)}
                                  disabled={busy()}
                                  class="btn btn-secondary btn-sm"
                                  data-testid={`share-downgrade-${p.participant_id}`}
                                >
                                  {format(t({ ctx: 'verb' })`Downgrade`)}
                                </button>
                              </Show>
                              <button
                                type="button"
                                onClick={() => void onRemoveParticipant(p.participant_id)}
                                disabled={busy()}
                                class="btn btn-danger btn-sm"
                                data-testid={`share-remove-${p.participant_id}`}
                              >
                                {format(t({ ctx: 'verb' })`Remove`)}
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
              aria-label={downloadLabel()}
              data-testid="share-downloads"
            >
              <div class="popup-section-label mb-1 px-0 pt-0">{downloadLabel()}</div>
              <div class="flex flex-wrap items-center gap-1">{props.downloads}</div>
            </section>
          </Show>
        </div>
      </Show>
    </div>
  );
}

export default ShareControl;
