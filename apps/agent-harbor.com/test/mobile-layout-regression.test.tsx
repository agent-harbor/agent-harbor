/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import test from 'node:test';
import assert from 'node:assert/strict';
import * as React from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import Capabilities from '../app/components/sections/Capabilities';
import CTASection from '../app/components/sections/CTASection';
import Workflow from '../app/components/sections/Workflow';
import { capabilities } from '../app/components/sections/capabilities-data';
import {
  getDeltaFrames,
  scalePerFrameDecay,
  scalePerFrameLerp,
} from '../app/components/matrixAnimation';

test('mobile capabilities layout renders every capability card in normal document flow', () => {
  const markup = renderToStaticMarkup(<Capabilities layoutMode="mobile" />);

  assert.match(markup, /data-capabilities-layout="mobile"/);
  assert.doesNotMatch(markup, /data-capabilities-layout="desktop"/);
  assert.match(markup, /lg:hidden max-w-7xl mx-auto px-6 pt-20 pb-14/);
  assert.match(markup, /font-headline text-3xl font-bold mb-8/);
  assert.match(markup, /data-capability-reveal="hidden"/);
  assert.match(markup, /will-change-\[opacity,transform\]/);
  assert.match(markup, /translate3d\(0, 56px, 0\) scale\(0\.965\)/);

  for (const capability of capabilities) {
    assert.match(markup, new RegExp(capability.title));
    assert.match(markup, new RegExp(capability.label));
  }

  assert.doesNotMatch(markup, /height:120vh/);
});

test('desktop capabilities layout keeps the scroll-scrub container', () => {
  const markup = renderToStaticMarkup(<Capabilities layoutMode="desktop" />);

  assert.match(markup, /data-capabilities-layout="desktop"/);
  assert.doesNotMatch(markup, /data-capabilities-layout="mobile"/);
  assert.match(markup, /data-matrix-boundary="end"/);
  assert.match(markup, /relative hidden lg:block/);
  assert.match(markup, /height:120vh/);
  assert.match(markup, /Isolated Execution/);
  assert.match(markup, /sticky top-0 flex h-\[60vh\] items-start pt-\[15vh\]/);
  assert.match(markup, /type="button"/);
  assert.doesNotMatch(markup, /href="#/);
});

test('workflow and CTA spacing use the normalized section rhythm', () => {
  const workflowMarkup = renderToStaticMarkup(<Workflow />);
  const ctaMarkup = renderToStaticMarkup(<CTASection />);

  assert.match(workflowMarkup, /max-w-7xl mx-auto px-8 pt-40 pb-32/);
  assert.match(ctaMarkup, /max-w-5xl mx-auto px-8 pt-24 pb-32 text-center/);
});

test('matrix animation helpers preserve timing across slower frame rates', () => {
  const halfRateFrames = getDeltaFrames((1000 / 60) * 2);
  assert.equal(halfRateFrames, 2);

  const twoFastDecaySteps = scalePerFrameDecay(0.82, 1) * scalePerFrameDecay(0.82, 1);
  const oneSlowDecayStep = scalePerFrameDecay(0.82, 2);
  assert.ok(Math.abs(twoFastDecaySteps - oneSlowDecayStep) < 1e-10);

  const twoFastLerpSteps = 1 - Math.pow(1 - scalePerFrameLerp(0.08, 1), 2);
  const oneSlowLerpStep = scalePerFrameLerp(0.08, 2);
  assert.ok(Math.abs(twoFastLerpSteps - oneSlowLerpStep) < 1e-10);
});
