/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export const siteName = 'Agent Harbor';
export const siteUrl = 'https://agent-harbor.dev';
export const opengraphImageUrl = `${siteUrl}/opengraph-image.png`;
export const xUrl = 'https://x.com/agent_harbor';

/**
 * The hosted app lives on the apex domain behind the front-door Worker, which
 * bounces anonymous *navigations* back to this marketing site. Link straight at
 * the login route rather than the apex: `/auth/login` is on the Worker's public
 * allowlist, so it renders the sign-in page, while `https://agent-harbor.com/`
 * would redirect an anonymous visitor right back here.
 */
export const appUrl = 'https://agent-harbor.com';
export const loginUrl = `${appUrl}/auth/login`;

export const docsUrl = 'https://docs.agent-harbor.com';

/**
 * `install.agent-harbor.com` serves the bundled install script as text/plain,
 * so it can be piped straight into a shell. Keep the flags in sync with the
 * documented one-liner in the docs site and README.
 */
export const installScriptUrl = 'https://install.agent-harbor.com';
export const installCommand = `curl -fsSL ${installScriptUrl} | sh`;

export const releasesUrl = 'https://github.com/agent-harbor/agent-harbor/releases/latest';
