/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Terminal palettes for the TUI stories' "Terminal palette" picker
 * (specs/WebUI-Testing-Architecture.md, WTA-AREQ15): the 16 ANSI colours and
 * the default background and foreground a terminal draws with. They change
 * only what a TUI paints with ANSI colours (the `terminal` theme's captures,
 * every cell; an RGB theme's cells keep their colours), as a real terminal's
 * palette would. The values are each palette's published terminal colours.
 */

export interface TerminalPalette {
  label: string;
  /** Whether it is a light palette (its background is light). */
  light: boolean;
  background: string;
  foreground: string;
  /** ANSI 0–15: black, red, green, yellow, blue, magenta, cyan, white, then the bright ones. */
  ansi: readonly string[];
}

const SOLARIZED_ANSI = [
  '#073642',
  '#dc322f',
  '#859900',
  '#b58900',
  '#268bd2',
  '#d33682',
  '#2aa198',
  '#eee8d5',
  '#002b36',
  '#cb4b16',
  '#586e75',
  '#657b83',
  '#839496',
  '#6c71c4',
  '#93a1a1',
  '#fdf6e3',
];

export const TERMINAL_PALETTES = {
  'catppuccin-mocha': {
    label: 'Catppuccin Mocha',
    light: false,
    background: '#1e1e2e',
    foreground: '#cdd6f4',
    ansi: [
      '#45475a',
      '#f38ba8',
      '#a6e3a1',
      '#f9e2af',
      '#89b4fa',
      '#f5c2e7',
      '#94e2d5',
      '#bac2de',
      '#585b70',
      '#f38ba8',
      '#a6e3a1',
      '#f9e2af',
      '#89b4fa',
      '#f5c2e7',
      '#94e2d5',
      '#a6adc8',
    ],
  },
  'catppuccin-latte': {
    label: 'Catppuccin Latte',
    light: true,
    background: '#eff1f5',
    foreground: '#4c4f69',
    ansi: [
      '#5c5f77',
      '#d20f39',
      '#40a02b',
      '#df8e1d',
      '#1e66f5',
      '#ea76cb',
      '#179299',
      '#acb0be',
      '#6c6f85',
      '#d20f39',
      '#40a02b',
      '#df8e1d',
      '#1e66f5',
      '#ea76cb',
      '#179299',
      '#bcc0cc',
    ],
  },
  'solarized-dark': {
    label: 'Solarized dark',
    light: false,
    background: '#002b36',
    foreground: '#839496',
    ansi: SOLARIZED_ANSI,
  },
  'solarized-light': {
    label: 'Solarized light',
    light: true,
    background: '#fdf6e3',
    foreground: '#657b83',
    ansi: SOLARIZED_ANSI,
  },
  xterm: {
    label: 'xterm',
    light: false,
    background: '#000000',
    foreground: '#e5e5e5',
    ansi: [
      '#000000',
      '#cd0000',
      '#00cd00',
      '#cdcd00',
      '#0000ee',
      '#cd00cd',
      '#00cdcd',
      '#e5e5e5',
      '#7f7f7f',
      '#ff0000',
      '#00ff00',
      '#ffff00',
      '#5c5cff',
      '#ff00ff',
      '#00ffff',
      '#ffffff',
    ],
  },
} as const satisfies Record<string, TerminalPalette>;

export type TerminalPaletteId = keyof typeof TERMINAL_PALETTES;

/** The palette a story uses when the picker says "auto": one matching the TUI theme's lightness. */
export function autoPalette(tuiTheme: string): TerminalPaletteId {
  return tuiTheme.endsWith('-light') ? 'catppuccin-latte' : 'catppuccin-mocha';
}

/** xterm.js's `ITheme` for a palette. */
export function xtermTheme(palette: TerminalPalette): Record<string, string> {
  const names = [
    'black',
    'red',
    'green',
    'yellow',
    'blue',
    'magenta',
    'cyan',
    'white',
    'brightBlack',
    'brightRed',
    'brightGreen',
    'brightYellow',
    'brightBlue',
    'brightMagenta',
    'brightCyan',
    'brightWhite',
  ];
  const theme: Record<string, string> = {
    background: palette.background,
    foreground: palette.foreground,
    cursor: palette.background,
    cursorAccent: palette.foreground,
  };
  names.forEach((name, index) => {
    theme[name] = palette.ansi[index] ?? palette.foreground;
  });
  return theme;
}
