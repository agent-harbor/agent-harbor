/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import { useEffect, useRef } from 'react';
import { prepare, layout } from '@chenglou/pretext';
import { getDeltaFrames, scalePerFrameDecay, scalePerFrameLerp } from './matrixAnimation';

const FONT = '14px monospace';
const LINE_HEIGHT = 20;
const BASE_OPACITY = 0.08;

// Cross geometry (in grid cells)
const ARM_HALF_WIDTH = 3;
const ARM_LENGTH = 16;

// Bounce physics
const BOUNCE_IMPULSE = 4.5;
const BOUNCE_DAMPING = 0.96;
const RETURN_RATE = 0.82; // direct offset decay per frame — no spring, no overshoot
const CLICK_IMPULSE = 6.0;

// Click boost
const MAX_CLICK_STACK = 10;
const CLICK_BOOST_MULTIPLIER = 0.25;
const CLICK_DECAY_INTERVAL_MS = 500;

// Asymmetric lerp speeds
const LERP_EXPAND = 0.12;
const LERP_CONTRACT_CLICK = 0.03;
const LERP_CONTRACT_NORMAL = 0.08;

// Snap threshold — skip idle symbols
const SNAP_THRESHOLD = 0.01;

function measureSpacing(): number {
  const prepared = prepare('+', FONT);
  const { height } = layout(prepared, 9999, LINE_HEIGHT);
  return height > 0 ? LINE_HEIGHT : LINE_HEIGHT;
}

interface SymbolState {
  offsetX: number;
  offsetY: number;
  velocityX: number;
  velocityY: number;
  bounceEnergy: number;
  opacity: number;
  fontSize: number;
}

function lerp(current: number, target: number, speed: number): number {
  return current + (target - current) * speed;
}

interface CrossResult {
  inCross: boolean;
  strength: number;
  arm: 'h' | 'v';
  axialDist: number;
  lateralDist: number;
}

function crossDistance(
  dx: number,
  dy: number,
  armLength: number,
  armHalfWidth: number,
): CrossResult {
  const absDx = Math.abs(dx);
  const absDy = Math.abs(dy);

  // Check horizontal arm: |dy| <= armHalfWidth && |dx| <= armLength
  const inH = absDy <= armHalfWidth && absDx <= armLength;
  // Check vertical arm: |dx| <= armHalfWidth && |dy| <= armLength
  const inV = absDx <= armHalfWidth && absDy <= armLength;

  if (!inH && !inV) {
    return { inCross: false, strength: 0, arm: 'h', axialDist: 0, lateralDist: 0 };
  }

  // If in both arms (the center overlap), pick the one with higher strength
  let arm: 'h' | 'v';
  let axialDist: number;
  let lateralDist: number;

  if (inH && inV) {
    // Pick whichever arm gives a higher strength
    const sH = calcStrength(absDx, absDy, armLength, armHalfWidth);
    const sV = calcStrength(absDy, absDx, armLength, armHalfWidth);
    if (sH >= sV) {
      arm = 'h';
      axialDist = absDx;
      lateralDist = absDy;
    } else {
      arm = 'v';
      axialDist = absDy;
      lateralDist = absDx;
    }
  } else if (inH) {
    arm = 'h';
    axialDist = absDx;
    lateralDist = absDy;
  } else {
    arm = 'v';
    axialDist = absDy;
    lateralDist = absDx;
  }

  const strength = calcStrength(axialDist, lateralDist, armLength, armHalfWidth);

  return { inCross: true, strength, arm, axialDist, lateralDist };
}

function calcStrength(
  axial: number,
  lateral: number,
  armLength: number,
  armHalfWidth: number,
): number {
  const axialFalloff = 1 - axial / armLength;
  const lateralFalloff = 1 - lateral / armHalfWidth;
  return axialFalloff * axialFalloff * lateralFalloff;
}

export default function MatrixBackground() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const boundaryRef = useRef<HTMLElement | null>(null);
  const mouseRef = useRef({ x: -9999, y: -9999 });
  const prevMouseRef = useRef({ x: -9999, y: -9999 });
  const rafRef = useRef<number>(0);
  const statesRef = useRef<SymbolState[] | null>(null);
  const gridRef = useRef({ cols: 0, rows: 0, spacing: LINE_HEIGHT });
  const clickBoostRef = useRef(0);
  const clickDecayTimerRef = useRef(0);
  const clickPendingRef = useRef(false);
  const visibleRef = useRef(true);
  const lastFrameTimeRef = useRef<number | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const spacing = measureSpacing();
    gridRef.current.spacing = spacing;

    const resolveBoundary = () => {
      boundaryRef.current =
        document.querySelector<HTMLElement>('[data-matrix-boundary="end"]') ?? null;
    };

    const getCanvasHeight = () => {
      const boundary = boundaryRef.current;
      if (!boundary) {
        return Math.max(document.documentElement.scrollHeight, window.innerHeight);
      }

      const boundaryTop = boundary.getBoundingClientRect().top + window.scrollY;
      return Math.max(Math.ceil(boundaryTop), window.innerHeight);
    };

    const resize = () => {
      const dpr = window.devicePixelRatio || 1;
      const w = window.innerWidth;
      const h = getCanvasHeight();
      canvas.width = w * dpr;
      canvas.height = h * dpr;
      canvas.style.width = `${w}px`;
      canvas.style.height = `${h}px`;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

      const cols = Math.ceil(w / spacing) + 1;
      const rows = Math.ceil(h / spacing) + 1;
      gridRef.current.cols = cols;
      gridRef.current.rows = rows;

      const count = cols * rows;
      const prev = statesRef.current;
      const states = new Array<SymbolState>(count);
      for (let i = 0; i < count; i++) {
        states[i] =
          prev && i < prev.length
            ? prev[i]
            : {
                offsetX: 0,
                offsetY: 0,
                velocityX: 0,
                velocityY: 0,
                bounceEnergy: 0,
                opacity: BASE_OPACITY,
                fontSize: 12,
              };
      }
      statesRef.current = states;
    };

    resolveBoundary();
    resize();

    const resizeObserver = new ResizeObserver(resize);
    resizeObserver.observe(document.documentElement);
    if (boundaryRef.current) {
      resizeObserver.observe(boundaryRef.current);
    }
    window.addEventListener('resize', resize);

    let lastClientY = -9999;
    const handleMouseMove = (e: MouseEvent) => {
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

      if (mouseRef.current.y > canvas.height / (window.devicePixelRatio || 1)) {
        mouseRef.current.x = -9999;
        mouseRef.current.y = -9999;
        lastClientY = -9999;
      }
    };
    document.addEventListener('mousemove', handleMouseMove);

    const handleScroll = () => {
      mouseRef.current.y = lastClientY + window.scrollY;
    };
    window.addEventListener('scroll', handleScroll, { passive: true });

    const handleMouseDown = (e: MouseEvent) => {
      const target = e.target as Element | null;
      if (target?.closest?.('[data-no-matrix-hover]')) return;
      if (clickBoostRef.current < MAX_CLICK_STACK) {
        clickBoostRef.current++;
      }
      clickDecayTimerRef.current = 0;
      clickPendingRef.current = true;
    };
    document.addEventListener('mousedown', handleMouseDown);

    // Pause RAF loop when canvas is not visible
    const visibilityObserver = new IntersectionObserver(
      ([entry]) => {
        const wasVisible = visibleRef.current;
        visibleRef.current = entry.isIntersecting;
        // Restart the loop when becoming visible again
        if (!wasVisible && entry.isIntersecting) {
          rafRef.current = requestAnimationFrame(draw);
        }
      },
      { threshold: 0 },
    );
    visibilityObserver.observe(canvas);

    const draw = (timestamp: number) => {
      if (!visibleRef.current) return;
      const states = statesRef.current;
      if (!states) {
        lastFrameTimeRef.current = timestamp;
        rafRef.current = requestAnimationFrame(draw);
        return;
      }

      const lastFrameTime = lastFrameTimeRef.current;
      const deltaFrames = getDeltaFrames(
        lastFrameTime === null ? 1000 / 60 : timestamp - lastFrameTime,
      );
      lastFrameTimeRef.current = timestamp;

      const { cols, rows, spacing: sp } = gridRef.current;
      const { x: mx, y: my } = mouseRef.current;
      const { x: pmx, y: pmy } = prevMouseRef.current;
      const scrollY = window.scrollY;
      const viewTop = scrollY;
      const viewBottom = scrollY + window.innerHeight;
      const dpr = window.devicePixelRatio || 1;
      const canvasW = canvas.width / dpr;
      const canvasH = canvas.height / dpr;

      // Mouse velocity in grid cells
      const mouseDx = (mx - pmx) / sp / deltaFrames;
      const mouseDy = (my - pmy) / sp / deltaFrames;
      const mouseSpeed = Math.sqrt(mouseDx * mouseDx + mouseDy * mouseDy);
      const mouseMoving = mouseSpeed > 0.1 && mx > -9000 && pmx > -9000;

      // Update previous mouse position
      prevMouseRef.current.x = mx;
      prevMouseRef.current.y = my;

      // Click boost decay
      if (clickBoostRef.current > 0) {
        clickDecayTimerRef.current += deltaFrames * (1000 / 60);
        if (clickDecayTimerRef.current >= CLICK_DECAY_INTERVAL_MS) {
          clickDecayTimerRef.current = Math.max(
            0,
            clickDecayTimerRef.current - CLICK_DECAY_INTERVAL_MS,
          );
          clickBoostRef.current--;
        }
      }

      const clickMultiplier = 1 + clickBoostRef.current * CLICK_BOOST_MULTIPLIER;
      const hasClickBoost = clickBoostRef.current > 0;
      const clickJustFired = clickPendingRef.current;
      clickPendingRef.current = false;

      ctx.clearRect(0, 0, canvasW, canvasH);
      ctx.textAlign = 'center';
      ctx.textBaseline = 'middle';

      // Viewport culling with arm length margin
      const armPixels = ARM_LENGTH * sp;
      const rowStart = Math.max(0, Math.floor((viewTop - armPixels) / sp));
      const rowEnd = Math.min(rows, Math.ceil((viewBottom + armPixels) / sp) + 1);

      for (let r = rowStart; r < rowEnd; r++) {
        for (let c = 0; c < cols; c++) {
          const idx = r * cols + c;
          const state = states[idx];
          if (!state) continue;

          const baseX = c * sp;
          const baseY = r * sp;

          // Distance from mouse in grid cells
          const dxPx = baseX - mx;
          const dyPx = baseY - my;
          const dxCells = dxPx / sp;
          const dyCells = dyPx / sp;

          // Early exit: clearly outside both arms
          const absDxCells = Math.abs(dxCells);
          const absDyCells = Math.abs(dyCells);
          const outsideCross = absDxCells > ARM_LENGTH && absDyCells > ARM_LENGTH;

          let targetOpacity = BASE_OPACITY;
          let targetFontSize = 12;

          if (!outsideCross && mx > -9000) {
            const cross = crossDistance(dxCells, dyCells, ARM_LENGTH, ARM_HALF_WIDTH);

            if (cross.inCross) {
              const { strength, arm, lateralDist } = cross;

              targetOpacity = BASE_OPACITY + strength * (1 - BASE_OPACITY);
              targetFontSize = 12 + strength * 6;

              // Inject bounce impulse when mouse moves
              if (mouseMoving) {
                const impulse =
                  BOUNCE_IMPULSE * strength * Math.min(mouseSpeed, 8) * clickMultiplier;

                if (arm === 'h') {
                  // Horizontal arm: push along X axis (away from mouse)
                  const dirX = dxCells > 0 ? 1 : -1;
                  state.velocityX += dirX * impulse;
                  // Compression: edge symbols pushed inward toward arm center
                  const compressionFactor = lateralDist / ARM_HALF_WIDTH;
                  const inwardDir = dyCells > 0 ? -1 : 1;
                  state.velocityY += inwardDir * impulse * compressionFactor * 0.3;
                } else {
                  // Vertical arm: push along Y axis (away from mouse)
                  const dirY = dyCells > 0 ? 1 : -1;
                  state.velocityY += dirY * impulse;
                  // Compression: edge symbols pushed inward toward arm center
                  const compressionFactor = lateralDist / ARM_HALF_WIDTH;
                  const inwardDir = dxCells > 0 ? -1 : 1;
                  state.velocityX += inwardDir * impulse * compressionFactor * 0.3;
                }

                state.bounceEnergy = Math.min(state.bounceEnergy + strength * 0.5, 1);
              }

              // Click burst: radial push away from mouse (messy, organic shapes)
              if (clickJustFired) {
                const dist = Math.sqrt(dxCells * dxCells + dyCells * dyCells);
                if (dist > 0.01) {
                  const clickImpulse = CLICK_IMPULSE * strength * clickMultiplier;
                  state.velocityX += (dxCells / dist) * clickImpulse;
                  state.velocityY += (dyCells / dist) * clickImpulse;
                }
                state.bounceEnergy = Math.min(state.bounceEnergy + strength, 1);
              }
            }
          }

          // Damp velocity (no spring force — avoids overshoot)
          state.velocityX *= scalePerFrameDecay(BOUNCE_DAMPING, deltaFrames);
          state.velocityY *= scalePerFrameDecay(BOUNCE_DAMPING, deltaFrames);

          // Integrate position
          state.offsetX += state.velocityX;
          state.offsetY += state.velocityY;

          // Direct decay toward origin — smooth return, no oscillation
          state.offsetX *= scalePerFrameDecay(RETURN_RATE, deltaFrames);
          state.offsetY *= scalePerFrameDecay(RETURN_RATE, deltaFrames);

          // Decay bounce energy
          state.bounceEnergy *= scalePerFrameDecay(0.95, deltaFrames);

          // Snap to rest when below threshold
          if (
            Math.abs(state.velocityX) < SNAP_THRESHOLD &&
            Math.abs(state.velocityY) < SNAP_THRESHOLD &&
            Math.abs(state.offsetX) < SNAP_THRESHOLD &&
            Math.abs(state.offsetY) < SNAP_THRESHOLD
          ) {
            state.velocityX = 0;
            state.velocityY = 0;
            state.offsetX = 0;
            state.offsetY = 0;
            state.bounceEnergy = 0;
          }

          // Asymmetric lerp for opacity/fontSize based on click boost
          const isExpanding = targetOpacity > state.opacity;
          let lerpSpeed: number;
          if (isExpanding) {
            lerpSpeed = scalePerFrameLerp(LERP_EXPAND, deltaFrames);
          } else if (hasClickBoost) {
            lerpSpeed = scalePerFrameLerp(LERP_CONTRACT_CLICK, deltaFrames);
          } else {
            lerpSpeed = scalePerFrameLerp(LERP_CONTRACT_NORMAL, deltaFrames);
          }

          state.opacity = lerp(state.opacity, targetOpacity, lerpSpeed);
          state.fontSize = lerp(state.fontSize, targetFontSize, lerpSpeed);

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
      lastFrameTimeRef.current = null;
      window.removeEventListener('resize', resize);
      document.removeEventListener('mousemove', handleMouseMove);
      document.removeEventListener('mousedown', handleMouseDown);
      window.removeEventListener('scroll', handleScroll);
      resizeObserver.disconnect();
      visibilityObserver.disconnect();
    };
  }, []);

  return <canvas ref={canvasRef} className="absolute top-0 left-0 pointer-events-none z-0" />;
}
