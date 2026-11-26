/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ6 (specs/WebUI-Testing-Architecture.md § Page Views and ViewModels):
 * routes only wire services into a page ViewModel, page Views never reach
 * services, and page stories render the production page View with no layout of
 * their own. The operator's decision of 2026-11-05: "StoryBook is supposed to
 * mock only services used by the ViewModels."
 *
 * No mocks: the rules parse real source text. The repository scan reads the
 * real route, page View and story files. Each rule has a fixture that must be
 * flagged (so the rule can fail) and one that must pass (so it is not vacuous).
 *
 * The allowlist is the debt: the files that break a rule today. It must equal
 * the current violators in both directions, so it cannot grow (a new
 * violation fails) and cannot go stale (a fixed file must be removed).
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs';
import { join, relative, sep } from 'node:path';
import { describe, expect, it } from 'vitest';

import allowlist from './page-architecture-allowlist.json';
import {
  checkComponentStory,
  checkPageStory,
  checkRoute,
  checkStoryLayout,
  checkView,
  checkViewModel,
  isPageStory,
} from './page-architecture-rules';

const SRC = join(__dirname, '..');

function files(dir: string, accept: (path: string) => boolean): string[] {
  const out: string[] = [];
  // `pages/` does not exist until the first page View is extracted.
  if (!existsSync(dir)) return out;
  for (const name of readdirSync(dir)) {
    const path = join(dir, name);
    if (name === 'node_modules' || name === '__tests__') continue;
    if (statSync(path).isDirectory()) out.push(...files(path, accept));
    else if (accept(path)) out.push(path);
  }
  return out;
}

const rel = (path: string) => relative(SRC, path).split(sep).join('/');

/** Layout and shell routes: they frame pages, they are not pages. */
const SHELL_ROUTES = new Set([
  'routes/(app).tsx',
  'routes/admin.tsx',
  'routes/portal.tsx',
  'routes/[...404].tsx',
]);

describe('page architecture rules (fixtures)', () => {
  it('wta_areq6_route_rule_fails_on_a_route_that_calls_services', () => {
    const bad = `
      import { apiClient } from '../../lib/api';
      export default function Page() {
        fetch('/x');
        return <div><Sidebar /></div>;
      }`;
    const found = checkRoute(bad);
    expect(found.join('\n')).toContain("imports the service module '../../lib/api'");
    expect(found.join('\n')).toContain('uses fetch directly');
    expect(found.join('\n')).toContain('builds layout with Sidebar, div');
  });

  it('wta_areq6_route_rule_passes_a_route_that_only_wires_services_into_the_view', () => {
    const good = `
      import { useParams } from '@solidjs/router';
      import type { TaskDetailsServices } from '../../pages/task-details/services';
      import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
      export default function Page() {
        const params = useParams();
        return <PageServicesProvider><TaskDetailsPageView id={params.id} /></PageServicesProvider>;
      }`;
    expect(checkRoute(good)).toEqual([]);
  });

  it('wta_areq6_view_rule_fails_on_a_view_that_reaches_services', () => {
    const bad = `
      import { apiClient } from '../../lib/api';
      import { useNavigate } from '@solidjs/router';
      export const XPageView = () => { new EventSource('/e'); return <div />; };`;
    const found = checkView(bad).join('\n');
    expect(found).toContain("imports the service module '../../lib/api'");
    expect(found).toContain('uses EventSource directly');
    expect(found).toContain('imports useNavigate from the router');
  });

  it('wta_areq6_view_rule_passes_a_view_that_renders_from_its_view_model', () => {
    const good = `
      import { A } from '@solidjs/router';
      import type { XPageVM } from './x-page-vm';
      export const XPageView = (props: { vm: XPageVM }) => <A href="/">{props.vm.title()}</A>;`;
    expect(checkView(good)).toEqual([]);
  });

  it('wta_areq6_story_rule_fails_on_a_story_local_layout', () => {
    const bad = `
      import type { Meta } from 'storybook-solidjs-vite';
      const AppPageLayout = (props: { children: any }) => <header>{props.children}</header>;
      function TaskDetailsContent() { return <div />; }
      const meta = { title: 'Pages', component: AppPageLayout, parameters: {} } satisfies Meta;
      export default meta;`;
    expect(isPageStory(bad)).toBe(true);
    const found = checkPageStory(bad).join('\n');
    expect(found).toContain('imports no production *PageView');
    expect(found).toContain('declares its own components: AppPageLayout, TaskDetailsContent');
  });

  it('wta_areq6_story_rule_passes_a_story_that_renders_the_production_view', () => {
    const good = `
      import { TaskDetailsPageView } from '../pages/task-details/TaskDetailsPageView';
      import { mockTaskDetailsServices } from '../pages/task-details/mock-services';
      const meta = { title: 'Pages/TaskDetails', component: TaskDetailsPageView, parameters: {} };
      export default meta;
      export const Default = { render: () => <TaskDetailsPageView vm={{} as never} /> };`;
    expect(isPageStory(good)).toBe(true);
    expect(checkPageStory(good)).toEqual([]);
  });

  it('wta_areq6_story_layout_rule_fails_on_a_hand_built_frame_in_any_story', () => {
    const bad = `
      import { AppFrame } from '../components/layout/AppFrame';
      import { PageTopBar } from '@agent-harbor/webui-shared/components/task-details/PageTopBar';
      function TaskPageBar() { return <header><PageTopBar /></header>; }
      const SettingsLayout = (props: { children: any }) => <div>{props.children}</div>;
      export default { title: 'Shell/Top bar', component: TaskPageBar, parameters: {} };
      export const Bar = { render: () => <AppFrame><TaskPageBar /></AppFrame> };`;
    const found = checkStoryLayout(bad).join('\n');
    expect(found).toContain('declares layout components: SettingsLayout, TaskPageBar');
    expect(found).toContain('assembles the app frame or bars itself: AppFrame, PageTopBar');
  });

  it('wta_areq6_story_layout_rule_passes_a_component_story_and_the_story_frame', () => {
    const good = `
      import { AppPageFrame } from '../app-page-frame';
      import { ChangesSidebar } from './ChangesSidebar';
      function Frame(props: { width: number; children: any }) { return <div style={{ width: props.width }}>{props.children}</div>; }
      export default { title: 'Changes/Sidebar', component: ChangesSidebar, parameters: {} };
      export const Narrow = { render: () => <AppPageFrame><Frame width={320}><ChangesSidebar /></Frame></AppPageFrame> };`;
    expect(checkStoryLayout(good)).toEqual([]);
  });

  it('wta_areq6_a_component_story_is_not_a_page_story', () => {
    expect(
      isPageStory(`const meta = { title: 'TaskDetails/HeroCard', component: X, parameters: {} };`),
    ).toBe(false);
  });
});

describe('page architecture (repository scan)', () => {
  const routes = files(
    join(SRC, 'routes'),
    p => p.endsWith('.tsx') && !/\.(stories|test)\.tsx$/.test(p),
  )
    .map(rel)
    .filter(p => !SHELL_ROUTES.has(p));
  const views = files(join(SRC, 'pages'), p => p.endsWith('View.tsx')).map(rel);
  const viewModels = files(join(SRC, 'pages'), p => /-page-vm\.tsx?$/.test(p)).map(rel);
  const allStories = files(SRC, p => p.endsWith('.stories.tsx')).map(rel);
  const stories = allStories.filter(p => isPageStory(readFileSync(join(SRC, p), 'utf8')));

  const violators = {
    route: routes.filter(p => checkRoute(readFileSync(join(SRC, p), 'utf8')).length > 0).sort(),
    view: views.filter(p => checkView(readFileSync(join(SRC, p), 'utf8')).length > 0).sort(),
    vm: viewModels
      .filter(p => checkViewModel(readFileSync(join(SRC, p), 'utf8')).length > 0)
      .sort(),
    story: stories
      .filter(p => checkPageStory(readFileSync(join(SRC, p), 'utf8')).length > 0)
      .sort(),
    storyLayout: allStories
      .filter(p => checkStoryLayout(readFileSync(join(SRC, p), 'utf8')).length > 0)
      .sort(),
    componentStory: allStories
      .filter(p => !stories.includes(p))
      .filter(p => checkComponentStory(readFileSync(join(SRC, p), 'utf8')).length > 0)
      .sort(),
  };

  it('wta_areq6_allowlist_only_shrinks', () => {
    // Printed on failure so the debt can be read and a fixed file removed from it.
    expect(violators, `current violators:\n${JSON.stringify(violators, null, 2)}`).toEqual({
      route: [...allowlist.route].sort(),
      view: [...allowlist.view].sort(),
      vm: [...allowlist.vm].sort(),
      story: [...allowlist.story].sort(),
      storyLayout: [...allowlist.storyLayout].sort(),
      componentStory: [...allowlist.componentStory].sort(),
    });
  });

  it('wta_areq6_the_scan_sees_the_pages_it_governs', () => {
    expect(routes).toContain('routes/(app)/tasks/[id].tsx');
    expect(routes).toContain('routes/(app)/dashboard.tsx');
    expect(stories).toContain('stories/pages/Portal.stories.tsx');
  });
});

describe('component story rule (fixtures)', () => {
  it('wta_areq10_component_story_rule_fails_on_a_view_model_literal', () => {
    const bad = `
      import type { FleetPulseVM } from './fleet-pulse-vm';
      import { stub } from '../../stand-ins/fleet-pulse';
      import { FleetPulseStrip } from './FleetPulseStrip';
      const vm: FleetPulseVM = { tiles: () => [] };
      export default { title: 'Components/FleetPulse', component: FleetPulseStrip };
      export const A = { args: { vm: { tiles: () => [] } } };
      export const B = { render: () => <FleetPulseStrip vm={{ tiles: () => [] } as FleetPulseVM} /> };`;
    expect(checkComponentStory(bad)).toEqual(['hand-writes a ViewModel: FleetPulseVM, vm']);
  });

  it('wta_areq10_component_story_rule_fails_on_hand_written_props', () => {
    const bad = `
      import { SessionCard } from './SessionCard';
      import { sessions } from '../../stories/fixtures/sessions';
      export default { title: 'Components/SessionCard', component: SessionCard };
      export const Running = { args: { session: sessions[0] } };`;
    expect(checkComponentStory(bad)).toEqual([
      'renders hand-written props: no stand-in services and no production ViewModel',
    ]);
  });

  it('wta_areq10_component_story_rule_passes_a_story_over_stand_ins_and_the_production_view_model', () => {
    const good = `
      import { createFleetPulseVM } from './fleet-pulse-vm';
      import { createStandInFleetPulseServices } from '../../stand-ins/fleet-pulse';
      import { FleetPulseStrip } from './FleetPulseStrip';
      export default { title: 'Components/FleetPulse', component: FleetPulseStrip };
      export const A = { render: () => { const vm = createFleetPulseVM(createStandInFleetPulseServices()); return <FleetPulseStrip vm={vm} />; } };`;
    expect(checkComponentStory(good)).toEqual([]);
  });

  it('wta_areq10_a_presentational_component_takes_its_props', () => {
    const good = `
      import { Icon } from './Icon';
      export default { title: 'Components/Icon', component: Icon };
      export const Small = { args: { name: 'check', size: 12 } };`;
    expect(checkComponentStory(good)).toEqual([]);
  });
});

describe('page ViewModel rule (fixtures)', () => {
  it('wta_areq6_viewmodel_rule_fails_on_a_view_model_that_reaches_services', () => {
    const bad = `
      import { apiClient } from '../../lib/api';
      import { useNavigate } from '@solidjs/router';
      export function createXPageVM() { fetch('/x'); }`;
    const found = checkViewModel(bad).join('\n');
    expect(found).toContain("imports the service module '../../lib/api'");
    expect(found).toContain('uses fetch directly');
    expect(found).toContain('imports useNavigate from the router');
  });

  it('wta_areq6_viewmodel_rule_passes_a_view_model_that_uses_its_services', () => {
    const good = `
      import type { XServices } from './services';
      export function createXPageVM(services: XServices) { return { load: () => services.api.load() }; }`;
    expect(checkViewModel(good)).toEqual([]);
  });
});
