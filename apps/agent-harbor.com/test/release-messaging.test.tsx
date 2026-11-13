/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import test from 'node:test';
import { readFileSync, writeFileSync } from 'node:fs';
import assert from 'node:assert/strict';
import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import Navbar from '../app/components/layout/Navbar';
import Hero from '../app/components/sections/Hero';
import CTASection from '../app/components/sections/CTASection';
import {
  appUrl,
  installCommand,
  installDocsUrl,
  installScriptUrl,
  linuxPortableUrl,
  loginUrl,
  macosDmgUrl,
} from '../app/lib/constants';

test('the install one-liner pipes the published install script into a shell', () => {
  assert.equal(installScriptUrl, 'https://install.agent-harbor.com');
  assert.equal(installCommand, 'curl -fsSL https://install.agent-harbor.com | sh');
});

/**
 * Linking the marketing site at the bare apex would bounce an anonymous visitor
 * straight back here: the front-door Worker redirects unauthenticated
 * navigations of `/` to this site, and only allowlisted paths such as
 * `/auth/login` render. A login button pointing at `appUrl` is therefore a
 * redirect loop, not a login button.
 */
test('the login target is the app login route, not the front-door-protected apex', () => {
  assert.equal(loginUrl, `${appUrl}/auth/login`);
  assert.notEqual(loginUrl, appUrl);
  assert.match(loginUrl, /^https:\/\/agent-harbor\.com\/auth\/login$/);
});

test('the navbar puts a login button in the top-right corner at every breakpoint', () => {
  const markup = renderToStaticMarkup(<Navbar />);

  assert.match(markup, /data-login-link/);
  assert.ok(
    markup.includes(`href="${loginUrl}"`),
    `navbar should link to ${loginUrl}, got: ${markup.slice(0, 600)}`,
  );

  // The nav links collapse below `md`, but the login affordance must not: it is
  // the entry point for existing users. Guard the anchor's own classes rather
  // than the whole navbar, which legitimately contains `hidden md:*` elsewhere.
  const loginAnchor = markup.match(/<a[^>]*data-login-link[^>]*>/)?.[0] ?? '';
  assert.notEqual(loginAnchor, '', 'expected a rendered login anchor');
  assert.doesNotMatch(loginAnchor, /\bhidden\b/);

  // Adding a right-hand element to a navbar that previously had none at mobile
  // widths introduces an overflow risk: the wordmark must yield, and the button
  // must not shrink or wrap. Matches how mobile-layout-regression.test.tsx pins
  // layout contracts by class.
  assert.match(loginAnchor, /shrink-0/);
  assert.match(loginAnchor, /whitespace-nowrap/);
  assert.match(markup, /flex items-center gap-2 min-w-0/);
  assert.match(markup, /truncate/);

  // The release posture: the navbar CTA installs, it does not gate on signup.
  assert.doesNotMatch(markup, /early access/i);
});

/**
 * The download entry points are the primary release channel (specs/Packaging.md,
 * PKG-AREQ2) and must carry the latest release to a visitor without an account.
 * They once pointed at `github.com/agent-harbor/agent-harbor/releases/latest`:
 * that repository is internal, so every visitor got a 404, and the page never
 * said that macOS builds are Apple Silicon only (PKG-AREQ4). The probe
 * `scripts/check-public-channels.sh` reads these same links.
 */
test('the download links are anonymous aliases that always name the latest release', () => {
  assert.equal(
    macosDmgUrl,
    'https://downloads.agent-harbor.com/macos/latest/AgentHarbor-latest-arm64.dmg',
  );
  assert.equal(
    linuxPortableUrl,
    'https://downloads.agent-harbor.com/linux/latest/agent-harbor-portable-latest-x86_64-linux.tar.gz',
  );
  assert.equal(installDocsUrl, 'https://docs.agent-harbor.com/getting-started/installation');
});

test('the page offers Apple Silicon macOS downloads and names no Intel build', () => {
  for (const [name, markup] of [
    ['hero', renderToStaticMarkup(<Hero />)],
    ['closing CTA', renderToStaticMarkup(<CTASection />)],
  ] as const) {
    assert.ok(markup.includes(`href="${macosDmgUrl}"`), `${name} must link the macOS DMG`);
    assert.ok(markup.includes(`href="${linuxPortableUrl}"`), `${name} must link the Linux archive`);
    assert.match(markup, /Apple Silicon/, `${name} must say macOS is Apple Silicon`);
    assert.doesNotMatch(markup, /intel/i, `${name} must not name Intel`);
    assert.doesNotMatch(
      markup,
      /x86_64-apple|macos\/[^"]*x86_64/i,
      `${name} offers an Intel macOS file`,
    );
    // Internal repository, 404 anonymously, and no longer part of this page.
    assert.doesNotMatch(markup, /github\.com\/agent-harbor\/agent-harbor(-public)?\/releases/);
    // Every link to the downloads host is a `latest` alias, never a pinned version.
    for (const [, href] of markup.matchAll(
      /href="(https:\/\/downloads\.agent-harbor\.com\/[^"]*)"/g,
    )) {
      assert.match(href, /^https:\/\/downloads\.agent-harbor\.com\/(macos|linux)\/latest\//, href);
    }
  }
});

test('the page does not promise a Windows installer it cannot link to anonymously', () => {
  // The Windows installers are only on the (internal) release repository.
  assert.doesNotMatch(renderToStaticMarkup(<Hero />), /windows/i);
  assert.doesNotMatch(renderToStaticMarkup(<CTASection />), /windows/i);
});

test('the hero promotes the install command and the downloads', () => {
  const markup = renderToStaticMarkup(<Hero />);

  assert.match(markup, /data-install-command/);
  assert.ok(
    markup.includes(installCommand),
    `hero markup should contain the install command, got: ${markup.slice(0, 400)}`,
  );
  assert.ok(markup.includes(macosDmgUrl));
  assert.match(markup, /Read the docs/);
});

test('the closing CTA offers the install script instead of a waitlist', () => {
  const markup = renderToStaticMarkup(<CTASection />);

  assert.match(markup, /id="install"/);
  assert.ok(markup.includes(installCommand));
  assert.ok(markup.includes(macosDmgUrl));
  assert.ok(markup.includes(installDocsUrl));
  assert.match(markup, new RegExp(loginUrl.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));

  // The release posture: no signup capture anywhere in the closing section.
  assert.doesNotMatch(markup, /waitlist/i);
  assert.doesNotMatch(markup, /early access/i);
  assert.doesNotMatch(markup, /<form/i);
  assert.doesNotMatch(markup, /type="email"/);
});

test('the closing CTA keeps the normalized section rhythm', () => {
  // Mirrors mobile-layout-regression.test.tsx: the spacing contract must survive
  // the waitlist-to-install rewrite.
  const markup = renderToStaticMarkup(<CTASection />);
  assert.match(markup, /max-w-5xl mx-auto px-8 pt-24 pb-32 text-center/);
});

/**
 * `tests/check-public-channels-test` (the channel probe's tests, repository
 * root) reads the website through a recorded page. That page is the markup of
 * the two sections that carry the download links, so the probe's website
 * scenarios exercise the links this site really renders. If this test fails,
 * the links or the Apple Silicon wording changed: regenerate the recording with
 * `UPDATE_PROBE_FIXTURE=1 yarn test` in apps/agent-harbor.com and rerun
 * `just test-check-public-channels`.
 */
test('the channel probe fixture is exactly what the download sections render', () => {
  const fixture = new URL(
    '../../../tests/fixtures/public-channels/website-downloads-rendered.html',
    import.meta.url,
  );
  const rendered = `<!DOCTYPE html><html lang="en"><body>${renderToStaticMarkup(<Hero />)}${renderToStaticMarkup(<CTASection />)}</body></html>\n`;
  if (process.env.UPDATE_PROBE_FIXTURE === '1') {
    writeFileSync(fixture, rendered);
  }
  assert.equal(readFileSync(fixture, 'utf8'), rendered);
});
