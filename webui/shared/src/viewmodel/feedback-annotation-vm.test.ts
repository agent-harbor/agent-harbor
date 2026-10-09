/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  DEFAULT_RENDERED_HTML_REFERENCE_SIZE,
  FeedbackAnnotationVM,
  anchorPoint,
  annotationReferenceSize,
  appendAnnotationsToResponse,
  displayToNormalized,
  normalizedToPixels,
  parseFeedbackAnnotations,
  type PixelBox,
  type PixelPoint,
} from './feedback-annotation-vm.js';

/** The mockup's natural size, and two widths it gets displayed at. */
const NATURAL: PixelBox = { width: 1919, height: 1079 };
const scaled = (width: number): PixelBox => ({
  width,
  height: (width * NATURAL.height) / NATURAL.width,
});
const DESKTOP = scaled(1366);
const PHONE = scaled(390);

/** Where a pointer is, on `box`, when it is over natural pixel `image`. */
function pointerOver(image: PixelPoint, box: PixelBox): PixelPoint {
  return { x: (image.x * box.width) / NATURAL.width, y: (image.y * box.height) / NATURAL.height };
}

/**
 * Drive one user session on a VM: a freehand stroke, a box, a strike-through
 * and an anchored comment, all given as natural-image positions and fed to
 * the VM as the pointer events a renderer of size `box` would produce.
 */
function drawSession(box: PixelBox): FeedbackAnnotationVM {
  const vm = new FeedbackAnnotationVM();
  const stroke: PixelPoint[] = [
    { x: 211, y: 97 },
    { x: 400.5, y: 130 },
    { x: 733, y: 101 },
  ];
  vm.setTool('freehand');
  vm.pointerDown('mockup', pointerOver(stroke[0]!, box), box);
  vm.pointerMove(pointerOver(stroke[1]!, box), box);
  vm.pointerUp(pointerOver(stroke[2]!, box), box);

  vm.setTool('rectangle');
  vm.pointerDown('mockup', pointerOver({ x: 1500, y: 40 }, box), box);
  vm.pointerMove(pointerOver({ x: 1700, y: 90 }, box), box);
  vm.pointerUp(pointerOver({ x: 1877, y: 133 }, box), box);

  vm.setTool('strikethrough');
  vm.pointerDown('mockup', pointerOver({ x: 120, y: 900 }, box), box);
  vm.pointerUp(pointerOver({ x: 1300, y: 900 }, box), box);

  vm.setTool('pin');
  vm.pointerDown('mockup', pointerOver({ x: 1367, y: 211 }, box), box);
  vm.setComment(3, 'This button is too small');
  return vm;
}

describe('feedback annotation viewmodel', () => {
  /**
   * Annotations made at one rendered width resolve to the same image
   * locations at another.
   *
   * The same user marks the same spots of a 1919x1079 mockup once on a
   * desktop-width render and once on a phone-width render, through the VM's
   * pointer API exactly as the renderer feeds it. The stored annotations must
   * be identical, each must resolve to the natural-image pixel that was
   * marked, and re-rendering one session at the other width must move every
   * mark by exactly the scale factor. Fails if coordinates are stored in
   * display pixels, which the spec's own viewport behaviour makes variable.
   *
   * @tag agent-question
   * @spec specs/Agent-Feedback.md
   */
  it('test_annotations_survive_a_re_render_at_a_different_width', () => {
    const onDesktop = drawSession(DESKTOP);
    const onPhone = drawSession(PHONE);

    // Four committed marks, nothing silently dropped.
    const stored = onDesktop.toWire();
    expect(stored.map(annotation => annotation.mark.kind)).toEqual([
      'freehand',
      'rectangle',
      'strikethrough',
      'pin',
    ]);

    // The stored form is independent of the width it was drawn at — byte for
    // byte on the wire. Display-pixel storage would differ by 3.5x here.
    expect(JSON.stringify(onPhone.toWire())).toBe(JSON.stringify(stored));

    // Every stored coordinate is a fraction of the attachment...
    for (const annotation of stored) {
      const points =
        annotation.mark.kind === 'freehand'
          ? annotation.mark.points
          : annotation.mark.kind === 'pin'
            ? [annotation.mark.at]
            : [annotation.mark.from, annotation.mark.to];
      for (const point of points) {
        expect(point.x).toBeGreaterThanOrEqual(0);
        expect(point.x).toBeLessThanOrEqual(1);
        expect(point.y).toBeGreaterThanOrEqual(0);
        expect(point.y).toBeLessThanOrEqual(1);
      }
    }

    // ...that resolves to the natural-image pixel the user marked.
    const pin = stored[3]!;
    expect(pin.comment).toBe('This button is too small');
    const pinned = normalizedToPixels(anchorPoint(pin.mark), NATURAL);
    expect(Math.round(pinned.x)).toBe(1367);
    expect(Math.round(pinned.y)).toBe(211);
    expect(Math.abs(pinned.x - 1367)).toBeLessThan(0.01);

    // Re-rendering the desktop session at phone width scales every mark by
    // exactly phone/desktop, and maps back to the same image locations.
    const atDesktop = onDesktop.renderAt('mockup', DESKTOP);
    const atPhone = onDesktop.renderAt('mockup', PHONE);
    expect(atPhone).toHaveLength(atDesktop.length);
    const ratio = PHONE.width / DESKTOP.width;
    atDesktop.forEach((mark, i) => {
      const phoneMark = atPhone[i]!;
      expect(phoneMark.kind).toBe(mark.kind);
      expect(phoneMark.points).toHaveLength(mark.points.length);
      mark.points.forEach((point, j) => {
        const phonePoint = phoneMark.points[j]!;
        expect(phonePoint.x).toBeCloseTo(point.x * ratio, 9);
        expect(phonePoint.y).toBeCloseTo(point.y * ratio, 9);
        // Pointer position on the phone render -> stored -> natural pixels is
        // the same natural pixel as from the desktop render.
        const fromPhone = normalizedToPixels(displayToNormalized(phonePoint, PHONE), NATURAL);
        const fromDesktop = normalizedToPixels(displayToNormalized(point, DESKTOP), NATURAL);
        expect(fromPhone).toEqual(fromDesktop);
      });
    });

    // The stored geometry itself never changes across renders: projecting
    // back from either render's pixels reproduces it bit-for-bit.
    for (const box of [DESKTOP, PHONE, NATURAL]) {
      for (const annotation of stored) {
        if (annotation.mark.kind !== 'pin') continue;
        const there = normalizedToPixels(annotation.mark.at, box);
        expect(displayToNormalized(there, box)).toEqual(annotation.mark.at);
      }
    }
  });

  it('discards marks with no extent and keeps attachments apart', () => {
    const vm = new FeedbackAnnotationVM();
    const box = { width: 400, height: 200 };
    vm.setTool('rectangle');
    vm.pointerDown('a', { x: 10, y: 10 }, box);
    vm.pointerUp({ x: 10, y: 10 }, box);
    vm.setTool('freehand');
    vm.pointerDown('a', { x: 10, y: 10 }, box);
    vm.pointerUp();
    expect(vm.all).toHaveLength(0);

    vm.setTool('pin');
    vm.pointerDown('a', { x: 100, y: 50 }, box);
    vm.pointerDown('b', { x: 300, y: 150 }, box);
    expect(vm.forAttachment('a').map(entry => entry.index)).toEqual([0]);
    expect(vm.forAttachment('b').map(entry => entry.index)).toEqual([1]);
    vm.setComment(1, '   ');
    expect(vm.toWire()[1]).not.toHaveProperty('comment');
    vm.remove(0);
    expect(vm.toWire()).toEqual([
      { attachmentId: 'b', mark: { kind: 'pin', at: { x: 0.75, y: 0.75 } } },
    ]);
    expect(() => displayToNormalized({ x: 1, y: 1 }, { width: 0, height: 10 })).toThrow(RangeError);
  });

  it('parses only well-formed annotations from untrusted input', () => {
    const pin = { attachmentId: 'a', mark: { kind: 'pin', at: { x: 0.5, y: 0.5 } } };
    expect(parseFeedbackAnnotations([pin])).toEqual([pin]);
    expect(parseFeedbackAnnotations('data:image/png;base64,AAAA')).toBeNull();
    expect(
      parseFeedbackAnnotations([{ ...pin, mark: { kind: 'bitmap', png: 'AAAA' } }]),
    ).toBeNull();
    expect(
      parseFeedbackAnnotations([{ ...pin, mark: { kind: 'pin', at: { x: 1.5, y: 0 } } }]),
    ).toBeNull();
    expect(parseFeedbackAnnotations([{ ...pin, image: 'data:...' }])).toBeNull();
    // The server-resolved source capture of a derived mockup (Design-First
    // M3) is accepted in its exact shape and nothing looser.
    const derived = {
      ...pin,
      sourceCapture: { screen: 'settings', src: 'assets/captures/settings.png' },
    };
    expect(parseFeedbackAnnotations([derived])).toEqual([derived]);
    expect(
      parseFeedbackAnnotations([{ ...pin, sourceCapture: { ...derived.sourceCapture, png: 'A' } }]),
    ).toBeNull();
    expect(parseFeedbackAnnotations([{ ...pin, sourceCapture: 'settings' }])).toBeNull();
    expect(appendAnnotationsToResponse('text', [pin])).toMatchObject({ ok: false });
    expect(appendAnnotationsToResponse({ text: 'x' }, [pin])).toEqual({
      ok: true,
      response: { text: 'x', annotations: [pin] },
    });
  });

  it('gives rendered HTML a fixed reference frame and leaves images to their own extent', () => {
    expect(annotationReferenceSize({ type: 'url', width: 1440, height: 900 })).toEqual({
      width: 1440,
      height: 900,
    });
    // Each missing (or unusable) hint falls back independently, matching the
    // Rust contract's `annotation_reference_size`.
    expect(annotationReferenceSize({ type: 'url', width: 1024 })).toEqual({
      width: 1024,
      height: DEFAULT_RENDERED_HTML_REFERENCE_SIZE.height,
    });
    expect(annotationReferenceSize({ type: 'url', width: 0, height: Number.NaN })).toEqual(
      DEFAULT_RENDERED_HTML_REFERENCE_SIZE,
    );
    expect(annotationReferenceSize({ type: 'image', width: 640, height: 360 })).toBeNull();
    expect(annotationReferenceSize({ type: 'video' })).toBeNull();

    // A mark on rendered HTML drawn at two display widths of the same frame
    // stores identically and resolves to the same page CSS pixel.
    const frame = annotationReferenceSize({ type: 'url', width: 1280, height: 720 })!;
    const marked = [frame.width / 2, frame.width / 5].map(display => {
      const box = { width: display, height: (display * frame.height) / frame.width };
      const vm = new FeedbackAnnotationVM();
      vm.setTool('pin');
      vm.pointerDown(
        'page',
        { x: (960 / frame.width) * box.width, y: (120 / frame.height) * box.height },
        box,
      );
      return vm.toWire()[0]!;
    });
    expect(marked[0]).toEqual(marked[1]);
    const pin = marked[0]!.mark;
    if (pin.kind !== 'pin') throw new Error('expected a pin');
    const onPage = normalizedToPixels(pin.at, frame);
    expect(Math.round(onPage.x)).toBe(960);
    expect(Math.round(onPage.y)).toBe(120);
  });
});
