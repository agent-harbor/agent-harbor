/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import Navbar from '../app/components/layout/Navbar';
import Hero from '../app/components/sections/Hero';
import CTASection from '../app/components/sections/CTASection';
import { appUrl, installCommand, installScriptUrl, loginUrl } from '../app/lib/constants';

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

test('the hero promotes the install command and the downloads', () => {
  const markup = renderToStaticMarkup(<Hero />);

  assert.match(markup, /data-install-command/);
  assert.ok(
    markup.includes(installCommand),
    `hero markup should contain the install command, got: ${markup.slice(0, 400)}`,
  );
  assert.match(markup, /releases\/latest/);
  assert.match(markup, /Read the docs/);
});

test('the closing CTA offers the install script instead of a waitlist', () => {
  const markup = renderToStaticMarkup(<CTASection />);

  assert.match(markup, /id="install"/);
  assert.ok(markup.includes(installCommand));
  assert.match(markup, /All downloads/);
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
