/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { useMDXComponents as getThemeComponents } from 'nextra-theme-docs';
import { MDXComponents } from 'nextra/mdx-components';
import { Callout, Cards, Steps, Tabs } from 'nextra/components';
import { FeatureBubbles } from './components/FeatureBubbles';

// Get the default MDX components
const themeComponents = getThemeComponents();

// Merge components
export function useMDXComponents(components: MDXComponents) {
  return {
    ...themeComponents,
    Callout,
    Cards,
    Steps,
    Tabs,
    FeatureBubbles,
    ...components,
  };
}
