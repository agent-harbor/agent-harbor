/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The rules of WTA-AREQ6 (specs/WebUI-Testing-Architecture.md § Page Views and
 * ViewModels): a route only wires services into a page ViewModel and renders a
 * page View; a page View never reaches services; a page story renders the
 * production page View and declares no page or layout component of its own.
 *
 * The rules read source text with the TypeScript compiler API (parsing only, no
 * type information), so they run in the unit-test suite with no extra tool and
 * can be exercised on fixture strings.
 * https://github.com/microsoft/TypeScript/wiki/Using-the-Compiler-API
 */

import * as ts from 'typescript';

/** A broken rule, as a short readable sentence. */
export type Violation = string;

function parse(source: string): ts.SourceFile {
  return ts.createSourceFile('file.tsx', source, ts.ScriptTarget.ESNext, true, ts.ScriptKind.TSX);
}

function walk(node: ts.Node, visit: (node: ts.Node) => void): void {
  visit(node);
  ts.forEachChild(node, child => walk(child, visit));
}

/** Module specifiers of the value imports (type-only imports reach no service). */
function valueImports(file: ts.SourceFile): Array<{ specifier: string; names: string[] }> {
  const imports: Array<{ specifier: string; names: string[] }> = [];
  for (const statement of file.statements) {
    if (!ts.isImportDeclaration(statement)) continue;
    if (!ts.isStringLiteral(statement.moduleSpecifier)) continue;
    const clause = statement.importClause;
    if (clause?.isTypeOnly) continue;
    const names: string[] = [];
    if (clause?.name) names.push(clause.name.text);
    const bindings = clause?.namedBindings;
    if (bindings && ts.isNamedImports(bindings)) {
      for (const element of bindings.elements) {
        if (!element.isTypeOnly) names.push((element.propertyName ?? element.name).text);
      }
    }
    imports.push({ specifier: statement.moduleSpecifier.text, names });
  }
  return imports;
}

/** Modules that are services: the API client, the app stores, the live wiring. */
const SERVICE_MODULE = /(^|\/)(lib\/api(\.js)?|state\/[^/]+|live-services(\.js)?)$/;

/** Browser I/O that only a service may perform. */
const IO_GLOBALS = ['fetch', 'EventSource', 'WebSocket'];

function serviceImportViolations(file: ts.SourceFile): Violation[] {
  const found: Violation[] = [];
  for (const { specifier, names } of valueImports(file)) {
    if (SERVICE_MODULE.test(specifier)) found.push(`imports the service module '${specifier}'`);
    else if (names.includes('apiClient')) found.push(`imports apiClient from '${specifier}'`);
  }
  return found;
}

function ioViolations(file: ts.SourceFile): Violation[] {
  const used = new Set<string>();
  walk(file, node => {
    if (ts.isCallExpression(node) || ts.isNewExpression(node)) {
      const callee = node.expression;
      if (ts.isIdentifier(callee) && IO_GLOBALS.includes(callee.text)) used.add(callee.text);
      if (
        ts.isPropertyAccessExpression(callee) &&
        ts.isIdentifier(callee.expression) &&
        callee.expression.text === 'window' &&
        IO_GLOBALS.includes(callee.name.text)
      ) {
        used.add(`window.${callee.name.text}`);
      }
    }
  });
  return [...used].sort().map(name => `uses ${name} directly`);
}

function jsxTagNames(file: ts.SourceFile): Set<string> {
  const tags = new Set<string>();
  walk(file, node => {
    if (ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) {
      tags.add(node.tagName.getText(file));
    }
  });
  return tags;
}

/** The only elements a route may render around the page View. */
const ROUTE_WRAPPERS = new Set([
  'PageServicesProvider',
  'Suspense',
  'For',
  'ErrorBoundary',
  'Show',
  'Navigate',
  // The document head (the tab's title and description), not page layout.
  'Title',
  'Meta',
]);

/**
 * Rule 1: a route module wires services into the page ViewModel and renders the
 * page View. It imports no service module, performs no I/O, and its JSX is
 * the page View (plus the wrappers above), not a layout of its own.
 */
export function checkRoute(source: string): Violation[] {
  const file = parse(source);
  const found = [...serviceImportViolations(file), ...ioViolations(file)];
  const layout = [...jsxTagNames(file)]
    .filter(tag => !tag.endsWith('PageView') && !ROUTE_WRAPPERS.has(tag))
    .sort();
  if (layout.length > 0) found.push(`builds layout with ${layout.join(', ')}`);
  return found;
}

/**
 * Rule 2: a page View renders from its ViewModel. It imports no service module,
 * performs no I/O, and imports nothing from the router but its link component.
 */
export function checkView(source: string): Violation[] {
  const file = parse(source);
  const found = [...serviceImportViolations(file), ...ioViolations(file)];
  for (const { specifier, names } of valueImports(file)) {
    if (specifier !== '@solidjs/router') continue;
    const extra = names.filter(name => name !== 'A');
    if (extra.length > 0) found.push(`imports ${extra.join(', ')} from the router`);
  }
  return found;
}

function storyTitle(file: ts.SourceFile): string | undefined {
  let title: string | undefined;
  walk(file, node => {
    if (
      title === undefined &&
      ts.isPropertyAssignment(node) &&
      ts.isIdentifier(node.name) &&
      node.name.text === 'title' &&
      ts.isStringLiteralLike(node.initializer) &&
      // The Storybook meta's title, not a data field: it sits in the default-export object.
      node.parent.properties.some(
        p =>
          p.name?.getText(file) === 'component' ||
          p.name?.getText(file) === 'decorators' ||
          p.name?.getText(file) === 'parameters',
      )
    ) {
      title = node.initializer.text;
    }
  });
  return title;
}

/** Whether `node` contains JSX. */
function containsJsx(node: ts.Node): boolean {
  let found = false;
  walk(node, inner => {
    if (ts.isJsxElement(inner) || ts.isJsxSelfClosingElement(inner) || ts.isJsxFragment(inner)) {
      found = true;
    }
  });
  return found;
}

/** Whether a story file is a page story: its Storybook title starts with `Pages`. */
export function isPageStory(source: string): boolean {
  const title = storyTitle(parse(source));
  return title !== undefined && /^Pages(\/|$)/.test(title);
}

/**
 * Rule 3: a page story imports a production `*PageView` and declares no page
 * or layout component of its own. A variant is a fixture and a ViewModel state,
 * never another arrangement of components.
 */
export function checkPageStory(source: string): Violation[] {
  const file = parse(source);
  const found: Violation[] = [];
  const importsPageView = valueImports(file).some(({ names }) =>
    names.some(name => name.endsWith('PageView')),
  );
  if (!importsPageView) found.push('imports no production *PageView');

  const local: string[] = [];
  for (const statement of file.statements) {
    if (
      ts.isFunctionDeclaration(statement) &&
      statement.name &&
      /^[A-Z]/.test(statement.name.text)
    ) {
      if (containsJsx(statement)) local.push(statement.name.text);
    }
    if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        if (!ts.isIdentifier(declaration.name) || !/^[A-Z]/.test(declaration.name.text)) continue;
        const init = declaration.initializer;
        if (
          init &&
          (ts.isArrowFunction(init) || ts.isFunctionExpression(init)) &&
          containsJsx(init)
        ) {
          local.push(declaration.name.text);
        }
      }
    }
  }
  if (local.length > 0) found.push(`declares its own components: ${local.sort().join(', ')}`);
  return found;
}

/** The app's frame and bars: a story gets them from a page View or the story frame, never assembles them. */
const SHELL_COMPONENTS = new Set(['AppFrame', 'AppShell', 'Navbar', 'PageTopBar', 'PageStatusBar']);

/** Landmark elements: a page's layout, not a component's. */
const LANDMARK_TAGS = new Set(['header', 'nav', 'aside', 'main', 'footer']);

/**
 * Rule 5: no story, of any title, builds a layout of its own (the wider
 * guard of the 2026-11-24 unification): it declares no component that draws
 * a landmark (`header`, `nav`, `aside`, `main`, `footer`) or is named a
 * `*Layout`, `*Shell` or `*Page`, and it does not assemble the app's frame or
 * bars (`AppFrame`, `AppShell`, `Navbar`, `PageTopBar`, `PageStatusBar`)
 * itself: a story frames a page with the story frame (`AppPageFrame`) or the
 * page View, which draw those.
 */
export function checkStoryLayout(source: string): Violation[] {
  const file = parse(source);
  const found: Violation[] = [];
  const layouts: string[] = [];
  const consider = (name: string, node: ts.Node) => {
    if (!/^[A-Z]/.test(name) || !containsJsx(node)) return;
    let landmark = false;
    walk(node, inner => {
      if (
        (ts.isJsxOpeningElement(inner) || ts.isJsxSelfClosingElement(inner)) &&
        LANDMARK_TAGS.has(inner.tagName.getText(file))
      )
        landmark = true;
    });
    if (landmark || /(Layout|Shell|Page)$/.test(name)) layouts.push(name);
  };
  for (const statement of file.statements) {
    if (ts.isFunctionDeclaration(statement) && statement.name)
      consider(statement.name.text, statement);
    if (ts.isVariableStatement(statement)) {
      for (const declaration of statement.declarationList.declarations) {
        const init = declaration.initializer;
        if (
          ts.isIdentifier(declaration.name) &&
          init &&
          (ts.isArrowFunction(init) || ts.isFunctionExpression(init))
        )
          consider(declaration.name.text, init);
      }
    }
  }
  if (layouts.length > 0) found.push(`declares layout components: ${layouts.sort().join(', ')}`);
  const shell = [...jsxTagNames(file)].filter(tag => SHELL_COMPONENTS.has(tag)).sort();
  if (shell.length > 0) found.push(`assembles the app frame or bars itself: ${shell.join(', ')}`);
  return found;
}

/**
 * Rule 4: a page ViewModel reaches the world only through its services. It
 * imports no service module, performs no I/O and calls no router hook (the
 * route builds the router adapters). Until a page's services are injected, its
 * ViewModel is on the allowlist and the allowlist test makes it shrink.
 */
export function checkViewModel(source: string): Violation[] {
  const file = parse(source);
  const found = [...serviceImportViolations(file), ...ioViolations(file)];
  for (const { specifier, names } of valueImports(file)) {
    if (specifier === '@solidjs/router') found.push(`imports ${names.join(', ')} from the router`);
  }
  return found;
}

/** A ViewModel's type name: `FleetPulseVM`, `HomePageViewModel`. */
const VM_TYPE = /(VM|ViewModel)$/;

/** A production ViewModel factory: `createFleetPulseVM`, `buildVoiceCallStateVM`. */
const VM_FACTORY = /^(create|build)\w*(VM|ViewModel)$/;

/**
 * A stand-in services module (`webui/app/src/stand-ins/`), or the story frame
 * (`stories/app-page-frame`), the shell's View over the stand-in shell services.
 */
const STAND_IN_MODULE = /(^|\/)(stand-ins(\/|$)|app-page-frame$)/;

/**
 * Components whose props are their whole interface: design-system primitives
 * and leaf marks that no ViewModel or service feeds (an icon, a tooltip, a
 * toast, a dot). Their stories pass props by design; rule 6 (b) does not
 * apply to them. A component that shows product data is not one.
 */
export const PRESENTATIONAL_COMPONENTS = new Set([
  'FeedbackBadge',
  'FileIcon',
  'Footer',
  'Icon',
  'PriorityChip',
  'ProgressDot',
  'SaveStatus',
  'ToastContainer',
  'Tooltip',
  'UpgradeCTA',
  'WarmthChip',
]);

/** Solid's control flow and Storybook's wrappers: not the component a story shows. */
const STORY_PLUMBING = new Set(['For', 'Show', 'Index', 'Switch', 'Match', 'Story']);

function typeName(node: ts.TypeNode | undefined, file: ts.SourceFile): string | undefined {
  if (!node || !ts.isTypeReferenceNode(node)) return undefined;
  return node.typeName.getText(file);
}

function isObjectLiteral(node: ts.Node | undefined): boolean {
  while (node && (ts.isParenthesizedExpression(node) || ts.isAsExpression(node)))
    node = node.expression;
  return !!node && ts.isObjectLiteralExpression(node);
}

function metaComponent(file: ts.SourceFile): string | undefined {
  let component: string | undefined;
  walk(file, node => {
    if (
      component === undefined &&
      ts.isPropertyAssignment(node) &&
      ts.isIdentifier(node.name) &&
      node.name.text === 'component' &&
      ts.isIdentifier(node.initializer) &&
      ts.isObjectLiteralExpression(node.parent) &&
      node.parent.properties.some(p => p.name?.getText(file) === 'title')
    ) {
      component = node.initializer.text;
    }
  });
  return component;
}

/**
 * Rule 6 (WTA-AREQ10): a component story builds the production ViewModel over
 * the component's stand-in services. It hand-writes no ViewModel: (a) no
 * object literal typed, cast or `satisfies` as a `*VM` / `*ViewModel`, and no
 * `vm` argument or prop given an object literal; and (b), unless its
 * component is presentational (`PRESENTATIONAL_COMPONENTS`), it takes its
 * data from a stand-in module (`stand-ins/`) or a production ViewModel
 * factory (`create…VM`, `build…VM`), not only from props it writes itself.
 * Page stories are rule 3's.
 */
export function checkComponentStory(source: string): Violation[] {
  const file = parse(source);
  const found: Violation[] = [];
  const literals = new Set<string>();
  walk(file, node => {
    if (ts.isVariableDeclaration(node) && isObjectLiteral(node.initializer)) {
      const name = typeName(node.type, file);
      if (name && VM_TYPE.test(name)) literals.add(name);
    }
    if (
      (ts.isAsExpression(node) || ts.isSatisfiesExpression(node)) &&
      isObjectLiteral(node.expression)
    ) {
      const name = typeName(node.type, file);
      if (name && VM_TYPE.test(name)) literals.add(name);
    }
    if (
      ts.isPropertyAssignment(node) &&
      node.name.getText(file) === 'vm' &&
      isObjectLiteral(node.initializer)
    )
      literals.add('vm');
    if (
      ts.isJsxAttribute(node) &&
      node.name.getText(file) === 'vm' &&
      node.initializer &&
      ts.isJsxExpression(node.initializer) &&
      isObjectLiteral(node.initializer.expression)
    )
      literals.add('vm');
  });
  if (literals.size > 0) found.push(`hand-writes a ViewModel: ${[...literals].sort().join(', ')}`);

  // The component the story shows: the meta's, else every component it renders.
  const component = metaComponent(file);
  const shown = component
    ? [component]
    : [...jsxTagNames(file)].filter(tag => /^[A-Z]/.test(tag) && !STORY_PLUMBING.has(tag));
  if (shown.length > 0 && shown.every(tag => PRESENTATIONAL_COMPONENTS.has(tag))) return found;
  const standIn = valueImports(file).some(({ specifier }) => STAND_IN_MODULE.test(specifier));
  let factory = false;
  walk(file, node => {
    if (ts.isCallExpression(node) && ts.isIdentifier(node.expression))
      factory ||= VM_FACTORY.test(node.expression.text);
  });
  if (!standIn && !factory)
    found.push('renders hand-written props: no stand-in services and no production ViewModel');
  return found;
}
