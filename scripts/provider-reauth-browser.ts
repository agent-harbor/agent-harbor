#!/usr/bin/env npx tsx
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Provider Re-auth Browser
 *
 * Opens provider OAuth/login URLs in an Agent Harbor browser profile. This is
 * used as the target of the BROWSER environment variable while native agent
 * login commands run, so subscription login flows use persistent AH-controlled
 * browser profiles instead of the user's default browser profile.
 */

import { BrowserLauncher } from './browser-launcher.js';

type Service = 'chatgpt' | 'claude' | 'cursor' | 'gemini';

const SERVICE_DEFAULT_URLS: Record<Service, string> = {
  chatgpt: 'https://chatgpt.com',
  claude: 'https://claude.ai',
  cursor: 'https://cursor.com',
  gemini: 'https://gemini.google.com',
};

interface Args {
  profile: string;
  service: Service;
  timeoutSeconds: number;
  urls: string[];
}

function parseArgs(argv: string[]): Args {
  let profile = process.env.AGENT_BROWSER_PROFILE || 'default';
  let service: Service = 'chatgpt';
  let timeoutSeconds = 1800;
  const urls: string[] = [];

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--profile') {
      profile = argv[++i] ?? profile;
    } else if (arg === '--service') {
      const value = argv[++i] as Service | undefined;
      if (!value || !(value in SERVICE_DEFAULT_URLS)) {
        throw new Error(`Unsupported service: ${value ?? ''}`);
      }
      service = value;
    } else if (arg === '--timeout-seconds') {
      const value = Number.parseInt(argv[++i] ?? '', 10);
      if (!Number.isFinite(value) || value < 0) {
        throw new Error('Expected --timeout-seconds to be a non-negative integer');
      }
      timeoutSeconds = value;
    } else if (arg.startsWith('-')) {
      throw new Error(`Unknown option: ${arg}`);
    } else {
      urls.push(arg);
    }
  }

  return { profile, service, timeoutSeconds, urls };
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const targetUrls = args.urls.length > 0 ? args.urls : [SERVICE_DEFAULT_URLS[args.service]];

  console.log(
    `[provider-reauth-browser] Opening ${args.service} login in profile "${args.profile}"`,
  );
  for (const url of targetUrls) {
    console.log(`[provider-reauth-browser] URL: ${url}`);
  }

  const context = await BrowserLauncher.launch({
    profileName: args.profile,
    headless: false,
    timeout: 0,
    viewport: { width: 1280, height: 900 },
  });

  const firstPage = context.pages()[0] || (await context.newPage());
  firstPage.setDefaultTimeout(120000);

  for (let i = 0; i < targetUrls.length; i += 1) {
    const page = i === 0 ? firstPage : await context.newPage();
    await page.goto(targetUrls[i], { waitUntil: 'domcontentloaded', timeout: 120000 });
  }

  let closed = false;
  const closePromise = context.waitForEvent('close', { timeout: 0 }).then(() => {
    closed = true;
  });
  if (args.timeoutSeconds === 0) {
    await closePromise;
    return;
  }

  const timeoutPromise = new Promise<void>(resolve => {
    setTimeout(resolve, args.timeoutSeconds * 1000);
  });

  await Promise.race([closePromise, timeoutPromise]);
  if (!closed) {
    await context.close();
  }
}

main().catch(error => {
  console.error('[provider-reauth-browser] Error:', error);
  process.exit(1);
});
