/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Workspace Template Picker view-model (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Surface" item 4).
 *
 * Pure presentation logic — no SolidJS imports. It lists the templates the
 * server offers (`GET /api/v1/extensions?category=workspace-template`), groups
 * them into the two operating models, keeps the name, `--set` overrides and
 * `--with` connector selection, and renders the **dry-run preview** of the
 * selection.
 *
 * # What the preview is, and is not
 *
 * The preview is computed from the template's manifest data with the chosen
 * overrides substituted for `${options.<key>}` references, and it validates the
 * overrides against the template's declared `[[options]]` the way
 * `ah workspace init --set` does (unknown key, type, enum membership, required
 * values). It writes nothing. It does NOT diff against an existing
 * `.agents/workspace.toml` or check the vault: that exact plan is
 * `ah workspace init --template … --dry-run`, run in the checkout (or the
 * server's `dryRun` plan for a workspace it hosts), and the preview prints the
 * CLI command. Submitting applies the template through the server when it can
 * (`workspace-template-submit.ts`) and says so when it cannot.
 */

import type {
  OrgAutonomyMode,
  TemplateDirectoryNode,
  TemplateEscalationNode,
  TemplateOptionNode,
  TemplateRoleNode,
  TemplateScheduleNode,
  TemplateTriggerNode,
  WorkspaceTemplateCatalogResponse,
  WorkspaceTemplateExtension,
} from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

// =============================================================================
// Collaborators and request
// =============================================================================

/** Loads the template catalog. */
export type LoadTemplates = () => Promise<WorkspaceTemplateCatalogResponse>;

/** What a submitted selection carries. */
export interface WorkspaceTemplateRequest {
  /** The new workspace's name. */
  name: string;
  /** The Extension name (`--template`). */
  template: string;
  /** Option overrides, by option key (`--set key=value`). */
  overrides: Record<string, string>;
  /** Connectors to enable (`--with`), in selection order. */
  connectors: string[];
  /** The equivalent CLI invocation, for a checkout. */
  command: string;
}

/** What the host did with a submitted selection. */
export interface WorkspaceTemplateSubmitResult {
  /** The identity of the workspace record the host created, if it did. */
  workspaceId?: string;
  /** Whether the server applied the template to the record. */
  applied?: boolean;
  /** A sentence to show the operator. */
  notice?: string;
}

/** Hands the selection to the host (creates the workspace record, …). */
export type SubmitWorkspaceTemplate = (
  request: WorkspaceTemplateRequest,
) => Promise<WorkspaceTemplateSubmitResult>;

// =============================================================================
// Grouping
// =============================================================================

/** The two operating models, in display order, with their card-group titles. */
const TEMPLATE_GROUPS: ReadonlyArray<{
  mode: OrgAutonomyMode;
  title: Msg;
  blurb: Msg;
}> = [
  {
    mode: 'department-owner',
    title: t({
      comment: 'The title of an operating model (a group of workspace templates).',
    })`Department-Owner (1 Human Per Department)`,
    blurb: t`One human owns each department; agents escalate to them.`,
  },
  {
    mode: 'zero-human',
    title: t({
      comment: 'The title of an operating model (a group of workspace templates).',
    })`Zero-Human Autonomous`,
    blurb: t`Oracle consensus answers questions; a human is paged only when a spend circuit-breaker trips.`,
  },
];

/** A group of template cards. */
export interface TemplateGroup {
  mode: OrgAutonomyMode;
  title: string;
  blurb: string;
  templates: WorkspaceTemplateExtension[];
}

/** Group templates by operating model; a model with no template is omitted. */
export function groupTemplates(templates: readonly WorkspaceTemplateExtension[]): TemplateGroup[] {
  return TEMPLATE_GROUPS.map(group => ({
    mode: group.mode,
    title: format(group.title),
    blurb: format(group.blurb),
    templates: templates.filter(template => template.autonomyMode === group.mode),
  })).filter(group => group.templates.length > 0);
}

// =============================================================================
// Overrides: validation and interpolation
// =============================================================================

const INT_PATTERN = /^-?\d+$/;
const DURATION_PATTERN = /^\d+[smhd]?$/;

/** The value an option takes: the override, else its default. */
function effectiveOptionValue(
  option: TemplateOptionNode,
  overrides: Readonly<Record<string, string>>,
): string | undefined {
  const override = overrides[option.key];
  return override !== undefined && override !== '' ? override : option.default;
}

/** Why `value` is not acceptable for `option`, or `undefined` when it is. */
function validateOptionValue(option: TemplateOptionNode, value: string): string | undefined {
  // `key` is the option's identifier and the values are `--set` syntax: data.
  const key = option.key;
  switch (option.type) {
    case 'bool':
      return value === 'true' || value === 'false'
        ? undefined
        : format(
            t({
              comment: 'key is a template option name; true and false are literal values.',
            })`${key} must be true or false`,
          );
    case 'int':
      return INT_PATTERN.test(value)
        ? undefined
        : format(t({ comment: 'key is a template option name.' })`${key} must be an integer`);
    case 'enum': {
      const allowed = option.enumValues ?? [];
      const values = allowed.join(', ');
      return allowed.includes(value)
        ? undefined
        : format(
            t({
              comment: 'key is a template option name; values lists its literal allowed values.',
            })`${key} must be one of: ${values}`,
          );
    }
    case 'duration':
      return DURATION_PATTERN.test(value)
        ? undefined
        : format(
            t({
              comment:
                'key is a template option name; 45s, 30m, 2h and 1d are literal value syntax.',
            })`${key} must be a duration such as 45s, 30m, 2h or 1d`,
          );
    default:
      return undefined;
  }
}

/** The problems with an override set, one sentence each (empty when it is acceptable). */
export function validateOverrides(
  template: WorkspaceTemplateExtension,
  overrides: Readonly<Record<string, string>>,
): string[] {
  const problems: string[] = [];
  const declared = new Map(template.options.map(option => [option.key, option]));
  for (const [key, value] of Object.entries(overrides)) {
    if (value === '') {
      continue;
    }
    const option = declared.get(key);
    if (!option) {
      const name = template.name;
      problems.push(
        format(
          t({
            comment: 'key is an option name the operator typed; name is the template identifier.',
          })`${key} is not an option of ${name}`,
        ),
      );
      continue;
    }
    const problem = validateOptionValue(option, value);
    if (problem) {
      problems.push(problem);
    }
  }
  for (const option of template.options) {
    if (option.required && effectiveOptionValue(option, overrides) === undefined) {
      const key = option.key;
      problems.push(format(t({ comment: 'key is a template option name.' })`${key} is required`));
    }
  }
  return problems;
}

const REFERENCE = /\$\{options\.([A-Za-z0-9_.-]+)\}/g;

/**
 * Substitute `${options.<key>}` references in `text` with the option values in
 * effect. A reference to an option with no value stays as written, so the
 * preview shows what is unresolved rather than an empty string.
 */
export function interpolateOptions(
  text: string,
  template: WorkspaceTemplateExtension,
  overrides: Readonly<Record<string, string>>,
): string {
  const options = new Map(template.options.map(option => [option.key, option]));
  return text.replace(REFERENCE, (whole, key: string) => {
    const option = options.get(key);
    const value = option ? effectiveOptionValue(option, overrides) : undefined;
    return value ?? whole;
  });
}

// =============================================================================
// Preview
// =============================================================================

/** The dry-run preview of a selection. */
export interface TemplatePreview {
  /** Directories the template scaffolds. */
  directories: TemplateDirectoryNode[];
  /** Roles, with spend envelopes resolved against the overrides. */
  roles: Array<TemplateRoleNode & { monthlySpendResolved?: string }>;
  escalation: TemplateEscalationNode[];
  /** Schedules, with cron expressions resolved against the overrides. */
  schedules: Array<TemplateScheduleNode & { cronResolved: string }>;
  triggers: TemplateTriggerNode[];
  /** Practices the template enables (some may not be defined yet). */
  enabledPractices: string[];
  /** The `--with` connectors selected. */
  connectors: string[];
  /** Overrides in effect, as `key=value`. */
  settings: Array<{ key: string; value: string; overridden: boolean }>;
  /** Problems that make the CLI refuse this selection. */
  problems: string[];
}

/** Build the dry-run preview of `template` under `overrides` and `connectors`. */
export function previewTemplate(
  template: WorkspaceTemplateExtension,
  overrides: Readonly<Record<string, string>>,
  connectors: readonly string[],
): TemplatePreview {
  const resolve = (text: string) => interpolateOptions(text, template, overrides);
  const settings = template.options.flatMap(option => {
    const value = effectiveOptionValue(option, overrides);
    return value === undefined
      ? []
      : [
          {
            key: option.key,
            value,
            overridden: overrides[option.key] !== undefined && overrides[option.key] !== '',
          },
        ];
  });
  return {
    directories: template.directories,
    roles: template.roles.map(role => ({
      ...role,
      ...(role.monthlySpendUsd !== undefined
        ? { monthlySpendResolved: resolve(role.monthlySpendUsd) }
        : {}),
    })),
    escalation: template.escalation,
    schedules: template.schedules.map(schedule => ({
      ...schedule,
      cronResolved: resolve(schedule.cron),
    })),
    triggers: template.triggers,
    enabledPractices: template.enabledPractices,
    connectors: [...connectors],
    settings,
    problems: validateOverrides(template, overrides),
  };
}

/** Quote one shell word (POSIX): bare when safe, else single-quoted. */
export function shellQuote(word: string): string {
  return /^[A-Za-z0-9_@%+=:,./-]+$/.test(word) ? word : `'${word.replace(/'/g, `'\\''`)}'`;
}

/** The `ah workspace init` invocation equivalent to a selection. */
export function initCommand(
  name: string,
  template: string,
  overrides: Readonly<Record<string, string>>,
  connectors: readonly string[],
): string {
  const parts = ['ah', 'workspace', 'init', '--template', shellQuote(template)];
  if (name.trim() !== '') {
    parts.push('--name', shellQuote(name.trim()));
  }
  for (const [key, value] of Object.entries(overrides)) {
    if (value !== '') {
      parts.push('--set', shellQuote(`${key}=${value}`));
    }
  }
  for (const connector of connectors) {
    parts.push('--with', shellQuote(connector));
  }
  return parts.join(' ');
}

// =============================================================================
// State machine
// =============================================================================

export type PickerTab = 'overview' | 'preview';

export interface TemplatePickerState {
  loading: boolean;
  /** Why the catalog could not be loaded. */
  loadError: string | undefined;
  templates: WorkspaceTemplateExtension[];
  /** Manifests the server could not read. */
  problems: string[];
  selected: string | undefined;
  tab: PickerTab;
  name: string;
  overrides: Record<string, string>;
  connectors: string[];
  submitting: boolean;
  submitError: string | undefined;
  result: (WorkspaceTemplateSubmitResult & { request: WorkspaceTemplateRequest }) | undefined;
}

export type TemplatePickerSubscriber = (state: TemplatePickerState) => void;

export interface TemplatePickerVMConfig {
  loadTemplates: LoadTemplates;
  submit: SubmitWorkspaceTemplate;
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Template picker view-model. */
export class TemplatePickerVM {
  private state: TemplatePickerState = {
    loading: false,
    loadError: undefined,
    templates: [],
    problems: [],
    selected: undefined,
    tab: 'overview',
    name: '',
    overrides: {},
    connectors: [],
    submitting: false,
    submitError: undefined,
    result: undefined,
  };
  private readonly subscribers = new Set<TemplatePickerSubscriber>();
  private readonly config: TemplatePickerVMConfig;

  constructor(config: TemplatePickerVMConfig) {
    this.config = config;
  }

  getState(): TemplatePickerState {
    return this.state;
  }

  subscribe(subscriber: TemplatePickerSubscriber): () => void {
    this.subscribers.add(subscriber);
    return () => this.subscribers.delete(subscriber);
  }

  private set(patch: Partial<TemplatePickerState>): void {
    this.state = { ...this.state, ...patch };
    for (const subscriber of this.subscribers) {
      subscriber(this.state);
    }
  }

  /** The cards grouped by operating model. */
  groups(): TemplateGroup[] {
    return groupTemplates(this.state.templates);
  }

  /** The selected template, if any. */
  selectedTemplate(): WorkspaceTemplateExtension | undefined {
    return this.state.templates.find(template => template.name === this.state.selected);
  }

  /** The preview of the current selection, if a template is selected. */
  preview(): TemplatePreview | undefined {
    const template = this.selectedTemplate();
    return template
      ? previewTemplate(template, this.state.overrides, this.state.connectors)
      : undefined;
  }

  /** The `ah workspace init` invocation of the current selection. */
  command(): string | undefined {
    const template = this.selectedTemplate();
    return template
      ? initCommand(this.state.name, template.name, this.state.overrides, this.state.connectors)
      : undefined;
  }

  /** Whether the selection can be submitted, and if not why not. */
  submitBlockedReason(): string | undefined {
    if (!this.selectedTemplate()) {
      return format(t`Choose a template`);
    }
    if (this.state.name.trim() === '') {
      return format(t`Name the workspace`);
    }
    const problems = this.preview()?.problems ?? [];
    return problems.length > 0 ? problems[0] : undefined;
  }

  async load(): Promise<void> {
    this.set({ loading: true, loadError: undefined });
    try {
      const catalog = await this.config.loadTemplates();
      this.set({ loading: false, templates: catalog.extensions, problems: catalog.problems });
    } catch (error) {
      this.set({ loading: false, loadError: messageOf(error) });
    }
  }

  /** Choose a template; the overrides and connectors of another template do not carry over. */
  selectTemplate(name: string): void {
    if (name === this.state.selected) {
      return;
    }
    this.set({
      selected: name,
      tab: 'overview',
      overrides: {},
      connectors: [],
      submitError: undefined,
      result: undefined,
    });
  }

  setTab(tab: PickerTab): void {
    this.set({ tab });
  }

  setName(name: string): void {
    this.set({ name });
  }

  /** Set (or with `''` clear) the override of option `key`. */
  setOverride(key: string, value: string): void {
    // Rebuilt rather than mutated, and an edited key keeps its position so the
    // generated command does not reshuffle while the operator types.
    const entries = Object.entries(this.state.overrides);
    const next =
      value === ''
        ? entries.filter(([existing]) => existing !== key)
        : entries.some(([existing]) => existing === key)
          ? entries.map(([existing, old]): [string, string] => [
              existing,
              existing === key ? value : old,
            ])
          : [...entries, [key, value] as [string, string]];
    this.set({ overrides: Object.fromEntries(next) });
  }

  toggleConnector(connector: string): void {
    const selected = this.state.connectors;
    this.set({
      connectors: selected.includes(connector)
        ? selected.filter(c => c !== connector)
        : [...selected, connector],
    });
  }

  /** Hand the selection to the host. A blocked selection is not submitted. */
  async submit(): Promise<void> {
    const template = this.selectedTemplate();
    const blocked = this.submitBlockedReason();
    if (!template || blocked) {
      this.set({ submitError: blocked ?? format(t`Choose a template`) });
      return;
    }
    const request: WorkspaceTemplateRequest = {
      name: this.state.name.trim(),
      template: template.name,
      overrides: { ...this.state.overrides },
      connectors: [...this.state.connectors],
      command: initCommand(
        this.state.name,
        template.name,
        this.state.overrides,
        this.state.connectors,
      ),
    };
    this.set({ submitting: true, submitError: undefined });
    try {
      const outcome = await this.config.submit(request);
      this.set({ submitting: false, result: { ...outcome, request } });
    } catch (error) {
      this.set({ submitting: false, submitError: messageOf(error) });
    }
  }
}
