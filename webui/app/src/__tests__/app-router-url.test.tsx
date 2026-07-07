/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, cleanup, screen } from '@solidjs/testing-library';
import type { JSX } from 'solid-js';

type RouterProps = {
  url?: string;
  root?: (props: { children: JSX.Element }) => JSX.Element;
  children?: JSX.Element;
};

const routerProps: RouterProps[] = [];

vi.mock('@solidjs/router', () => ({
  Router: (props: RouterProps) => {
    routerProps.push(props);
    const rootProps = {} as { children: JSX.Element };
    Object.defineProperty(rootProps, 'children', {
      get: () => props.children,
    });
    const children = props.root ? props.root(rootProps) : props.children;
    return <div data-testid="router">{children}</div>;
  },
}));

vi.mock('@solidjs/start/router', () => ({
  FileRoutes: () => <div data-testid="file-routes" />,
}));

vi.mock('@solidjs/meta', () => ({
  MetaProvider: (props: { children?: JSX.Element }) => <>{props.children}</>,
  Title: (props: { children?: JSX.Element }) => <>{props.children}</>,
  Meta: () => null,
}));

import App from '../app';

describe('App router URL handling', () => {
  beforeEach(() => {
    cleanup();
    routerProps.length = 0;
  });

  it('does not pin the client router to an empty URL', () => {
    render(() => <App />);

    expect(routerProps).toHaveLength(1);
    expect(routerProps[0]).not.toHaveProperty('url');
  });

  it('passes file routes through the router root', () => {
    render(() => <App />);

    expect(screen.getByTestId('file-routes')).toBeTruthy();
  });
});
