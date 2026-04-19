/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { create } from 'storybook/theming';

export const darkTheme = create({
  base: 'dark',

  // Typography
  fontBase: '"Manrope", sans-serif',
  fontCode: 'monospace',

  // Brand
  brandTitle: 'Agent Harbor',
  brandUrl: 'https://agent-harbor.com',
  brandImage: '/brand.svg',
  brandTarget: '_target',

  colorPrimary: '#00fff7',
  colorSecondary: '#484848',

  // UI
  appBg: '#1F1F1F',
  appContentBg: '#171717',
  appPreviewBg: '#171717',
  appBorderColor: '#484848',
  appBorderRadius: 20,

  // Text colors
  textColor: '#F4F3F3',
  textInverseColor: '#171717',
  textMutedColor: '#FFFFFF',

  // Toolbar default and active colors
  barTextColor: '#D2D2D2',
  barSelectedColor: '#00fff7',
  barHoverColor: '#00fff7',
  barBg: '#2B2929',

  // Form colors
  inputBg: '#171717',
  inputBorder: '#484848',
  inputTextColor: '#F4F3F3',
  inputBorderRadius: 8,

  buttonBg: '#2C2C2C',
  buttonBorder: '#484848',
  booleanBg: '#2C2C2C',
  booleanSelectedBg: '#171717',
});

export const lightTheme = create({
  base: 'light',

  // Typography
  fontBase: '"Manrope", sans-serif',
  fontCode: 'monospace',

  // Brand
  brandTitle: 'Agent Harbor',
  brandUrl: 'https://agent-harbor.com',
  brandImage: '/brand.svg',
  brandTarget: '_target',

  colorPrimary: '#2881ff',
  colorSecondary: '#0044ff',

  // UI
  appBg: '#f3f3f3',
  appContentBg: '#ffffff',
  appPreviewBg: '#ffffff',
  appBorderColor: '#e2e8f0',
  appBorderRadius: 20,

  // Text colors
  textColor: '#111827',
  textInverseColor: '#ffffff',
  textMutedColor: '#7c7c7c',

  // Toolbar default and active colors
  barTextColor: '#4b5563',
  barSelectedColor: '#2881ff',
  barHoverColor: '#0044ff',
  barBg: '#f3f3f3',

  // Form colors
  inputBg: '#ffffff',
  inputBorder: '#e2e8f0',
  inputTextColor: '#111827',
  inputBorderRadius: 8,

  buttonBg: '#f3f3f3',
  buttonBorder: '#e2e8f0',
  booleanBg: '#f3f3f3',
  booleanSelectedBg: '#ffffff',
});

// Default export for backward compatibility
export default darkTheme;
