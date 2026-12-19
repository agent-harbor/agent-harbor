/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PNG statistics and pixel diffs for the UI kit's browser checks
 * (question-kit-visual-check.ts, ui-kit-visual-check.ts), computed in a
 * Playwright page's canvas so the checks need no image library. A diff marks
 * each pixel whose largest channel difference exceeds the tolerance in red
 * over a dimmed copy of the first image, and groups the changed rows into
 * bands ([top, bottom, left, right]; gaps under 9 px joined).
 */

import type { Page } from 'playwright';

export interface ImageStats {
  width: number;
  height: number;
  colours: number;
  inked: number;
}

export interface ImageDiff {
  sameSize: boolean;
  /** Pixels with a channel differing by more than the tolerance. */
  changed: number;
  /** The largest channel difference anywhere. */
  maxDelta: number;
  total: number;
  bands: Array<[number, number, number, number]>;
  diffPng: string;
}

/**
 * Runs image analysis in a blank page's canvas (no image library needed). The
 * caller passes a fresh page; `close()` closes it.
 */
export async function imageTools(page: Page) {
  await page.setContent('<!doctype html><canvas></canvas>');
  const load = `async function load(src) {
      const img = new Image(); img.src = src; await img.decode();
      const c = document.createElement('canvas'); c.width = img.width; c.height = img.height;
      const x = c.getContext('2d'); x.drawImage(img, 0, 0);
      return { w: img.width, h: img.height, d: x.getImageData(0, 0, img.width, img.height).data };
    }`;
  await page.addScriptTag({ content: `window.__load = ${load};` });
  const url = (png: Buffer) => `data:image/png;base64,${png.toString('base64')}`;
  return {
    async stats(png: Buffer): Promise<ImageStats> {
      return page.evaluate(async src => {
        const { w, h, d } = await (
          window as unknown as {
            __load: (s: string) => Promise<{ w: number; h: number; d: Uint8ClampedArray }>;
          }
        ).__load(src);
        const colours = new Set<number>();
        const bg = [d[0], d[1], d[2]];
        let inked = 0;
        for (let i = 0; i < d.length; i += 4) {
          colours.add((d[i]! << 16) | (d[i + 1]! << 8) | d[i + 2]!);
          if (
            Math.abs(d[i]! - bg[0]!) + Math.abs(d[i + 1]! - bg[1]!) + Math.abs(d[i + 2]! - bg[2]!) >
            24
          )
            inked++;
        }
        return { width: w, height: h, colours: colours.size, inked: inked / (w * h) };
      }, url(png));
    },
    async diff(a: Buffer, b: Buffer, tolerance = 0): Promise<ImageDiff> {
      return page.evaluate(
        async ([sa, sb, tol]) => {
          const L = (
            window as unknown as {
              __load: (s: string) => Promise<{ w: number; h: number; d: Uint8ClampedArray }>;
            }
          ).__load;
          const A = await L(sa as string);
          const B = await L(sb as string);
          const w = Math.max(A.w, B.w);
          const h = Math.max(A.h, B.h);
          const c = document.createElement('canvas');
          c.width = w;
          c.height = h;
          const x = c.getContext('2d')!;
          const out = x.createImageData(w, h);
          let changed = 0;
          let maxDelta = 0;
          const rows = new Array<boolean>(h).fill(false);
          const xs: Array<[number, number]> = new Array(h);
          for (let y = 0; y < h; y++) {
            for (let px = 0; px < w; px++) {
              const o = (y * w + px) * 4;
              const inA = px < A.w && y < A.h;
              const inB = px < B.w && y < B.h;
              const ia = (y * A.w + px) * 4;
              const ib = (y * B.w + px) * 4;
              const delta =
                inA && inB
                  ? Math.max(
                      Math.abs(A.d[ia]! - B.d[ib]!),
                      Math.abs(A.d[ia + 1]! - B.d[ib + 1]!),
                      Math.abs(A.d[ia + 2]! - B.d[ib + 2]!),
                    )
                  : 255;
              maxDelta = Math.max(maxDelta, delta);
              const same = delta <= (tol as number);
              if (same) {
                const g = (A.d[ia]! + A.d[ia + 1]! + A.d[ia + 2]!) / 3;
                out.data[o] = out.data[o + 1] = out.data[o + 2] = 128 + g / 4;
              } else {
                changed++;
                rows[y] = true;
                const r = xs[y];
                xs[y] = r ? [Math.min(r[0], px), Math.max(r[1], px)] : [px, px];
                out.data[o] = 255;
                out.data[o + 1] = 0;
                out.data[o + 2] = 64;
              }
              out.data[o + 3] = 255;
            }
          }
          x.putImageData(out, 0, 0);
          // [top, bottom, left, right] of each run of changed rows (gaps under 9 px joined).
          const bands: Array<[number, number, number, number]> = [];
          for (let y = 0; y < h; y++) {
            if (!rows[y]) continue;
            const [l, r] = xs[y]!;
            const last = bands[bands.length - 1];
            if (last && y - last[1] <= 8) {
              last[1] = y;
              last[2] = Math.min(last[2], l);
              last[3] = Math.max(last[3], r);
            } else bands.push([y, y, l, r]);
          }
          return {
            sameSize: A.w === B.w && A.h === B.h,
            changed,
            maxDelta,
            total: w * h,
            bands,
            diffPng: c.toDataURL('image/png'),
          };
        },
        [url(a), url(b), tolerance] as const,
      );
    },
    /**
     * The images side by side, top-aligned, with a gutter between them and a
     * caption above each, on a neutral grey (a review sheet: before | after |
     * diff). Returns a PNG.
     */
    async sideBySide(images: Array<{ png: Buffer; caption: string }>): Promise<Buffer> {
      const dataUrl = await page.evaluate(
        async list => {
          const L = (
            window as unknown as {
              __load: (s: string) => Promise<{ w: number; h: number; d: Uint8ClampedArray }>;
            }
          ).__load;
          const loaded = await Promise.all(list.map(i => L(i.src)));
          const gutter = 24;
          const head = 28;
          const w = loaded.reduce((s, i) => s + i.w, 0) + gutter * (loaded.length + 1);
          const h = Math.max(...loaded.map(i => i.h)) + head + gutter;
          const c = document.createElement('canvas');
          c.width = w;
          c.height = h;
          const x = c.getContext('2d')!;
          x.fillStyle = 'rgb(128, 128, 128)';
          x.fillRect(0, 0, w, h);
          x.font = '16px sans-serif';
          let left = gutter;
          loaded.forEach((img, k) => {
            x.fillStyle = 'rgb(255, 255, 255)';
            x.fillText(list[k]!.caption, left, 20);
            const data = new ImageData(new Uint8ClampedArray(img.d), img.w, img.h);
            x.putImageData(data, left, head);
            left += img.w + gutter;
          });
          return c.toDataURL('image/png');
        },
        images.map(i => ({ src: url(i.png), caption: i.caption })),
      );
      return Buffer.from(dataUrl.split(',')[1]!, 'base64');
    },
    close: () => page.close(),
  };
}
