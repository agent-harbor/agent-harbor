/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Department Connectors view-model (Department SaaS Connectors M6,
 * `specs/Department-SaaS-Connectors.md` "WebUI Surface" item 1).
 *
 * Pure presentation logic — no SolidJS imports. It groups the Department
 * Connector catalog (`GET /api/v1/extensions?category=saas-connector` and
 * `?category=department-preset`) into the department groups the spec names
 * and summarises each connector's policy: its access-policy mode, its
 * allowed egress hosts and its tool tiers.
 *
 * # What the cards do not show
 *
 * The vault credential health badge is computed per card from a separate
 * request (`connector-credential-health-vm.ts`, operator decision R), and the
 * **Configure Credentials** wizard from the card's declared credentials and
 * that badge's answer (`configure-credentials-vm.ts`). The catalog is
 * read-only; nothing here enables, configures or installs a connector, and
 * nothing seals a credential.
 */

import type {
  ConnectorCatalogExtension,
  ConnectorCatalogResponse,
  ConnectorDeclaredCredentialNode,
  ConnectorWriteGatedToolNode,
} from '@agent-harbor/rest-client';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

// =============================================================================
// Groups
// =============================================================================

/** The identity of a department group. */
export type DepartmentGroupId = 'finance' | 'marketing' | 'legal' | 'other';

/** The groups the spec names, in display order, with the departments each holds. */
const DEPARTMENT_GROUPS: ReadonlyArray<{
  id: Exclude<DepartmentGroupId, 'other'>;
  title: Msg;
  departments: readonly string[];
}> = [
  { id: 'finance', title: t`Finance & Billing`, departments: ['finance'] },
  { id: 'marketing', title: t`Marketing & CRM`, departments: ['marketing'] },
  // The catalog's third group is "Legal, Ops & Knowledge": the Notion
  // knowledge connector serves the `ops` department.
  { id: 'legal', title: t`Legal & Knowledge`, departments: ['legal', 'ops'] },
];

/** The title of the group holding connectors of any other department. */
const OTHER_GROUP_TITLE: Msg = t`Other Departments`;

/** The group a connector of `department` belongs to. */
export function departmentGroupOf(department: string): DepartmentGroupId {
  return DEPARTMENT_GROUPS.find(group => group.departments.includes(department))?.id ?? 'other';
}

// =============================================================================
// Cards
// =============================================================================

/** A connector's access-policy mode, as the card shows it. */
export interface AccessModeSummary {
  /** `read-only`, `write-gated`, or `undefined` when the manifest names none. */
  mode?: string | undefined;
  /** Whether an option selects the mode at launch. */
  selectable: boolean;
  /** The option key when selectable. */
  option?: string | undefined;
  /** The modes the option allows. */
  values: string[];
}

/** One connector card. */
export interface ConnectorCard {
  kind: 'connector';
  name: string;
  title: string;
  version: string;
  description: string;
  source: ConnectorCatalogExtension['source'];
  department: string;
  accessMode: AccessModeSummary;
  allowedEgressHosts: string[];
  readOnlyTools: string[];
  writeGatedTools: ConnectorWriteGatedToolNode[];
  forbiddenTools: string[];
  /** Whether `*` forbids every tool that is not read-only. */
  forbidsAllOtherTools: boolean;
  /** The approval categories the write-gated tools route to, deduplicated. */
  approvalCategories: string[];
  shieldPatterns: string[];
  /** The session credentials the manifest declares (`[[credentials]]`), in manifest order. */
  credentials: ConnectorDeclaredCredentialNode[];
  /**
   * The executor credentials (`[[executor_credentials]]`): write-scoped, bound
   * only by the server's executor of an approved call, never a session.
   */
  executorCredentials: ConnectorDeclaredCredentialNode[];
}

/** One department-preset card. */
export interface PresetCard {
  kind: 'preset';
  name: string;
  title: string;
  version: string;
  description: string;
  source: ConnectorCatalogExtension['source'];
  /** The members, in declaration order, each with whether the catalog lists it. */
  members: Array<{ name: string; title?: string | undefined; listed: boolean }>;
}

/** A group of cards. */
export interface DepartmentGroup {
  id: DepartmentGroupId;
  title: string;
  /** The departments of the connectors in the group, sorted. */
  departments: string[];
  presets: PresetCard[];
  connectors: ConnectorCard[];
}

/** The forbid-all entry of `forbidden_tools`. */
const FORBID_ALL = '*';

/** Summarise the access mode an entry's connector server is started with. */
export function summarizeAccessMode(entry: ConnectorCatalogExtension): AccessModeSummary {
  const mode = entry.accessMode;
  if (!mode) return { selectable: false, values: [] };
  return {
    mode: mode.default,
    selectable: mode.option !== undefined,
    option: mode.option,
    values: mode.values,
  };
}

/** The card of a `saas-connector` entry, or `undefined` when it carries no policy. */
export function connectorCard(entry: ConnectorCatalogExtension): ConnectorCard | undefined {
  const policy = entry.connectorPolicy;
  if (!policy) return undefined;
  return {
    kind: 'connector',
    name: entry.name,
    title: entry.title ?? entry.name,
    version: entry.version,
    description: entry.description,
    source: entry.source,
    department: policy.department,
    accessMode: summarizeAccessMode(entry),
    allowedEgressHosts: policy.allowedEgressHosts,
    readOnlyTools: policy.readOnlyTools,
    writeGatedTools: policy.writeGatedTools,
    forbiddenTools: policy.forbiddenTools.filter(tool => tool !== FORBID_ALL),
    forbidsAllOtherTools: policy.forbiddenTools.includes(FORBID_ALL),
    approvalCategories: [...new Set(policy.writeGatedTools.map(tool => tool.approvalCategory))],
    shieldPatterns: policy.shieldPatterns,
    credentials: entry.credentials ?? [],
    executorCredentials: entry.executorCredentials ?? [],
  };
}

/**
 * The group of a preset: the one group all of its listed members share.
 * A preset whose members span groups, or none of whose members is listed,
 * is in the "Other Departments" group.
 */
export function presetGroupOf(
  preset: ConnectorCatalogExtension,
  connectorsByName: ReadonlyMap<string, ConnectorCard>,
): DepartmentGroupId {
  const groups = new Set<DepartmentGroupId>();
  for (const member of preset.dependsOn) {
    const card = connectorsByName.get(member);
    if (card) groups.add(departmentGroupOf(card.department));
  }
  if (groups.size !== 1) return 'other';
  return [...groups][0]!;
}

/**
 * Group the connector and preset catalogs into department groups, in the
 * spec's order with "Other Departments" last. A group with no card is
 * omitted. Within a group, cards keep the server's order (sorted by name).
 */
export function groupDepartmentConnectors(
  connectors: readonly ConnectorCatalogExtension[],
  presets: readonly ConnectorCatalogExtension[],
): DepartmentGroup[] {
  const cards = connectors
    .map(connectorCard)
    .filter((card): card is ConnectorCard => card !== undefined);
  const byName = new Map(cards.map(card => [card.name, card]));
  const groups: DepartmentGroup[] = [
    ...DEPARTMENT_GROUPS.map(group => ({ id: group.id, title: format(group.title) })),
    { id: 'other' as const, title: format(OTHER_GROUP_TITLE) },
  ].map(group => ({ ...group, departments: [], presets: [], connectors: [] }));
  const groupById = new Map(groups.map(group => [group.id, group]));

  for (const card of cards) {
    const group = groupById.get(departmentGroupOf(card.department))!;
    group.connectors.push(card);
    if (!group.departments.includes(card.department)) group.departments.push(card.department);
  }
  for (const preset of presets) {
    groupById.get(presetGroupOf(preset, byName))!.presets.push({
      kind: 'preset',
      name: preset.name,
      title: preset.title ?? preset.name,
      version: preset.version,
      description: preset.description,
      source: preset.source,
      members: preset.dependsOn.map(member => ({
        name: member,
        title: byName.get(member)?.title,
        listed: byName.has(member),
      })),
    });
  }
  for (const group of groups) group.departments.sort();
  return groups.filter(group => group.connectors.length > 0 || group.presets.length > 0);
}

// =============================================================================
// View-model
// =============================================================================

/** Loads the two catalogs. */
export interface DepartmentConnectorsServices {
  listSaasConnectors: () => Promise<ConnectorCatalogResponse>;
  listDepartmentPresets: () => Promise<ConnectorCatalogResponse>;
}

/** What the tab renders: the groups and any manifest problems. */
export interface DepartmentConnectorsState {
  groups: DepartmentGroup[];
  /** One line per Extension the server could not read, from both catalogs. */
  problems: string[];
}

/** Load both catalogs and group them. A failure of either rejects. */
export async function loadDepartmentConnectors(
  services: DepartmentConnectorsServices,
): Promise<DepartmentConnectorsState> {
  const [connectors, presets] = await Promise.all([
    services.listSaasConnectors(),
    services.listDepartmentPresets(),
  ]);
  return {
    groups: groupDepartmentConnectors(connectors.extensions, presets.extensions),
    problems: [...new Set([...connectors.problems, ...presets.problems])],
  };
}
