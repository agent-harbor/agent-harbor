/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The progress ring (operator, 2026-11-18: "they might look better if we make
 * them colored outlines with an empty center"): an arc in the state's colour
 * over a faint track of the same hue, an empty centre, a plain ring without
 * progress; still an image named by its state and fraction.
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { ProgressDot, ringDashArray, ringStroke } from '../ProgressDot';

afterEach(() => cleanup());

const circles = (el: Element) => [...el.querySelectorAll('circle')];

describe('ProgressDot as a ring', () => {
  it('draws a track and an arc of the fraction, with no fill (an empty centre)', () => {
    render(() => <ProgressDot tone="running" fraction={0.25} />);
    const dot = screen.getByTestId('progress-dot');
    expect(dot.getAttribute('role')).toBe('img');
    expect(dot.getAttribute('aria-label')).toBe('Running · 25% done');
    expect(dot.getAttribute('title')).toBe('Running · 25% done');
    expect(dot.style.width).toBe('12px');
    for (const circle of circles(dot)) {
      expect(circle.getAttribute('fill')).toBe('none');
      expect(circle.getAttribute('stroke')).toBe('currentColor');
      expect(circle.getAttribute('stroke-width')).toBe('2');
    }
    const track = dot.querySelector('[data-testid="progress-dot-track"]')!;
    expect(track.getAttribute('stroke-opacity')).toBe('0.25');
    const arc = dot.querySelector('[data-testid="progress-dot-wedge"]')!;
    // Radius 5 (12 px less the 2 px stroke, halved): a quarter of 10π.
    expect(arc.getAttribute('stroke-dasharray')).toBe(ringDashArray(0.25, 5));
    expect(arc.getAttribute('stroke-dasharray')).toBe('7.854 31.416');
    // From twelve o'clock, clockwise.
    expect(arc.getAttribute('transform')).toBe('rotate(-90 6 6)');
  });

  it('is a plain ring without progress, and a bare track at 0', () => {
    render(() => (
      <>
        <ProgressDot tone="waiting" testId="plain" />
        <ProgressDot tone="idle" fraction={0} testId="zero" />
      </>
    ));
    const plain = screen.getByTestId('plain');
    expect(plain.getAttribute('aria-label')).toBe('Waiting');
    expect(circles(plain)).toHaveLength(1);
    expect(plain.querySelector('[data-testid="progress-dot-ring"]')!.getAttribute('fill')).toBe(
      'none',
    );
    const zero = screen.getByTestId('zero');
    expect(zero.querySelector('[data-testid="progress-dot-track"]')).toBeTruthy();
    expect(zero.querySelector('[data-testid="progress-dot-wedge"]')).toBeNull();
  });

  it('closes the ring when done and scales its stroke with its size', () => {
    render(() => <ProgressDot tone="done" fraction={1} size={24} />);
    const arc = screen
      .getByTestId('progress-dot')
      .querySelector('[data-testid="progress-dot-wedge"]')!;
    expect(arc.getAttribute('stroke-linecap')).toBe('butt');
    expect(arc.getAttribute('stroke-width')).toBe('4');
    expect(ringStroke(12)).toBe(2);
    expect(ringStroke(6)).toBe(1.5);
  });
});
