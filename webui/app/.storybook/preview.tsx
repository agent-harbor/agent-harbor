/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook preview configuration for Agent Harbor WebUI.
 *
 * This file configures global decorators, parameters, and themes for all stories.
 * The Router decorator is required because many View components use <A> links
 * from @solidjs/router for navigation.
 */

import { MINIMAL_VIEWPORTS } from 'storybook/viewport';
import type { Preview } from 'storybook-solidjs-vite';
import { Router, Route } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';

import { create } from 'storybook/theming';

// app.css's own `@import`s of these are not inlined by Storybook's Tailwind
// pipeline (the served app.css has none of their rules), so they are loaded
// directly — BEFORE app.css, where production's inlined @imports put them, so
// app.css's rules win the cascade as in the app (e.g. its themed select
// chevron over Tom Select's bootstrap5 #343a40 one).
import '../../shared/src/components/markdown/markdown.css';
import '../../shared/src/components/activity-feed/tokens.css';
import '../../shared/src/components/activity-feed/feed-detail.css';
import '../../shared/src/components/activity-feed/code-lines.css';
import '../../shared/src/components/activity-feed/stage-panel.css';
import '../../shared/src/components/activity-feed/activity-feed.css';
import '../../shared/src/components/activity-feed/sticky-message.css';
import '../src/components/task-details/gui-style-control.css';
import '../src/styles/tom-select.css';
import '../src/app.css';
// The UI kit's scoped build (specs/Design-System/UI-Kit.md § The Extension
// Page Kit): kit content (an `.ah-kit` root) in any story follows the
// toolbar's theme. Injected as one <style id> after app.css, so its
// `@layer ah-kit` comes after Tailwind's layers, and so the leak check
// (webui/app/scripts/ui-kit-visual-check.ts) can switch it off to compare.
import uiKitScopedCss from '../../../assets/ui-kit/built/ah-ui-kit.scoped.css?inline';
// The Extension Page Kit's layer (UIK-M3), loaded after it as the WebUI does
// (app.tsx), in the same <style> so the leak check switches both together.
import extensionKitCss from '../../../assets/ui-kit/built/extension-kit.css?inline';
import { darkTheme } from './theme';
import { useEffect, useGlobals } from 'storybook/preview-api';
import {
  DEFAULT_NETWORK_PROFILE_ID,
  NETWORK_PROFILES,
  createNetworkSelection,
  networkProfileId,
  setNetworkProfile,
  storyNetworkDefault,
} from '../src/stand-ins/network';
import { WINDOW_CONTROLS_GLOBAL_TYPE, withWindowControls } from './window-controls';
import { applyTheme, isThemeId, THEMES, themeLabel } from '@agent-harbor/webui-shared/lib/themes';
import { startMotion } from '@agent-harbor/webui-shared/lib/motion';
import { TUI_THEMES } from '../src/stories/tui/types';
import { SESSION_UIS } from '../src/stories/tui/session-uis';
import { TERMINAL_PALETTES } from '../src/stories/tui/terminal-palettes';

// The motion setting (`ui.motion`, Design-System.md "Motion") marks the root
// as in the app: `data-motion` and `--motion-scale`, following the OS's
// reduced-motion preference while the choice is `system`.
startMotion();

if (typeof document !== 'undefined' && !document.getElementById('ah-ui-kit-scoped')) {
  const kitStyle = document.createElement('style');
  kitStyle.id = 'ah-ui-kit-scoped';
  kitStyle.textContent = `${uiKitScopedCss}\n${extensionKitCss}`;
  document.head.appendChild(kitStyle);
}

/**
 * Global decorator that wraps all stories in a SolidJS Router with a catch-all route.
 *
 * Many View components use <A> from @solidjs/router for links, which requires
 * being rendered inside a Route context. This decorator provides that context
 * globally by creating a Router with a wildcard route that renders the Story.
 *
 * This approach ensures that:
 * - <A> components can resolve paths and render properly
 * - useLocation(), useNavigate() and other router hooks work
 * - Stories remain isolated with no side effects
 */
const withRouter = (Story: () => any) => (
  <Router>
    <Route path="*" component={Story} />
  </Router>
);

/**
 * MetaProvider decorator for components that use <Title> or <Meta> from @solidjs/meta.
 * In production, MetaProvider wraps the entire app in app.tsx. Stories need the same
 * context to avoid "<MetaProvider /> should be in the tree" errors.
 */
const withMetaProvider = (Story: () => any) => (
  <MetaProvider>
    <Story />
  </MetaProvider>
);

/**
 * Theme decorator: every story in the theme the toolbar's `theme` global
 * names (specs/Design-System/Themes.md): the root's `data-theme`, plus the
 * `light` class for a light-based theme, exactly as the app sets them
 * (applyTheme). `dark` and `light` are Neon Cyan and Figma Clean, so the
 * capture script's `theme:dark` / `theme:light` keep working; an unknown
 * value falls back to dark.
 */
const withTheme = (Story: () => any, context: any) => {
  const theme = context.globals.theme;
  applyTheme(isThemeId(theme) ? theme : 'dark');
  return <Story />;
};

/**
 * Network-condition decorator (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ12). Publishes the selected `NetworkProfile` to the stand-in
 * network wrapper (`withNetwork` in src/stand-ins/network.ts), which
 * reads it at each call. A story (or its meta) may declare a default profile
 * with `parameters: { network: { default: 'slow-3g' } }`: on arrival at the
 * story the toolbar's "Network" item is set to it and shows it, and the
 * operator can still switch from there (`createNetworkSelection`). The
 * effective profile's name is exposed as `window.__AH_NETWORK_PROFILE__` for
 * the readiness harness (scripts/measure-story-readiness.ts).
 */
declare global {
  interface Window {
    __AH_NETWORK_PROFILE__?: string;
  }
}

const selectNetwork = createNetworkSelection(DEFAULT_NETWORK_PROFILE_ID);

/** True when the preview was opened with `network` in its URL globals. */
function networkInUrl(): boolean {
  if (typeof window === 'undefined') return false;
  const globals = new URLSearchParams(window.location.search).get('globals') ?? '';
  return globals.split(';').some(entry => entry.split(':')[0] === 'network');
}

const withNetworkProfile = (Story: () => any, context: any) => {
  const [globals, updateGlobals] = useGlobals();
  const storyDefault = storyNetworkDefault(context.parameters);
  // Docs pages render several stories at once; they do not drive the toolbar.
  const decision =
    context.viewMode === 'story'
      ? selectNetwork({
          storyId: context.id,
          selected: globals.network,
          storyDefault,
          explicitInUrl: networkInUrl(),
        })
      : {
          profileId:
            storyDefault ?? networkProfileId(globals.network) ?? DEFAULT_NETWORK_PROFILE_ID,
        };
  const update = 'update' in decision ? decision.update : undefined;
  useEffect(() => {
    if (update) updateGlobals({ network: update });
  }, [update]);
  const profile = NETWORK_PROFILES[decision.profileId];
  setNetworkProfile(profile);
  if (typeof window !== 'undefined') window.__AH_NETWORK_PROFILE__ = profile.name;
  return <Story />;
};

/**
 * Console-error collector consumed by `.storybook/test-runner.ts`.
 *
 * The test-runner's `postVisit` hook fails a story that emitted console
 * errors, which it reads from `window.__STORYBOOK_CONSOLE_ERRORS__`. Nothing
 * ever created that global — the runner does not inject one — so the check
 * silently read `[]` for every story and never fired. Install the collector
 * here, in the preview iframe where the stories actually run.
 *
 * Scope is deliberately `console.error` only, matching what the hook claims to
 * enforce. Browser-generated messages (a failed resource fetch, a CSP
 * violation) are not console API calls and are intentionally not captured:
 * they are properties of the Storybook environment rather than of the
 * component under test.
 */
declare global {
  interface Window {
    __STORYBOOK_CONSOLE_ERRORS__?: string[];
  }
}

function formatConsoleArg(arg: unknown): string {
  if (arg instanceof Error) {
    return arg.stack ?? `${arg.name}: ${arg.message}`;
  }
  if (typeof arg === 'string') {
    return arg;
  }
  try {
    return JSON.stringify(arg);
  } catch {
    // Circular structures, getters that throw, DOM nodes — never let
    // formatting a diagnostic become the failure being diagnosed.
    return String(arg);
  }
}

if (typeof window !== 'undefined' && !window.__STORYBOOK_CONSOLE_ERRORS__) {
  window.__STORYBOOK_CONSOLE_ERRORS__ = [];
  const forwardToConsole = console.error.bind(console);
  console.error = (...args: unknown[]) => {
    try {
      window.__STORYBOOK_CONSOLE_ERRORS__?.push(args.map(formatConsoleArg).join(' '));
    } catch {
      // Collection is best-effort; it must never suppress the original call.
    }
    forwardToConsole(...args);
  };
}

export const globalTypes = {
  theme: {
    name: 'Theme',
    description: 'Color theme',
    defaultValue: 'dark',
    toolbar: {
      icon: 'paintbrush',
      dynamicTitle: true,
      // Every theme of the registry, its id as the value (`dark`, `light`,
      // `fjord`, ...), so a story URL's `globals=theme:<id>` selects it.
      items: THEMES.map(theme => ({
        value: theme.id,
        title: themeLabel(theme),
        right: theme.base,
      })),
    },
  },
  // The desktop app's OS window controls (macOS, Windows, Linux right or left)
  // over a full-page story, with the production safe area applied from a
  // simulated Window Controls Overlay (./window-controls.tsx, WUI-SH-9).
  windowControls: WINDOW_CONTROLS_GLOBAL_TYPE,
  network: {
    name: 'Network',
    description: 'Simulated network conditions for stand-in services (WTA-AREQ12)',
    defaultValue: DEFAULT_NETWORK_PROFILE_ID,
    toolbar: {
      title: 'Network',
      icon: 'globe',
      dynamicTitle: true,
      items: Object.entries(NETWORK_PROFILES).map(([value, profile]) => ({
        value,
        title: profile.name,
        right: Number.isFinite(profile.bandwidthKbps)
          ? `${profile.latencyMs} ms · ${profile.bandwidthKbps >= 1000 ? `${profile.bandwidthKbps / 1000} Mbps` : `${profile.bandwidthKbps} kbps`}`
          : 'no delay',
      })),
    },
  },
  // The TUI stories (WTA-AREQ15): the card style and TUI theme a capture is
  // drawn in, and the terminal palette the screen is shown with (it repaints only what the TUI
  // paints with ANSI colours: the `terminal` themes). Other stories ignore both.
  tuiUi: {
    name: 'UI',
    description:
      "What the TUI/Sessions stories play: the agent's own TUI or the Agent Harbor TUI (WebUI-Testing-Architecture.md WTA-AREQ16)",
    defaultValue: 'native',
    toolbar: {
      title: 'UI',
      icon: 'browser',
      dynamicTitle: true,
      items: SESSION_UIS.map(ui => ({ value: ui.value, title: ui.title })),
    },
  },
  tuiTheme: {
    name: 'TUI theme',
    description: 'The TUI theme the TUI stories are captured in (TUI-Color-Theme.md TCT-AREQ1)',
    defaultValue: 'catppuccin-mocha',
    toolbar: {
      title: 'TUI theme',
      icon: 'contrast',
      dynamicTitle: true,
      items: TUI_THEMES.map(theme => ({ value: theme, title: theme })),
    },
  },
  terminalPalette: {
    name: 'Terminal palette',
    description: 'The terminal palette the TUI stories are shown with (TCT-AREQ2)',
    defaultValue: 'auto',
    toolbar: {
      title: 'Palette',
      icon: 'grid',
      dynamicTitle: true,
      items: [
        { value: 'auto', title: 'Auto', right: 'by the TUI theme' },
        ...Object.entries(TERMINAL_PALETTES).map(([value, palette]) => ({
          value,
          title: palette.label,
          right: palette.light ? 'light' : 'dark',
        })),
      ],
    },
  },
};

const preview: Preview = {
  decorators: [withMetaProvider, withTheme, withWindowControls, withNetworkProfile, withRouter],

  parameters: {
    controls: {
      matchers: {
        color: /(background|color)$/i,
        date: /Date$/i,
      },
    },
    layout: 'centered',
    // Storybook's own sizes plus the phones of the phone stories
    // (WebUI-PRD.md WUI-PHONE-AREQ1): an iPhone 13, a Pixel 7 and a 360 px phone.
    viewport: {
      options: {
        ...MINIMAL_VIEWPORTS,
        iphone13: {
          name: 'iPhone 13 (390 × 844)',
          styles: { width: '390px', height: '844px' },
          type: 'mobile',
        },
        pixel7: {
          name: 'Pixel 7 (412 × 915)',
          styles: { width: '412px', height: '915px' },
          type: 'mobile',
        },
        // A small Android, for keyboard-up phone stories only, where the small
        // height is the point (WUI-PHONE-AREQ1); the rest use iphone13/pixel7.
        // A TV or a monitor seen across a room: large-screen mode's stories
        // (WebUI-PRD.md WCALL-AREQ9), which size their type for 1920 × 1080.
        tv1080: {
          name: 'TV (1920 × 1080)',
          styles: { width: '1920px', height: '1080px' },
          type: 'desktop',
        },
        phone360: {
          name: 'Small Android (360 × 640)',
          styles: { width: '360px', height: '640px' },
          type: 'mobile',
        },
      },
    },
    backgrounds: {
      options: {
        // The page colour of the selected theme (the `theme` global), so a
        // component story in light renders on the light page, not on black.
        dark: { name: 'Theme page', value: 'var(--surface-page)' },
        terminal: { name: 'terminal', value: '#0d1117' },
        light: { name: 'light', value: '#ffffff' },
      },
    },
    docs: {
      theme: create({
        ...darkTheme,
        appBorderRadius: 8,
      }),
    },
  },

  // Note: Do NOT enable global autodocs via `tags: ['autodocs']` here.
  // Stories that use 3-level titles (e.g., 'Components/Layout/Navbar') create
  // intermediate sidebar group nodes. With global autodocs, Storybook generates
  // docs pages for these group nodes too, but they have no stories — causing
  // NoStoryMatchError when clicked. Individual stories can opt-in to autodocs
  // by adding `tags: ['autodocs']` in their own meta.

  initialGlobals: {
    backgrounds: {
      value: 'dark',
    },
    theme: 'dark',
    network: DEFAULT_NETWORK_PROFILE_ID,
    windowControls: 'none',
  },
};

export default preview;
