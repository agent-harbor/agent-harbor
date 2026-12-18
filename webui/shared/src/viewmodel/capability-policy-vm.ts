/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Capability Policy ViewModel (specs/Interactive-Login-Requests.md APR-AREQ7
 * to APR-AREQ11): Settings → Capability policy.
 *
 * The page where a workspace admin sets, for every capability, whether its
 * step runs unattended, waits for a person, or is denied. The VM holds the
 * workspace policy and the organization's, the registry with each
 * capability's effective effects per context and tier, and the presets; it
 * keeps a draft (the preset and the entries the admin edits) and drives the
 * save through three steps:
 *
 *   1. review: the server previews the change and lists every capability
 *      whose effect would change, and whether saving needs the person's
 *      confirmation of APR-AREQ6 (a `spend` or `binding` capability made
 *      unattended) and which unattended entries carry no limits;
 *   2. save: a JSON merge patch based on the revision the page read, so a
 *      change another admin made in between is refused (409) rather than
 *      overwritten; on a hosted deployment the person first confirms with a
 *      passkey, locally the server asks the operating system;
 *   3. after a loosening: the pending requests the new policy would settle,
 *      which the admin may settle as their own approvals.
 *
 * Every effect shown is the server's resolution: the VM never resolves an
 * effect itself. Same pure-ViewModel pattern as `approval-request-vm.ts`: no
 * framework imports, REST calls injected, deterministic under test.
 */

import type {
  CapabilityPolicy,
  CapabilitySummary,
  ContextEffect,
  EffectChange,
  EffectSource,
  PendingSettlements,
  PolicyChangeRecord,
  PolicyEntry,
  PolicyPreset,
  PolicyPreview,
  PresetDescription,
} from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

export type { PolicyPreview };

/** The REST calls the page makes. */
export interface CapabilityPolicyApi {
  getPolicy(workspace?: string): Promise<CapabilityPolicy[]>;
  listCapabilities(workspace: string): Promise<CapabilitySummary[]>;
  listPresets(): Promise<PresetDescription[]>;
  preview(patch: PolicyPatch, revision: number, workspace?: string): Promise<PolicyPreview>;
  patch(patch: PolicyPatch, revision: number, workspace?: string): Promise<CapabilityPolicy>;
  listPendingSettlements(workspace?: string): Promise<PendingSettlements>;
  settlePending(requestIds: string[], workspace?: string): Promise<PendingSettlements>;
  /** A hosted deployment's passkey ceremony (purpose `payment_capability`). */
  confirmWithPasskey?(): Promise<void>;
}

/** A merge patch of the workspace policy: the preset and the changed entries. */
export interface PolicyPatch {
  preset?: PolicyPreset;
  effects?: Record<string, PolicyEntry | null>;
}

/** One row of the policy table: a capability, or one tier of it. */
export interface PolicyRow {
  family: string;
  capability: string;
  /** The tier, when the capability's tiers have different effects. */
  tier?: string;
  className: string;
  session: ContextEffect;
  trigger?: ContextEffect;
  /** Whether the workspace defaults give every session this capability (APR-AREQ4). */
  defaultGrant: boolean;
}

/** Where the page is. */
export type PolicyStage = 'loading' | 'editing' | 'reviewing' | 'saving' | 'saved';

/** A source in words, for the table's source column. */
export function describeSource(source: EffectSource): string {
  switch (source.kind) {
    case 'entry': {
      const key = source.key;
      return format(
        t({
          comment: 'key: the policy entry key, e.g. a capability name or family:x',
        })`entry ${key}`,
      );
    }
    case 'preset': {
      const preset = source.preset;
      const key = source.key;
      return format(
        t({
          comment: 'preset: the policy preset name; key: the entry key inside it',
        })`preset ${preset} (${key})`,
      );
    }
    case 'default':
      return format(t({ ctx: 'policy source' })`default`);
    case 'refines': {
      const capability = source.capability;
      return format(
        t({ comment: 'capability: the capability name this one refines' })`refines ${capability}`,
      );
    }
    case 'sessionDeny': {
      const by = source.by;
      return format(
        t({ comment: 'by: who denied the capability for the session' })`session deny (${by})`,
      );
    }
    case 'cap': {
      const key = source.key;
      return source.layer === 'workspace-file'
        ? format(
            t({
              comment: 'key: the entry key in the workspace policy file',
            })`workspace file (${key})`,
          )
        : format(
            t({ comment: 'key: the entry key of the organization cap' })`organization cap (${key})`,
          );
    }
    default:
      return format(t({ ctx: 'policy source' })`unknown`);
  }
}

/** A change in words, for the review step. */
export function describeChange(change: EffectChange): string {
  const tier = change.tier ? ` [${change.tier}]` : '';
  return `${change.capability}${tier} (${change.context}): ${change.before} → ${change.after}`;
}

/** Whether a change makes a capability looser somewhere. */
export function isLoosening(changes: EffectChange[]): boolean {
  const rank = { unattended: 0, approval: 1, denied: 2 } as const;
  return changes.some(change => rank[change.after] < rank[change.before]);
}

/**
 * The rows of the policy table, by family, one per capability, or one per
 * tier where the capability's tiers' effects differ (APR-AREQ11).
 */
export function policyRows(capabilities: CapabilitySummary[], defaults: string[]): PolicyRow[] {
  const rows: PolicyRow[] = [];
  for (const capability of capabilities) {
    const effects = capability.effects ?? [];
    const same =
      effects.length > 0 &&
      effects.every(
        row =>
          row.session.effect === effects[0]?.session.effect &&
          row.trigger?.effect === effects[0]?.trigger?.effect,
      );
    const shown = same ? effects.slice(0, 1) : effects;
    for (const row of shown) {
      rows.push({
        family: capability.family,
        capability: capability.name,
        ...(same || row.tier === undefined ? {} : { tier: row.tier }),
        className: capability.class,
        session: row.session,
        ...(row.trigger ? { trigger: row.trigger } : {}),
        defaultGrant: defaults.includes(capability.name),
      });
    }
  }
  return rows.sort((a, b) =>
    a.family === b.family
      ? a.capability.localeCompare(b.capability)
      : a.family.localeCompare(b.family),
  );
}

export class CapabilityPolicyVM {
  private readonly _api: CapabilityPolicyApi;
  private readonly _workspace: string | undefined;
  private _policy: CapabilityPolicy | undefined;
  private _org: CapabilityPolicy | undefined;
  private _capabilities: CapabilitySummary[] = [];
  private _presets: PresetDescription[] = [];
  private _preset: PolicyPreset = 'standard';
  private _effects: Record<string, PolicyEntry> = {};
  private _stage: PolicyStage = 'loading';
  private _preview: PolicyPreview | undefined;
  private _pending: PendingSettlements | undefined;
  private _selected = new Set<string>();
  private _error: string | undefined;
  private _notice: string | undefined;

  constructor(api: CapabilityPolicyApi, workspace?: string) {
    this._api = api;
    this._workspace = workspace;
  }

  get stage(): PolicyStage {
    return this._stage;
  }
  get error(): string | undefined {
    return this._error;
  }
  get notice(): string | undefined {
    return this._notice;
  }
  get policy(): CapabilityPolicy | undefined {
    return this._policy;
  }
  get organization(): CapabilityPolicy | undefined {
    return this._org;
  }
  get presets(): PresetDescription[] {
    return this._presets;
  }
  get preset(): PolicyPreset {
    return this._preset;
  }
  get effects(): Record<string, PolicyEntry> {
    return this._effects;
  }
  get preview(): PolicyPreview | undefined {
    return this._preview;
  }
  get pendingSettlements(): PendingSettlements | undefined {
    return this._pending;
  }

  /** The table rows, from the server's effective effects. */
  get rows(): PolicyRow[] {
    const defaults = (this._policy?.defaults ?? [])
      .filter(spec => !spec.deny)
      .map(spec => spec.capability);
    return policyRows(this._capabilities, defaults);
  }

  /** The `policy_changed` entries of the audit trail, newest first. */
  get auditTrail(): Array<{ at: string; actor?: string; change: PolicyChangeRecord }> {
    return (this._policy?.audit ?? [])
      .filter(entry => entry.event === 'policy_changed' && entry.policyChange)
      .map(entry => ({
        at: entry.at,
        ...(entry.actor ? { actor: entry.actor } : {}),
        change: entry.policyChange as PolicyChangeRecord,
      }))
      .reverse();
  }

  /** Whether the draft differs from the policy read. */
  get dirty(): boolean {
    return Object.keys(this.patch()).length > 0;
  }

  /** Read the policies, the registry with its effects, and the presets. */
  async load(): Promise<void> {
    this._stage = 'loading';
    this._error = undefined;
    try {
      const [policies, capabilities, presets] = await Promise.all([
        this._api.getPolicy(this._workspace),
        this._api.listCapabilities(this._workspace ?? 'default'),
        this._api.listPresets(),
      ]);
      this._org = policies[0];
      this._policy = policies[1];
      this._capabilities = capabilities;
      this._presets = presets;
      this._preset = this._policy?.preset ?? 'standard';
      this._effects = { ...(this._policy?.effects ?? {}) };
      this._stage = 'editing';
    } catch (err) {
      this._error = err instanceof Error ? err.message : String(err);
      this._stage = 'editing';
    }
  }

  setPreset(preset: PolicyPreset): void {
    this._preset = preset;
    this.backToEditing();
  }

  /** Set the entry of `key` (a capability, `family:`, `class:`, `bundle:`, `tier:` or `*`). */
  setEntry(key: string, entry: PolicyEntry): void {
    this._effects = { ...this._effects, [key.trim()]: entry };
    this.backToEditing();
  }

  removeEntry(key: string): void {
    this._effects = Object.fromEntries(
      Object.entries(this._effects).filter(([name]) => name !== key),
    );
    this.backToEditing();
  }

  /** The merge patch from the policy read to the draft. */
  patch(): PolicyPatch {
    const out: PolicyPatch = {};
    if (this._policy && this._preset !== this._policy.preset) out.preset = this._preset;
    const before = this._policy?.effects ?? {};
    const effects: Record<string, PolicyEntry | null> = {};
    for (const [key, entry] of Object.entries(this._effects)) {
      if (JSON.stringify(before[key]) !== JSON.stringify(entry)) effects[key] = entry;
    }
    for (const key of Object.keys(before)) {
      if (!(key in this._effects)) effects[key] = null;
    }
    if (Object.keys(effects).length > 0) out.effects = effects;
    return out;
  }

  /** Ask the server what the draft would change, before saving it. */
  async review(): Promise<boolean> {
    if (!this._policy) return false;
    this._error = undefined;
    try {
      this._preview = await this._api.preview(this.patch(), this._policy.revision, this._workspace);
      this._stage = 'reviewing';
      return true;
    } catch (err) {
      this._error = err instanceof Error ? err.message : String(err);
      return false;
    }
  }

  /** Save the reviewed draft; after a loosening, list the pending requests it would settle. */
  async save(): Promise<boolean> {
    if (!this._policy || this._stage !== 'reviewing' || !this._preview) return false;
    this._stage = 'saving';
    this._error = undefined;
    try {
      if (this._preview.confirmation === 'passkey') {
        if (!this._api.confirmWithPasskey) {
          throw new Error(
            format(
              t`This deployment confirms the person with a passkey, and none is available here`,
            ),
          );
        }
        await this._api.confirmWithPasskey();
      }
      const loosened = isLoosening(this._preview.change.effective);
      await this._api.patch(this.patch(), this._policy.revision, this._workspace);
      this._preview = undefined;
      await this.load();
      this._stage = 'saved';
      this._notice = format(t`The policy was saved.`);
      if (loosened) {
        this._pending = await this._api.listPendingSettlements(this._workspace);
        // The ones the admin may approve start selected; the admin chooses.
        this._selected = new Set(
          this._pending.items.filter(item => item.approvable).map(item => item.requestId),
        );
      }
      return true;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      const status = (err as { status?: number } | null)?.status;
      // 409: another admin saved a change since this page read the policy;
      // nothing of this change was written (APR-AREQ11).
      this._error =
        status === 409
          ? format(
              t({
                comment: 'message: the server error text',
              })`Another change was saved first: ${message}. Reload the policy and apply your change again.`,
            )
          : message;
      this._stage = 'reviewing';
      return false;
    }
  }

  /** Whether pending request `requestId` is selected to be settled. */
  isSelected(requestId: string): boolean {
    return this._selected.has(requestId);
  }

  /** Select or deselect pending request `requestId`. */
  toggleSelected(requestId: string): void {
    if (this._selected.has(requestId)) this._selected.delete(requestId);
    else this._selected.add(requestId);
  }

  /** How many are selected. */
  get selectedCount(): number {
    return this._selected.size;
  }

  /**
   * Settle the selected pending requests the new policy would settle, as the
   * admin's own approvals; nothing else is settled.
   */
  async settlePending(): Promise<boolean> {
    this._error = undefined;
    try {
      const result = await this._api.settlePending([...this._selected], this._workspace);
      for (const id of result.settled ?? []) this._selected.delete(id);
      const count = result.settled?.length ?? 0;
      this._notice = format(
        tn(
          'Approved {$count} pending request as your own approval.',
          'Approved {$count} pending requests as your own approvals.',
          { count },
        ),
      );
      this._pending = {
        ...result,
        items: result.items.filter(item => !result.settled?.includes(item.requestId)),
      };
      return true;
    } catch (err) {
      this._error = err instanceof Error ? err.message : String(err);
      return false;
    }
  }

  dismissPending(): void {
    this._pending = undefined;
  }

  private backToEditing(): void {
    if (this._stage === 'reviewing' || this._stage === 'saved') this._stage = 'editing';
    this._preview = undefined;
  }
}
