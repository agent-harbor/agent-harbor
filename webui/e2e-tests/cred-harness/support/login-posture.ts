/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The login browser's automation posture. The definition lives in
 * `crates/ah-credentials/data/login-browser-posture.json`; the Rust launcher
 * (`ah_credentials::login_posture`) embeds the same file, so this harness and
 * the product cannot drift apart.
 */

import { readFileSync } from 'node:fs';
import path from 'node:path';

export interface LoginBrowserPosture {
  chromium_args: string[];
  ignored_default_args: string[];
  forbidden_user_agent_tokens: string[];
  proxy_bypass_login_origins: boolean;
}

const POSTURE_PATH = path.resolve(
  __dirname,
  '../../../../crates/ah-credentials/data/login-browser-posture.json',
);

export function loadPosture(): LoginBrowserPosture {
  return JSON.parse(readFileSync(POSTURE_PATH, 'utf8')) as LoginBrowserPosture;
}

/** Chromium launch args for a login at `loginHosts`, login hosts kept out of the proxy. */
export function launchArgs(posture: LoginBrowserPosture, loginHosts: string[]): string[] {
  const args = [...posture.chromium_args];
  if (posture.proxy_bypass_login_origins && loginHosts.length > 0) {
    for (const host of loginHosts) {
      if (!/^[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?$/.test(host)) {
        throw new Error(`login host ${host} is not a plain host name`);
      }
    }
    args.push(`--proxy-bypass-list=${loginHosts.join(';')}`);
  }
  return args;
}

/** The user agent with every forbidden token removed (HeadlessChrome -> Chrome). */
export function cleanUserAgent(posture: LoginBrowserPosture, userAgent: string): string {
  let ua = userAgent;
  for (const token of posture.forbidden_user_agent_tokens) {
    if (token.endsWith('/')) {
      const product = token.slice(0, -1);
      ua = ua
        .split(/\s+/)
        .filter(part => !part.startsWith(`${product}/`))
        .join(' ');
    } else {
      ua = ua.split(token).join(token.replace(/^Headless/, ''));
    }
  }
  return ua.split(/\s+/).filter(Boolean).join(' ');
}
