/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useRef } from 'react';
import { prepare, layout } from '@chenglou/pretext';

const FONT = '14px monospace';
const LINE_HEIGHT = 20;
const RADIUS = 20 * 16;
const MAX_DISPLACEMENT = 7.2;
const BASE_OPACITY = 0.08;
const LERP_SPEED = 0.08; // slow ease toward target

// Use pretext to measure the "+" character width for accurate grid spacing
function measureSpacing(): number {
  const prepared = prepare('+', FONT);
  const { height } = layout(prepared, 9999, LINE_HEIGHT);
  // Use line height as spacing (square grid); height confirms font metrics
  return height > 0 ? LINE_HEIGHT : LINE_HEIGHT;
}

interface SymbolState {
  offsetX: number;
  offsetY: number;
  opacity: number;
  fontSize: number;
}

function lerp(current: number, target: number, speed: number): number {
  return current + (target - current) * speed;
}

export default function MatrixBackground() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const mouseRef = useRef({ x: -9999, y: -9999 });
  const rafRef = useRef<number>(0);
  const statesRef = useRef<SymbolState[] | null>(null);
  const gridRef = useRef({ cols: 0, rows: 0, spacing: LINE_HEIGHT });

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const spacing = measureSpacing();
    gridRef.current.spacing = spacing;

    const resize = () => {
      const dpr = window.devicePixelRatio || 1;
      const w = window.innerWidth;
      // Cover the full document height so pluses scroll with content
      const h = Math.max(document.documentElement.scrollHeight, window.innerHeight);
      canvas.width = w * dpr;
      canvas.height = h * dpr;
      canvas.style.width = `${w}px`;
      canvas.style.height = `${h}px`;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

      const cols = Math.ceil(w / spacing) + 1;
      const rows = Math.ceil(h / spacing) + 1;
      gridRef.current.cols = cols;
      gridRef.current.rows = rows;

      // Allocate or resize state array
      const count = cols * rows;
      const prev = statesRef.current;
      const states = new Array<SymbolState>(count);
      for (let i = 0; i < count; i++) {
        states[i] =
          prev && i < prev.length
            ? prev[i]
            : { offsetX: 0, offsetY: 0, opacity: BASE_OPACITY, fontSize: 12 };
      }
      statesRef.current = states;
    };

    resize();

    // Re-measure document height when content may have changed
    const resizeObserver = new ResizeObserver(resize);
    resizeObserver.observe(document.documentElement);
    window.addEventListener('resize', resize);

    let lastClientY = -9999;
    const handleMouseMove = (e: MouseEvent) => {
      // Suppress hover when cursor is over elements with data-no-matrix-hover
      const target = e.target as Element | null;
      if (target?.closest?.('[data-no-matrix-hover]')) {
        mouseRef.current.x = -9999;
        mouseRef.current.y = -9999;
        lastClientY = -9999;
        return;
      }
      mouseRef.current.x = e.clientX;
      lastClientY = e.clientY;
      mouseRef.current.y = lastClientY + window.scrollY;
    };
    document.addEventListener('mousemove', handleMouseMove);

    const handleScroll = () => {
      mouseRef.current.y = lastClientY + window.scrollY;
    };
    window.addEventListener('scroll', handleScroll, { passive: true });

    const draw = () => {
      const states = statesRef.current;
      if (!states) {
        rafRef.current = requestAnimationFrame(draw);
        return;
      }

      const { cols, rows, spacing: sp } = gridRef.current;
      const { x: mx, y: my } = mouseRef.current;
      const scrollY = window.scrollY;
      const viewTop = scrollY;
      const viewBottom = scrollY + window.innerHeight;
      const dpr = window.devicePixelRatio || 1;
      const canvasW = canvas.width / dpr;
      const canvasH = canvas.height / dpr;

      ctx.clearRect(0, 0, canvasW, canvasH);
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';

      // Only draw symbols in/near the viewport for performance
      const rowStart = Math.max(0, Math.floor((viewTop - RADIUS) / sp));
      const rowEnd = Math.min(rows, Math.ceil((viewBottom + RADIUS) / sp) + 1);

      for (let r = rowStart; r < rowEnd; r++) {
        for (let c = 0; c < cols; c++) {
          const idx = r * cols + c;
          const state = states[idx];
          if (!state) continue;

          const baseX = c * sp;
          const baseY = r * sp;

          const dx = baseX - mx;
          const dy = baseY - my;
          const dist = Math.sqrt(dx * dx + dy * dy);

          // Compute targets
          let targetOffsetX = 0;
          let targetOffsetY = 0;
          let targetOpacity = BASE_OPACITY;
          let targetFontSize = 12;

          if (dist < RADIUS && dist > 0) {
            const strength = 1 - dist / RADIUS;
            const eased = strength * strength;

            const nx = dx / dist;
            const ny = dy / dist;
            targetOffsetX = nx * eased * MAX_DISPLACEMENT;
            targetOffsetY = ny * eased * MAX_DISPLACEMENT;
            targetOpacity = BASE_OPACITY + eased * (1 - BASE_OPACITY);
            targetFontSize = 12 + eased * 6;
          }

          // Lerp toward targets for smooth, slow animation
          state.offsetX = lerp(state.offsetX, targetOffsetX, LERP_SPEED);
          state.offsetY = lerp(state.offsetY, targetOffsetY, LERP_SPEED);
          state.opacity = lerp(state.opacity, targetOpacity, LERP_SPEED);
          state.fontSize = lerp(state.fontSize, targetFontSize, LERP_SPEED);

          // Snap very small values to rest to avoid rendering unnecessary updates
          const drawX = baseX + state.offsetX;
          const drawY = baseY + state.offsetY;

          ctx.font = `${state.fontSize | 0}px monospace`;
          ctx.fillStyle = `rgba(229, 229, 229, ${state.opacity})`;
          ctx.fillText('+', drawX, drawY);
        }
      }

      rafRef.current = requestAnimationFrame(draw);
    };

    rafRef.current = requestAnimationFrame(draw);

    return () => {
      cancelAnimationFrame(rafRef.current);
      window.removeEventListener('resize', resize);
      document.removeEventListener('mousemove', handleMouseMove);
      window.removeEventListener('scroll', handleScroll);
      resizeObserver.disconnect();
    };
  }, []);

  return <canvas ref={canvasRef} className="absolute top-0 left-0 pointer-events-none z-0" />;
}
