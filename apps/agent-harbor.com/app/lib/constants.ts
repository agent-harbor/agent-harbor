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

/** The user guide to the sandbox, linked from the Sandboxing & Security page. */
export const sandboxingDocsUrl = `${docsUrl}/features/sandboxing`;

/**
 * `install.agent-harbor.com` serves the bundled install script as text/plain,
 * so it can be piped straight into a shell. Keep the flags in sync with the
 * documented one-liner in the docs site and README.
 */
export const installScriptUrl = 'https://install.agent-harbor.com';
export const installCommand = `curl -fsSL ${installScriptUrl} | sh`;

/**
 * Download entry points. They point at `downloads.agent-harbor.com`, which is
 * readable without an account, and at its `latest` aliases, which each release
 * replaces, so the site never names a version and cannot lag a release.
 *
 * They deliberately do not point at a GitHub releases page: the repository the
 * releases are cut in is internal, and `.../releases/latest` answers 404 to a
 * visitor. `scripts/check-public-channels.sh` reads these links to check the
 * website (specs/Packaging.md, "Public Release Channels", channel 1).
 *
 * macOS is Apple Silicon only, and the page says so (PKG-AREQ4): releases carry
 * no build for Intel Macs. The Linux archive is for x86_64.
 */
export const downloadsUrl = 'https://downloads.agent-harbor.com';
export const macosDmgUrl = `${downloadsUrl}/macos/latest/AgentHarbor-latest-arm64.dmg`;
export const linuxPortableUrl = `${downloadsUrl}/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz`;

/** Distro packages (APT, YUM, Arch, Alpine) and Homebrew are explained here. */
export const installDocsUrl = `${docsUrl}/getting-started/installation`;
