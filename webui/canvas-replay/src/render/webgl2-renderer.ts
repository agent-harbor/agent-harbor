/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * 4-Pass Instanced WebGL2 Multi-LOD Renderer (`specs/Infinite-Canvas-Session-Replay.md`
 * §2 ICSR-AREQ4/5, §5.4) with clean automatic fallback to `Canvas2DRenderer`:
 *
 *   Pass 1 — Background dot-grid, milestone/host cluster halos, radial time
 *            rings, and hierarchy cubic Bézier spawn edges (with pop-in pulse)
 *   Pass 2 — Far LOD constellation heat-tiles (`w_px < 60 px` with ±8% hysteresis)
 *            driven by real 250 ms PTY byte-throughput buckets
 *   Pass 3 — Medium LOD mini-terminal syntax rasters (`60–240 px`) uploaded
 *            incrementally into a dynamic 2D atlas + live activity pulse +
 *            semantic status rim (cobalt / amber / crimson→emerald / rose / slate)
 *   Pass 4 — Close LOD full crisp HiDPI monospace glyph grid (`>= 240 px`) with
 *            24-bit TrueColor ANSI colors, SGR attributes, active cursor, and
 *            header chrome (`session · host · role · milestone · status badge`)
 */

import {
  AHCF_GRAPHEME_INDEX_MASK,
  AHCF_GRAPHEME_POOL_BIT,
  CELL_ATTR_CONTINUATION,
  CELL_ATTR_DIM,
  CELL_ATTR_INVERSE,
  CELL_ATTR_UNDERLINE,
  rgb565ToRgb,
  unpackRgba,
  type MedLodRaster,
  type TerminalCellGrid,
} from '../codec/ahcf';
import { PANE_HEADER_HEIGHT, type WorldRect } from '../engine/camera';
import type { ClusterHalo, SpawnEdge, TimeRingContour } from '../layout/types';
import {
  Canvas2DRenderer,
  DEFAULT_CANVAS_THEME,
  type Canvas2DRendererTheme,
  type RenderPaneItem,
  type RendererBackend,
  type SceneRenderFrame,
  type SceneRenderer,
} from './canvas2d-renderer';
import {
  GLYPH_STYLE_BOLD,
  GLYPH_STYLE_NORMAL,
  GlyphAtlas,
  cellAttrsToGlyphStyle,
  type GlyphAtlasOptions,
  type GlyphStyleMask,
} from './glyph-atlas';
import { parseHexColorRgba, resolveStatusRimRgba } from './lod';

// ---------------------------------------------------------------------------
// GLSL ES 3.00 Shaders (4-Pass Instanced Pipeline)
// ---------------------------------------------------------------------------

const BACKDROP_VERT = `#version 300 es
precision highp float;
out vec2 v_uv;
void main() {
  // Fullscreen triangle covering clip space [-1, 1] without a vertex buffer.
  vec2 pos = vec2(
    (gl_VertexID == 1) ? 3.0 : -1.0,
    (gl_VertexID == 2) ? 3.0 : -1.0
  );
  v_uv = pos * 0.5 + 0.5;
  gl_Position = vec4(pos, 0.0, 1.0);
}
`;

const BACKDROP_FRAG = `#version 300 es
precision highp float;
in vec2 v_uv;
uniform vec3 u_camera;    // (cx, cy, zoom)
uniform vec2 u_viewport;  // (width, height) in logical px
uniform vec4 u_bgColor;
uniform vec4 u_dotColor;
out vec4 outColor;

void main() {
  // Convert fragment UV (bottom-left origin) to top-left screen coords.
  vec2 screenPos = vec2(v_uv.x * u_viewport.x, (1.0 - v_uv.y) * u_viewport.y);
  vec2 worldPos = (screenPos - u_viewport * 0.5) / u_camera.z + u_camera.xy;

  // Choose power-of-two world spacing so dots stay calm across zoom [0.05, 4.0].
  float targetPx = 48.0;
  float rawStep = targetPx / max(u_camera.z, 0.001);
  float exp2Step = pow(2.0, floor(log2(max(rawStep, 1.0)) + 0.5));
  float worldStep = max(32.0, exp2Step);

  vec2 gridCell = abs(fract(worldPos / worldStep + 0.5) - 0.5) * worldStep * u_camera.z;
  float distPx = length(gridCell);
  float dotMask = 1.0 - smoothstep(0.9, 1.65, distPx);

  vec3 color = mix(u_bgColor.rgb, u_dotColor.rgb, dotMask * u_dotColor.a);
  outColor = vec4(color, 1.0);
}
`;

/**
 * Pass 1 & 4a: Instanced SDF Rounded Rects & Concentric Circle Rings.
 * Used for milestone/host cluster halos, timeline spiral rings, and Close-LOD pane frames.
 */
const SDF_SHAPE_VERT = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_unitPos;       // [0, 1] quad corner
layout(location = 1) in vec4 a_rect;          // (x, y, w, h) world units
layout(location = 2) in vec4 a_fillColor;     // rgba
layout(location = 3) in vec4 a_borderColor;   // rgba
layout(location = 4) in vec4 a_params;        // (radius, borderWidth, mode: 0=rect 1=ring 2=paneFrame, headerH)

uniform vec3 u_camera;
uniform vec2 u_viewport;

out vec2 v_localPos;
out vec2 v_size;
out vec4 v_fillColor;
out vec4 v_borderColor;
out vec4 v_params;

void main() {
  vec2 worldPos = a_rect.xy + a_unitPos * a_rect.zw;
  vec2 screenPos = (worldPos - u_camera.xy) * u_camera.z + u_viewport * 0.5;
  vec2 ndc = vec2(
    (screenPos.x / u_viewport.x) * 2.0 - 1.0,
    1.0 - (screenPos.y / u_viewport.y) * 2.0
  );
  gl_Position = vec4(ndc, 0.0, 1.0);
  v_localPos = a_unitPos * a_rect.zw;
  v_size = a_rect.zw;
  v_fillColor = a_fillColor;
  v_borderColor = a_borderColor;
  v_params = a_params;
}
`;

const SDF_SHAPE_FRAG = `#version 300 es
precision highp float;

in vec2 v_localPos;
in vec2 v_size;
in vec4 v_fillColor;
in vec4 v_borderColor;
in vec4 v_params;

uniform vec4 u_headerBgColor;
out vec4 outColor;

float sdRoundedBox(vec2 p, vec2 halfSize, float radius) {
  float r = min(radius, min(halfSize.x, halfSize.y));
  vec2 q = abs(p) - halfSize + vec2(r);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
  vec2 halfSize = v_size * 0.5;
  vec2 p = v_localPos - halfSize;
  float radius = v_params.x;
  float borderW = v_params.y;
  float mode = v_params.z;
  float headerH = v_params.w;

  if (mode > 0.5 && mode < 1.5) {
    // Mode 1: Radial time-ring contour
    float ringRadius = min(halfSize.x, halfSize.y) - borderW;
    float d = abs(length(p) - ringRadius) - borderW * 0.5;
    float aa = max(fwidth(d), 0.5);
    float alpha = (1.0 - smoothstep(-aa, aa, d)) * v_borderColor.a;
    if (alpha <= 0.001) discard;
    outColor = vec4(v_borderColor.rgb, alpha);
    return;
  }

  float dist = sdRoundedBox(p, halfSize, radius);
  float aa = max(fwidth(dist), 0.5);
  float outerMask = 1.0 - smoothstep(-aa, aa, dist);
  if (outerMask <= 0.001) discard;

  vec4 bodyFill = v_fillColor;
  if (mode > 1.5 && v_localPos.y <= headerH) {
    // Mode 2: Close-LOD pane frame with crisp header chrome strip & status dot
    bodyFill = vec4(u_headerBgColor.rgb, v_fillColor.a);
    float dotDist = length(v_localPos - vec2(14.0, headerH * 0.5)) - 4.8;
    float dotMask = 1.0 - smoothstep(-0.75, 0.75, dotDist);
    bodyFill.rgb = mix(bodyFill.rgb, v_borderColor.rgb, dotMask);
  }

  float innerDist = dist + borderW;
  float borderMask = clamp(outerMask - (1.0 - smoothstep(-aa, aa, innerDist)), 0.0, 1.0);

  vec3 rgb = mix(bodyFill.rgb, v_borderColor.rgb, borderMask);
  float alpha = mix(bodyFill.a, v_borderColor.a, borderMask) * outerMask;
  if (alpha <= 0.001) discard;
  outColor = vec4(rgb, alpha);
}
`;

/**
 * Pass 1c: Instanced Tessellated Cubic Bézier Spawn Edges with animated pulse.
 */
const BEZIER_SEGMENTS = 24;

const BEZIER_EDGE_VERT = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_segCoord;   // x = t in [0, 1], y = side in {-1, +1}
layout(location = 1) in vec4 a_p0p1;       // (p0.x, p0.y, p1.x, p1.y)
layout(location = 2) in vec4 a_p2p3;       // (p2.x, p2.y, p3.x, p3.y)
layout(location = 3) in vec4 a_color;      // base rgba
layout(location = 4) in vec4 a_edgeParams; // (halfWidthWorld, pulsePos [-1 if off], pulseIntensity, 0)

uniform vec3 u_camera;
uniform vec2 u_viewport;

out float v_t;
out float v_side;
out vec4 v_color;
out vec2 v_pulse;

vec2 evalCubic(vec2 p0, vec2 p1, vec2 p2, vec2 p3, float t) {
  float u = 1.0 - t;
  return u * u * u * p0
       + 3.0 * u * u * t * p1
       + 3.0 * u * t * t * p2
       + t * t * t * p3;
}

vec2 evalCubicDeriv(vec2 p0, vec2 p1, vec2 p2, vec2 p3, float t) {
  float u = 1.0 - t;
  return 3.0 * u * u * (p1 - p0)
       + 6.0 * u * t * (p2 - p1)
       + 3.0 * t * t * (p3 - p2);
}

void main() {
  vec2 p0 = a_p0p1.xy;
  vec2 p1 = a_p0p1.zw;
  vec2 p2 = a_p2p3.xy;
  vec2 p3 = a_p2p3.zw;

  float t = a_segCoord.x;
  float side = a_segCoord.y;

  vec2 center = evalCubic(p0, p1, p2, p3, t);
  vec2 deriv = evalCubicDeriv(p0, p1, p2, p3, t);
  float dLen = length(deriv);
  vec2 tangent = dLen > 1e-4 ? (deriv / dLen) : vec2(0.0, 1.0);
  vec2 normal = vec2(-tangent.y, tangent.x);

  vec2 worldPos = center + normal * side * a_edgeParams.x;
  vec2 screenPos = (worldPos - u_camera.xy) * u_camera.z + u_viewport * 0.5;
  vec2 ndc = vec2(
    (screenPos.x / u_viewport.x) * 2.0 - 1.0,
    1.0 - (screenPos.y / u_viewport.y) * 2.0
  );
  gl_Position = vec4(ndc, 0.0, 1.0);
  v_t = t;
  v_side = side;
  v_color = a_color;
  v_pulse = a_edgeParams.yz;
}
`;

const BEZIER_EDGE_FRAG = `#version 300 es
precision highp float;

in float v_t;
in float v_side;
in vec4 v_color;
in vec2 v_pulse;
out vec4 outColor;

void main() {
  float edgeAA = 1.0 - smoothstep(0.55, 1.0, abs(v_side));
  vec3 rgb = v_color.rgb;
  float alpha = v_color.a * edgeAA;

  if (v_pulse.x >= 0.0) {
    float dist = abs(v_t - v_pulse.x);
    float glow = exp(-dist * dist * 90.0) * v_pulse.y;
    rgb = mix(rgb, vec3(0.22, 0.74, 0.97), clamp(glow, 0.0, 1.0));
    alpha = clamp(alpha + glow * 0.65 * edgeAA, 0.0, 1.0);
  }

  if (alpha <= 0.001) discard;
  outColor = vec4(rgb, alpha);
}
`;

/**
 * Pass 2: Far LOD Constellation Heat Tiles (`w_px < 60 px` with ±8% hysteresis).
 */
const FAR_TILE_VERT = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_unitPos;
layout(location = 1) in vec4 a_rect;        // (x, y, w, h)
layout(location = 2) in vec4 a_rimColor;    // (r, g, b, lifecycleAlpha)
layout(location = 3) in vec4 a_heatParams;  // (normalizedHeat, pulsePhase, cornerRadius, borderWidthWorld)

uniform vec3 u_camera;
uniform vec2 u_viewport;

out vec2 v_localPos;
out vec2 v_size;
out vec4 v_rimColor;
out vec4 v_heatParams;

void main() {
  vec2 worldPos = a_rect.xy + a_unitPos * a_rect.zw;
  vec2 screenPos = (worldPos - u_camera.xy) * u_camera.z + u_viewport * 0.5;
  vec2 ndc = vec2(
    (screenPos.x / u_viewport.x) * 2.0 - 1.0,
    1.0 - (screenPos.y / u_viewport.y) * 2.0
  );
  gl_Position = vec4(ndc, 0.0, 1.0);
  v_localPos = a_unitPos * a_rect.zw;
  v_size = a_rect.zw;
  v_rimColor = a_rimColor;
  v_heatParams = a_heatParams;
}
`;

const FAR_TILE_FRAG = `#version 300 es
precision highp float;

in vec2 v_localPos;
in vec2 v_size;
in vec4 v_rimColor;
in vec4 v_heatParams;

uniform vec4 u_paneBgColor;
uniform float u_videoTimeS;
out vec4 outColor;

float sdRoundedBox(vec2 p, vec2 halfSize, float radius) {
  float r = min(radius, min(halfSize.x, halfSize.y));
  vec2 q = abs(p) - halfSize + vec2(r);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
  vec2 halfSize = v_size * 0.5;
  vec2 p = v_localPos - halfSize;
  float heat = clamp(v_heatParams.x, 0.0, 1.0);
  float pulsePhase = v_heatParams.y;
  float cornerR = v_heatParams.z;
  float borderW = v_heatParams.w;

  float dist = sdRoundedBox(p, halfSize, cornerR);
  float aa = max(fwidth(dist), 0.5);
  float outerMask = 1.0 - smoothstep(-aa, aa, dist);
  if (outerMask <= 0.001) discard;

  float pulse = 0.85 + 0.15 * sin(u_videoTimeS * (2.0 + heat * 6.0) + pulsePhase);
  float glowStrength = clamp(0.18 + heat * pulse * 0.68, 0.0, 0.92);

  // Subtle radial core luminance boost proportional to byte throughput.
  vec2 normPos = p / max(halfSize, vec2(1.0));
  float radial = 1.0 - clamp(dot(normPos, normPos) * 0.45, 0.0, 0.45);
  vec3 fillRgb = mix(u_paneBgColor.rgb, v_rimColor.rgb, glowStrength * radial);

  float innerDist = dist + borderW;
  float borderMask = clamp(outerMask - (1.0 - smoothstep(-aa, aa, innerDist)), 0.0, 1.0);
  vec3 rgb = mix(fillRgb, v_rimColor.rgb, borderMask);

  outColor = vec4(rgb, v_rimColor.a * outerMask);
}
`;

/**
 * Pass 3: Medium LOD Mini-Terminal Syntax Rasters (`60–240 px` with ±8% hysteresis).
 */
const MEDIUM_PANE_VERT = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_unitPos;
layout(location = 1) in vec4 a_rect;      // (x, y, w, h)
layout(location = 2) in vec4 a_rimColor;  // (r, g, b, lifecycleAlpha)
layout(location = 3) in vec4 a_uvRect;    // (u0, v0, u1, v1) in med-LOD raster atlas
layout(location = 4) in vec4 a_meta;      // (normalizedHeat, headerH, borderW, recoveryProgress)
layout(location = 5) in vec4 a_flags;     // (isAntiHalting, rasterRows, pulsePhase, hasRaster)

uniform vec3 u_camera;
uniform vec2 u_viewport;

out vec2 v_localPos;
out vec2 v_size;
out vec4 v_rimColor;
out vec4 v_uvRect;
out vec4 v_meta;
out vec4 v_flags;

void main() {
  vec2 worldPos = a_rect.xy + a_unitPos * a_rect.zw;
  vec2 screenPos = (worldPos - u_camera.xy) * u_camera.z + u_viewport * 0.5;
  vec2 ndc = vec2(
    (screenPos.x / u_viewport.x) * 2.0 - 1.0,
    1.0 - (screenPos.y / u_viewport.y) * 2.0
  );
  gl_Position = vec4(ndc, 0.0, 1.0);
  v_localPos = a_unitPos * a_rect.zw;
  v_size = a_rect.zw;
  v_rimColor = a_rimColor;
  v_uvRect = a_uvRect;
  v_meta = a_meta;
  v_flags = a_flags;
}
`;

const MEDIUM_PANE_FRAG = `#version 300 es
precision highp float;

in vec2 v_localPos;
in vec2 v_size;
in vec4 v_rimColor;
in vec4 v_uvRect;
in vec4 v_meta;
in vec4 v_flags;

uniform sampler2D u_rasterAtlas;
uniform vec4 u_paneBgColor;
uniform vec4 u_headerBgColor;
uniform float u_videoTimeS;
out vec4 outColor;

float sdRoundedBox(vec2 p, vec2 halfSize, float radius) {
  float r = min(radius, min(halfSize.x, halfSize.y));
  vec2 q = abs(p) - halfSize + vec2(r);
  return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

void main() {
  vec2 halfSize = v_size * 0.5;
  vec2 p = v_localPos - halfSize;
  float heat = v_meta.x;
  float headerH = v_meta.y;
  float borderW = v_meta.z;
  float recoveryProg = v_meta.w;
  float isAntiHalting = v_flags.x;
  float rasterRows = max(1.0, v_flags.y);
  float pulsePhase = v_flags.z;
  float hasRaster = v_flags.w;

  float dist = sdRoundedBox(p, halfSize, 8.0);
  float aa = max(fwidth(dist), 0.5);
  float outerMask = 1.0 - smoothstep(-aa, aa, dist);
  if (outerMask <= 0.001) discard;

  vec3 rimRgb = v_rimColor.rgb;
  if (isAntiHalting > 0.5) {
    // Animated crimson (#EF4444) -> emerald (#10B981) gradient along perimeter.
    float sweep = clamp(recoveryProg + 0.18 * sin(u_videoTimeS * 5.0 + v_localPos.x * 0.01), 0.0, 1.0);
    rimRgb = mix(vec3(0.937, 0.267, 0.267), vec3(0.063, 0.725, 0.506), sweep);
  }

  vec3 bodyRgb = u_paneBgColor.rgb;
  if (v_localPos.y <= headerH) {
    bodyRgb = u_headerBgColor.rgb;
    // Live PTY activity pulse strip on header right.
    float stripX0 = v_size.x - 64.0;
    float stripX1 = v_size.x - 12.0;
    if (v_localPos.x >= stripX0 && v_localPos.x <= stripX1 &&
        v_localPos.y >= 8.0 && v_localPos.y <= headerH - 8.0) {
      float pulseAlpha = 0.35 + 0.55 * heat * (0.5 + 0.5 * sin(u_videoTimeS * 5.0 + pulsePhase));
      bodyRgb = mix(bodyRgb, rimRgb, clamp(pulseAlpha, 0.0, 1.0));
    }
  } else if (hasRaster > 0.5) {
    float pad = 8.0;
    vec2 bodyMin = vec2(pad, headerH + pad);
    vec2 bodySize = max(vec2(1.0), v_size - vec2(pad * 2.0, headerH + pad * 2.0));
    vec2 bodyUv = (v_localPos - bodyMin) / bodySize;
    if (bodyUv.x >= 0.0 && bodyUv.x <= 1.0 && bodyUv.y >= 0.0 && bodyUv.y <= 1.0) {
      vec2 atlasUv = mix(v_uvRect.xy, v_uvRect.zw, bodyUv);
      vec4 sampleVal = texture(u_rasterAtlas, atlasUv);
      // Shape each row into a crisp syntax line bar (60% vertical bar height).
      float rowFrac = fract(bodyUv.y * rasterRows);
      float barMask = step(0.18, rowFrac) * step(rowFrac, 0.82);
      float cov = sampleVal.a * barMask;
      bodyRgb = mix(bodyRgb, sampleVal.rgb, clamp(cov, 0.0, 1.0));
    }
  }

  float innerDist = dist + borderW;
  float borderMask = clamp(outerMask - (1.0 - smoothstep(-aa, aa, innerDist)), 0.0, 1.0);
  vec3 rgb = mix(bodyRgb, rimRgb, borderMask);
  outColor = vec4(rgb, v_rimColor.a * outerMask);
}
`;

/**
 * Pass 4b: Instanced Solid Quads (cell backgrounds, underlines, cursors, progress bars).
 */
const SOLID_QUAD_VERT = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_unitPos;
layout(location = 1) in vec4 a_rect;   // (x, y, w, h) world units
layout(location = 2) in vec4 a_color;  // rgba

uniform vec3 u_camera;
uniform vec2 u_viewport;
out vec4 v_color;

void main() {
  vec2 worldPos = a_rect.xy + a_unitPos * a_rect.zw;
  vec2 screenPos = (worldPos - u_camera.xy) * u_camera.z + u_viewport * 0.5;
  vec2 ndc = vec2(
    (screenPos.x / u_viewport.x) * 2.0 - 1.0,
    1.0 - (screenPos.y / u_viewport.y) * 2.0
  );
  gl_Position = vec4(ndc, 0.0, 1.0);
  v_color = a_color;
}
`;

const SOLID_QUAD_FRAG = `#version 300 es
precision highp float;
in vec4 v_color;
out vec4 outColor;
void main() {
  outColor = v_color;
}
`;

/**
 * Pass 4c: Instanced HiDPI Monospace Glyphs sampling the GlyphAtlas texture.
 */
const GLYPH_VERT = `#version 300 es
precision highp float;

layout(location = 0) in vec2 a_unitPos;
layout(location = 1) in vec4 a_rect;    // (x, y, w, h) world units
layout(location = 2) in vec4 a_uvRect;  // (u0, v0, u1, v1)
layout(location = 3) in vec4 a_color;   // rgba

uniform vec3 u_camera;
uniform vec2 u_viewport;

out vec2 v_uv;
out vec4 v_color;

void main() {
  vec2 worldPos = a_rect.xy + a_unitPos * a_rect.zw;
  vec2 screenPos = (worldPos - u_camera.xy) * u_camera.z + u_viewport * 0.5;
  vec2 ndc = vec2(
    (screenPos.x / u_viewport.x) * 2.0 - 1.0,
    1.0 - (screenPos.y / u_viewport.y) * 2.0
  );
  gl_Position = vec4(ndc, 0.0, 1.0);
  v_uv = mix(a_uvRect.xy, a_uvRect.zw, a_unitPos);
  v_color = a_color;
}
`;

const GLYPH_FRAG = `#version 300 es
precision highp float;

in vec2 v_uv;
in vec4 v_color;
uniform sampler2D u_glyphAtlas;
out vec4 outColor;

void main() {
  float coverage = texture(u_glyphAtlas, v_uv).a;
  float alpha = coverage * v_color.a;
  if (alpha <= 0.01) discard;
  outColor = vec4(v_color.rgb, alpha);
}
`;

export const WEBGL2_SHADERS = {
  backdrop: { vert: BACKDROP_VERT, frag: BACKDROP_FRAG },
  sdfShape: { vert: SDF_SHAPE_VERT, frag: SDF_SHAPE_FRAG },
  bezierEdge: { vert: BEZIER_EDGE_VERT, frag: BEZIER_EDGE_FRAG },
  farTile: { vert: FAR_TILE_VERT, frag: FAR_TILE_FRAG },
  mediumPane: { vert: MEDIUM_PANE_VERT, frag: MEDIUM_PANE_FRAG },
  solidQuad: { vert: SOLID_QUAD_VERT, frag: SOLID_QUAD_FRAG },
  glyph: { vert: GLYPH_VERT, frag: GLYPH_FRAG },
} as const;

// ---------------------------------------------------------------------------
// Growable Typed Instance Buffer (Zero Per-Frame GC Churn)
// ---------------------------------------------------------------------------

class DynamicFloatBuffer {
  data: Float32Array;
  private length = 0;

  constructor(initialFloats = 1024) {
    this.data = new Float32Array(Math.max(64, initialFloats));
  }

  clear(): void {
    this.length = 0;
  }

  get floatCount(): number {
    return this.length;
  }

  ensureAdditional(count: number): void {
    const needed = this.length + count;
    if (needed <= this.data.length) return;
    let nextCap = this.data.length * 2;
    while (nextCap < needed) nextCap *= 2;
    const grown = new Float32Array(nextCap);
    grown.set(this.data.subarray(0, this.length));
    this.data = grown;
  }

  push4(a: number, b: number, c: number, d: number): void {
    this.ensureAdditional(4);
    const i = this.length;
    this.data[i] = a;
    this.data[i + 1] = b;
    this.data[i + 2] = c;
    this.data[i + 3] = d;
    this.length = i + 4;
  }

  push8(
    a: number,
    b: number,
    c: number,
    d: number,
    e: number,
    f: number,
    g: number,
    h: number,
  ): void {
    this.ensureAdditional(8);
    const i = this.length;
    this.data[i] = a;
    this.data[i + 1] = b;
    this.data[i + 2] = c;
    this.data[i + 3] = d;
    this.data[i + 4] = e;
    this.data[i + 5] = f;
    this.data[i + 6] = g;
    this.data[i + 7] = h;
    this.length = i + 8;
  }

  push12(
    f0: number,
    f1: number,
    f2: number,
    f3: number,
    f4: number,
    f5: number,
    f6: number,
    f7: number,
    f8: number,
    f9: number,
    f10: number,
    f11: number,
  ): void {
    this.ensureAdditional(12);
    const i = this.length;
    this.data[i] = f0;
    this.data[i + 1] = f1;
    this.data[i + 2] = f2;
    this.data[i + 3] = f3;
    this.data[i + 4] = f4;
    this.data[i + 5] = f5;
    this.data[i + 6] = f6;
    this.data[i + 7] = f7;
    this.data[i + 8] = f8;
    this.data[i + 9] = f9;
    this.data[i + 10] = f10;
    this.data[i + 11] = f11;
    this.length = i + 12;
  }

  push16(
    f0: number,
    f1: number,
    f2: number,
    f3: number,
    f4: number,
    f5: number,
    f6: number,
    f7: number,
    f8: number,
    f9: number,
    f10: number,
    f11: number,
    f12: number,
    f13: number,
    f14: number,
    f15: number,
  ): void {
    this.ensureAdditional(16);
    const i = this.length;
    this.data[i] = f0;
    this.data[i + 1] = f1;
    this.data[i + 2] = f2;
    this.data[i + 3] = f3;
    this.data[i + 4] = f4;
    this.data[i + 5] = f5;
    this.data[i + 6] = f6;
    this.data[i + 7] = f7;
    this.data[i + 8] = f8;
    this.data[i + 9] = f9;
    this.data[i + 10] = f10;
    this.data[i + 11] = f11;
    this.data[i + 12] = f12;
    this.data[i + 13] = f13;
    this.data[i + 14] = f14;
    this.data[i + 15] = f15;
    this.length = i + 16;
  }

  push20(
    f0: number,
    f1: number,
    f2: number,
    f3: number,
    f4: number,
    f5: number,
    f6: number,
    f7: number,
    f8: number,
    f9: number,
    f10: number,
    f11: number,
    f12: number,
    f13: number,
    f14: number,
    f15: number,
    f16: number,
    f17: number,
    f18: number,
    f19: number,
  ): void {
    this.ensureAdditional(20);
    const i = this.length;
    this.data[i] = f0;
    this.data[i + 1] = f1;
    this.data[i + 2] = f2;
    this.data[i + 3] = f3;
    this.data[i + 4] = f4;
    this.data[i + 5] = f5;
    this.data[i + 6] = f6;
    this.data[i + 7] = f7;
    this.data[i + 8] = f8;
    this.data[i + 9] = f9;
    this.data[i + 10] = f10;
    this.data[i + 11] = f11;
    this.data[i + 12] = f12;
    this.data[i + 13] = f13;
    this.data[i + 14] = f14;
    this.data[i + 15] = f15;
    this.data[i + 16] = f16;
    this.data[i + 17] = f17;
    this.data[i + 18] = f18;
    this.data[i + 19] = f19;
    this.length = i + 20;
  }

  subarray(): Float32Array {
    return this.data.subarray(0, this.length);
  }
}

// ---------------------------------------------------------------------------
// Medium-LOD Dynamic Raster Atlas (2048×2048 RGBA8 -> 32×42 = 1344 slots)
// ---------------------------------------------------------------------------

const MED_ATLAS_SIZE = 2048;
const MED_SLOT_W = 64;
const MED_SLOT_H = 48;
const MED_ATLAS_COLS = Math.floor(MED_ATLAS_SIZE / MED_SLOT_W); // 32
const MED_ATLAS_ROWS = Math.floor(MED_ATLAS_SIZE / MED_SLOT_H); // 42
const MED_ATLAS_MAX_SLOTS = MED_ATLAS_COLS * MED_ATLAS_ROWS; // 1344

interface MedRasterSlotEntry {
  slotIndex: number;
  lastRaster: MedLodRaster | null;
  cols: number;
  rows: number;
}

class MediumLodRasterAtlas {
  private readonly slots = new Map<string, MedRasterSlotEntry>();
  private readonly freeSlots: number[] = [];
  private readonly scratchRgba = new Uint8Array(MED_SLOT_W * MED_SLOT_H * 4);

  constructor() {
    for (let i = MED_ATLAS_MAX_SLOTS - 1; i >= 0; i--) {
      this.freeSlots.push(i);
    }
  }

  /**
   * Ensure `raster` for `sessionId` is resident in the WebGL2 2D texture atlas.
   * Only invokes `gl.texSubImage2D` when the raster reference changed!
   */
  uploadIfDirty(
    gl: WebGL2RenderingContext,
    texture: WebGLTexture,
    sessionId: string,
    raster: MedLodRaster,
  ): { u0: number; v0: number; u1: number; v1: number; uploaded: boolean } {
    let entry = this.slots.get(sessionId);
    let uploaded = false;

    if (!entry) {
      let slotIndex: number;
      if (this.freeSlots.length > 0) {
        slotIndex = this.freeSlots.pop()!;
      } else {
        const oldest = this.slots.entries().next().value!;
        this.slots.delete(oldest[0]);
        slotIndex = oldest[1].slotIndex;
      }
      entry = { slotIndex, lastRaster: null, cols: 0, rows: 0 };
      this.slots.set(sessionId, entry);
    } else {
      // Promote in LRU Map order.
      this.slots.delete(sessionId);
      this.slots.set(sessionId, entry);
    }

    const col = entry.slotIndex % MED_ATLAS_COLS;
    const row = Math.floor(entry.slotIndex / MED_ATLAS_COLS);
    const sx = col * MED_SLOT_W;
    const sy = row * MED_SLOT_H;

    const uploadW = Math.min(MED_SLOT_W, Math.max(1, raster.cols));
    const uploadH = Math.min(MED_SLOT_H, Math.max(1, raster.rows));

    if (entry.lastRaster !== raster) {
      const dst = this.scratchRgba;
      const byteLen = uploadW * uploadH * 4;
      dst.fill(0, 0, byteLen);

      for (let r = 0; r < uploadH; r++) {
        const srcRow = Math.floor((r * raster.rows) / uploadH) * raster.cols;
        const dstRow = r * uploadW;
        for (let c = 0; c < uploadW; c++) {
          const srcCol = Math.floor((c * raster.cols) / uploadW);
          const idx = srcRow + srcCol;
          const cov = raster.coverage[idx] ?? 0;
          if (cov === 0) continue;
          const [red, grn, blu] = rgb565ToRgb(raster.rgb565[idx] ?? 0);
          const out = (dstRow + c) * 4;
          dst[out] = red;
          dst[out + 1] = grn;
          dst[out + 2] = blu;
          dst[out + 3] = Math.min(255, Math.round((0.35 + (cov / 15) * 0.65) * 255));
        }
      }

      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.texSubImage2D(
        gl.TEXTURE_2D,
        0,
        sx,
        sy,
        uploadW,
        uploadH,
        gl.RGBA,
        gl.UNSIGNED_BYTE,
        dst.subarray(0, byteLen),
      );

      entry.lastRaster = raster;
      entry.cols = uploadW;
      entry.rows = uploadH;
      uploaded = true;
    }

    return {
      u0: sx / MED_ATLAS_SIZE,
      v0: sy / MED_ATLAS_SIZE,
      u1: (sx + entry.cols) / MED_ATLAS_SIZE,
      v1: (sy + entry.rows) / MED_ATLAS_SIZE,
      uploaded,
    };
  }

  clear(): void {
    this.slots.clear();
  }
}

// ---------------------------------------------------------------------------
// Public Types & Helper Functions
// ---------------------------------------------------------------------------

export interface WebGL2RendererOptions {
  theme?: Partial<Canvas2DRendererTheme>;
  glyphAtlas?: GlyphAtlas;
  glyphAtlasOptions?: GlyphAtlasOptions;
  /** Preserve drawing buffer for deterministic readPixels/screenshot export (default: true). */
  preserveDrawingBuffer?: boolean;
}

export interface WebGL2RenderStats {
  readonly backend: 'webgl2';
  readonly drawCalls: number;
  readonly farPanes: number;
  readonly mediumPanes: number;
  readonly closePanes: number;
  readonly clusterCount: number;
  readonly edgeCount: number;
  readonly timeRingCount: number;
  readonly glyphInstances: number;
  readonly solidQuadInstances: number;
  readonly rasterUploads: number;
  readonly atlasUploads: number;
}

export interface CreateSceneRendererOptions extends WebGL2RendererOptions {
  /** Force Canvas2D even if WebGL2 is available. */
  preferCanvas2D?: boolean;
  /** Optional callback invoked when WebGL2 initialization fails and falls back to Canvas2D. */
  onFallback?: (reason: unknown) => void;
}

function hashSessionPhase(sessionId: string): number {
  let h = 2166136261 >>> 0;
  for (let i = 0; i < sessionId.length; i++) {
    h = Math.imul(h ^ sessionId.charCodeAt(i), 16777619) >>> 0;
  }
  return (h % 6283) / 1000;
}

function scaleRectAroundCenter(rect: WorldRect, scale: number): WorldRect {
  if (scale === 1) return rect;
  const cx = rect.x + rect.width / 2;
  const cy = rect.y + rect.height / 2;
  const w = rect.width * scale;
  const h = rect.height * scale;
  return {
    x: cx - w / 2,
    y: cy - h / 2,
    width: w,
    height: h,
  };
}

function compileShader(
  gl: WebGL2RenderingContext,
  type: number,
  source: string,
  label: string,
): WebGLShader {
  const shader = gl.createShader(type);
  if (!shader) {
    throw new Error(`WebGL2: failed to allocate shader '${label}'`);
  }
  gl.shaderSource(shader, source);
  gl.compileShader(shader);
  if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) {
    const info = gl.getShaderInfoLog(shader) ?? 'unknown shader compile error';
    gl.deleteShader(shader);
    throw new Error(`WebGL2 shader compile failed (${label}): ${info}`);
  }
  return shader;
}

function linkProgram(
  gl: WebGL2RenderingContext,
  vertSrc: string,
  fragSrc: string,
  label: string,
): WebGLProgram {
  const vert = compileShader(gl, gl.VERTEX_SHADER, vertSrc, `${label}.vert`);
  const frag = compileShader(gl, gl.FRAGMENT_SHADER, fragSrc, `${label}.frag`);
  const program = gl.createProgram();
  if (!program) {
    gl.deleteShader(vert);
    gl.deleteShader(frag);
    throw new Error(`WebGL2: failed to allocate program '${label}'`);
  }
  gl.attachShader(program, vert);
  gl.attachShader(program, frag);
  gl.linkProgram(program);
  gl.deleteShader(vert);
  gl.deleteShader(frag);

  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    const info = gl.getProgramInfoLog(program) ?? 'unknown program link error';
    gl.deleteProgram(program);
    throw new Error(`WebGL2 program link failed (${label}): ${info}`);
  }
  return program;
}

function buildUnitQuadVertices(): Float32Array {
  return new Float32Array([0, 0, 1, 0, 0, 1, 1, 0, 1, 1, 0, 1]);
}

function buildBezierStripVertices(segments: number): Float32Array {
  // 2 triangles (6 vertices) per segment, each vertex = (t, side ∈ {-1, +1}).
  const out = new Float32Array(segments * 6 * 2);
  let pos = 0;
  for (let s = 0; s < segments; s++) {
    const t0 = s / segments;
    const t1 = (s + 1) / segments;
    // tri 1: (t0,-1), (t1,-1), (t0,+1)
    out[pos++] = t0;
    out[pos++] = -1;
    out[pos++] = t1;
    out[pos++] = -1;
    out[pos++] = t0;
    out[pos++] = 1;
    // tri 2: (t1,-1), (t1,+1), (t0,+1)
    out[pos++] = t1;
    out[pos++] = -1;
    out[pos++] = t1;
    out[pos++] = 1;
    out[pos++] = t0;
    out[pos++] = 1;
  }
  return out;
}

// ---------------------------------------------------------------------------
// WebGL2Renderer Implementation
// ---------------------------------------------------------------------------

interface ShaderUniformCache {
  readonly program: WebGLProgram;
  readonly uCamera: WebGLUniformLocation | null;
  readonly uViewport: WebGLUniformLocation | null;
  readonly uBgColor?: WebGLUniformLocation | null;
  readonly uDotColor?: WebGLUniformLocation | null;
  readonly uPaneBgColor?: WebGLUniformLocation | null;
  readonly uHeaderBgColor?: WebGLUniformLocation | null;
  readonly uVideoTimeS?: WebGLUniformLocation | null;
  readonly uSampler?: WebGLUniformLocation | null;
}

export class WebGL2Renderer implements SceneRenderer {
  readonly backend: RendererBackend = 'webgl2';
  readonly glyphAtlas: GlyphAtlas;

  private readonly gl: WebGL2RenderingContext;
  private readonly canvas: HTMLCanvasElement | null;
  private readonly ownsGlyphAtlas: boolean;
  private readonly theme: Canvas2DRendererTheme;

  private readonly bgColorRgba: readonly [number, number, number, number];
  private readonly paneBgRgba: readonly [number, number, number, number];
  private readonly headerBgRgba: readonly [number, number, number, number];
  private readonly defaultFgRgba: readonly [number, number, number, number];

  // Compiled GPU programs
  private readonly progBackdrop: ShaderUniformCache;
  private readonly progSdfShape: ShaderUniformCache;
  private readonly progBezier: ShaderUniformCache;
  private readonly progFarTile: ShaderUniformCache;
  private readonly progMediumPane: ShaderUniformCache;
  private readonly progSolidQuad: ShaderUniformCache;
  private readonly progGlyph: ShaderUniformCache;

  // Shared geometry VBOs
  private readonly unitQuadVbo: WebGLBuffer;
  private readonly bezierStripVbo: WebGLBuffer;

  // Per-pass VAOs & streaming instance VBOs
  private readonly vaoBackdrop: WebGLVertexArrayObject;
  private readonly vaoSdfShape: WebGLVertexArrayObject;
  private readonly vboSdfShapeInst: WebGLBuffer;
  private readonly vaoBezier: WebGLVertexArrayObject;
  private readonly vboBezierInst: WebGLBuffer;
  private readonly vaoFarTile: WebGLVertexArrayObject;
  private readonly vboFarTileInst: WebGLBuffer;
  private readonly vaoMediumPane: WebGLVertexArrayObject;
  private readonly vboMediumPaneInst: WebGLBuffer;
  private readonly vaoSolidQuad: WebGLVertexArrayObject;
  private readonly vboSolidQuadInst: WebGLBuffer;
  private readonly vaoGlyph: WebGLVertexArrayObject;
  private readonly vboGlyphInst: WebGLBuffer;

  // GPU textures
  private readonly glyphAtlasTex: WebGLTexture;
  private readonly medRasterAtlasTex: WebGLTexture;
  private readonly medRasterAtlas = new MediumLodRasterAtlas();

  // Reusable CPU staging buffers
  private readonly sdfHaloBuf = new DynamicFloatBuffer(1024);
  private readonly sdfCloseFrameBuf = new DynamicFloatBuffer(1024);
  private readonly bezierBuf = new DynamicFloatBuffer(2048);
  private readonly farTileBuf = new DynamicFloatBuffer(3072);
  private readonly mediumPaneBuf = new DynamicFloatBuffer(4096);
  private readonly solidQuadBuf = new DynamicFloatBuffer(8192);
  private readonly glyphBuf = new DynamicFloatBuffer(32768);

  private width = 1280;
  private height = 720;
  private dpr = 1;
  private disposed = false;

  private lastStats: WebGL2RenderStats = {
    backend: 'webgl2',
    drawCalls: 0,
    farPanes: 0,
    mediumPanes: 0,
    closePanes: 0,
    clusterCount: 0,
    edgeCount: 0,
    timeRingCount: 0,
    glyphInstances: 0,
    solidQuadInstances: 0,
    rasterUploads: 0,
    atlasUploads: 0,
  };

  constructor(
    target: HTMLCanvasElement | WebGL2RenderingContext,
    options: WebGL2RendererOptions = {},
  ) {
    this.theme = { ...DEFAULT_CANVAS_THEME, ...options.theme };
    this.bgColorRgba = parseHexColorRgba(this.theme.backdropBg, 1);
    this.paneBgRgba = parseHexColorRgba(this.theme.paneBg, 1);
    this.headerBgRgba = parseHexColorRgba(this.theme.paneHeaderBg, 1);
    this.defaultFgRgba = parseHexColorRgba(this.theme.defaultFg, 1);

    if ('getContext' in target && typeof target.getContext === 'function') {
      const ctx = target.getContext('webgl2', {
        alpha: false,
        antialias: true,
        depth: false,
        stencil: false,
        preserveDrawingBuffer: options.preserveDrawingBuffer ?? true,
        powerPreference: 'high-performance',
      });
      if (!ctx) {
        throw new Error('WebGL2RenderingContext unavailable on target canvas');
      }
      this.canvas = target;
      this.gl = ctx;
      this.width = target.width || 1280;
      this.height = target.height || 720;
    } else {
      this.canvas = null;
      this.gl = target as WebGL2RenderingContext;
    }

    if (options.glyphAtlas) {
      this.glyphAtlas = options.glyphAtlas;
      this.ownsGlyphAtlas = false;
    } else {
      this.glyphAtlas = new GlyphAtlas({
        fontFamily: this.theme.fontFamily,
        ...options.glyphAtlasOptions,
      });
      this.ownsGlyphAtlas = true;
    }

    const gl = this.gl;

    // Compile all 7 shader programs for the 4-pass pipeline.
    this.progBackdrop = this.createUniformCache(
      linkProgram(gl, BACKDROP_VERT, BACKDROP_FRAG, 'backdrop'),
      { bg: true, dot: true },
    );
    this.progSdfShape = this.createUniformCache(
      linkProgram(gl, SDF_SHAPE_VERT, SDF_SHAPE_FRAG, 'sdf-shape'),
      { headerBg: true },
    );
    this.progBezier = this.createUniformCache(
      linkProgram(gl, BEZIER_EDGE_VERT, BEZIER_EDGE_FRAG, 'bezier-edge'),
      {},
    );
    this.progFarTile = this.createUniformCache(
      linkProgram(gl, FAR_TILE_VERT, FAR_TILE_FRAG, 'far-tile'),
      { paneBg: true, time: true },
    );
    this.progMediumPane = this.createUniformCache(
      linkProgram(gl, MEDIUM_PANE_VERT, MEDIUM_PANE_FRAG, 'medium-pane'),
      { paneBg: true, headerBg: true, time: true, sampler: 'u_rasterAtlas' },
    );
    this.progSolidQuad = this.createUniformCache(
      linkProgram(gl, SOLID_QUAD_VERT, SOLID_QUAD_FRAG, 'solid-quad'),
      {},
    );
    this.progGlyph = this.createUniformCache(linkProgram(gl, GLYPH_VERT, GLYPH_FRAG, 'glyph'), {
      sampler: 'u_glyphAtlas',
    });

    // Static geometry VBOs
    this.unitQuadVbo = this.createStaticVbo(buildUnitQuadVertices());
    this.bezierStripVbo = this.createStaticVbo(buildBezierStripVertices(BEZIER_SEGMENTS));

    // VAOs & streaming instance VBOs
    this.vaoBackdrop = this.mustCreateVao();

    const sdf = this.createInstancedQuadVao([4, 4, 4, 4]);
    this.vaoSdfShape = sdf.vao;
    this.vboSdfShapeInst = sdf.instVbo;

    const bez = this.createInstancedBezierVao([4, 4, 4, 4]);
    this.vaoBezier = bez.vao;
    this.vboBezierInst = bez.instVbo;

    const far = this.createInstancedQuadVao([4, 4, 4]);
    this.vaoFarTile = far.vao;
    this.vboFarTileInst = far.instVbo;

    const med = this.createInstancedQuadVao([4, 4, 4, 4, 4]);
    this.vaoMediumPane = med.vao;
    this.vboMediumPaneInst = med.instVbo;

    const solid = this.createInstancedQuadVao([4, 4]);
    this.vaoSolidQuad = solid.vao;
    this.vboSolidQuadInst = solid.instVbo;

    const glyph = this.createInstancedQuadVao([4, 4, 4]);
    this.vaoGlyph = glyph.vao;
    this.vboGlyphInst = glyph.instVbo;

    // Allocate GPU textures for GlyphAtlas & Medium-LOD Raster Atlas
    this.glyphAtlasTex = this.createAtlasTexture(
      this.glyphAtlas.atlasWidth,
      this.glyphAtlas.atlasHeight,
      gl.LINEAR,
    );
    this.medRasterAtlasTex = this.createAtlasTexture(MED_ATLAS_SIZE, MED_ATLAS_SIZE, gl.NEAREST);

    // Enable alpha blending once for all translucent passes.
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.disable(gl.DEPTH_TEST);
    gl.disable(gl.CULL_FACE);
  }

  getLastRenderStats(): WebGL2RenderStats {
    return this.lastStats;
  }

  resize(width: number, height: number, dpr: number): void {
    this.width = Math.max(1, Math.floor(width));
    this.height = Math.max(1, Math.floor(height));
    this.dpr = Math.max(0.5, dpr);
    const backingW = Math.floor(this.width * this.dpr);
    const backingH = Math.floor(this.height * this.dpr);
    if (this.canvas) {
      this.canvas.width = backingW;
      this.canvas.height = backingH;
    }
    this.gl.viewport(0, 0, backingW, backingH);
  }

  render(frame: SceneRenderFrame): void {
    if (this.disposed) return;

    const gl = this.gl;
    const { camera, viewportWidth, viewportHeight, dpr, videoTimeS, globalTimeMs } = frame;
    const backingW = Math.max(1, Math.floor(viewportWidth * dpr));
    const backingH = Math.max(1, Math.floor(viewportHeight * dpr));
    gl.viewport(0, 0, backingW, backingH);

    let drawCalls = 0;
    let farPanes = 0;
    let mediumPanes = 0;
    let closePanes = 0;
    let rasterUploads = 0;

    // Reset per-frame instance staging buffers (retains allocated capacity).
    this.sdfHaloBuf.clear();
    this.sdfCloseFrameBuf.clear();
    this.bezierBuf.clear();
    this.farTileBuf.clear();
    this.mediumPaneBuf.clear();
    this.solidQuadBuf.clear();
    this.glyphBuf.clear();

    // -----------------------------------------------------------------------
    // Stage Pass 1: Time rings, cluster halos, progress bars, & spawn edges
    // -----------------------------------------------------------------------
    const timeRings = frame.timeRings ?? [];
    for (const ring of timeRings) {
      this.stageTimeRing(ring, camera.zoom);
    }

    const clusters = frame.clusters ?? [];
    for (const cluster of clusters) {
      this.stageClusterHalo(cluster, globalTimeMs, camera.zoom);
    }

    const edges = frame.edges ?? [];
    let activeEdgeCount = 0;
    for (const edge of edges) {
      if (this.stageSpawnEdge(edge, globalTimeMs, camera.zoom)) {
        activeEdgeCount++;
      }
    }

    // -----------------------------------------------------------------------
    // Partition visible panes across Far / Medium / Close LOD tiers
    // -----------------------------------------------------------------------
    const spotlightDim = frame.spotlightDim ?? 1;
    const focusedSessionId = frame.focusedSessionId ?? null;
    for (const rawItem of frame.visiblePanes) {
      if (!rawItem.lifecycle.visible || rawItem.lifecycle.opacity <= 0.001) continue;
      const dimMul =
        focusedSessionId !== null && rawItem.session.session_id !== focusedSessionId
          ? spotlightDim
          : 1;
      if (dimMul <= 0.001) continue;
      const item =
        dimMul < 1
          ? {
              ...rawItem,
              lifecycle: { ...rawItem.lifecycle, opacity: rawItem.lifecycle.opacity * dimMul },
            }
          : rawItem;
      if (item.lod === 'far') {
        this.stageFarPane(item, camera.zoom);
        farPanes++;
      } else if (item.lod === 'medium') {
        if (this.stageMediumPane(item, camera.zoom)) {
          rasterUploads++;
        }
        mediumPanes++;
      } else {
        this.stageClosePane(item, videoTimeS, camera.zoom);
        closePanes++;
      }
    }

    // Upload any dirty glyph atlas regions (or initial full atlas) before drawing glyphs.
    const atlasUploads = this.syncGlyphAtlasTexture();

    // -----------------------------------------------------------------------
    // Execute Pass 1 — Backdrop Dot-Grid, Cluster Halos/Rings, & Spawn Edges
    // -----------------------------------------------------------------------
    gl.clearColor(this.bgColorRgba[0], this.bgColorRgba[1], this.bgColorRgba[2], 1.0);
    gl.clear(gl.COLOR_BUFFER_BIT);

    // 1a. Backdrop dot-grid
    gl.useProgram(this.progBackdrop.program);
    gl.uniform3f(this.progBackdrop.uCamera, camera.cx, camera.cy, camera.zoom);
    gl.uniform2f(this.progBackdrop.uViewport, viewportWidth, viewportHeight);
    gl.uniform4f(
      this.progBackdrop.uBgColor!,
      this.bgColorRgba[0],
      this.bgColorRgba[1],
      this.bgColorRgba[2],
      1.0,
    );
    gl.uniform4f(this.progBackdrop.uDotColor!, 0.58, 0.64, 0.72, 0.18);
    gl.bindVertexArray(this.vaoBackdrop);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
    drawCalls++;

    // 1b. Cluster halos & radial time rings
    const haloCount = this.sdfHaloBuf.floatCount / 16;
    if (haloCount > 0) {
      this.drawSdfShapes(this.sdfHaloBuf, haloCount, camera, viewportWidth, viewportHeight);
      drawCalls++;
    }

    // 1c. Hierarchy cubic Bézier spawn edges
    const edgeInstances = this.bezierBuf.floatCount / 16;
    if (edgeInstances > 0) {
      gl.useProgram(this.progBezier.program);
      gl.uniform3f(this.progBezier.uCamera, camera.cx, camera.cy, camera.zoom);
      gl.uniform2f(this.progBezier.uViewport, viewportWidth, viewportHeight);
      gl.bindVertexArray(this.vaoBezier);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.vboBezierInst);
      gl.bufferData(gl.ARRAY_BUFFER, this.bezierBuf.subarray(), gl.DYNAMIC_DRAW);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, BEZIER_SEGMENTS * 6, edgeInstances);
      drawCalls++;
    }

    // -----------------------------------------------------------------------
    // Execute Pass 2 — Far LOD Constellation Heat Tiles (< 60 px)
    // -----------------------------------------------------------------------
    const farCount = this.farTileBuf.floatCount / 12;
    if (farCount > 0) {
      gl.useProgram(this.progFarTile.program);
      gl.uniform3f(this.progFarTile.uCamera, camera.cx, camera.cy, camera.zoom);
      gl.uniform2f(this.progFarTile.uViewport, viewportWidth, viewportHeight);
      gl.uniform4f(
        this.progFarTile.uPaneBgColor!,
        this.paneBgRgba[0],
        this.paneBgRgba[1],
        this.paneBgRgba[2],
        1.0,
      );
      gl.uniform1f(this.progFarTile.uVideoTimeS!, videoTimeS);
      gl.bindVertexArray(this.vaoFarTile);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.vboFarTileInst);
      gl.bufferData(gl.ARRAY_BUFFER, this.farTileBuf.subarray(), gl.DYNAMIC_DRAW);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, farCount);
      drawCalls++;
    }

    // -----------------------------------------------------------------------
    // Execute Pass 3 — Medium LOD Mini-Terminal Syntax Rasters (60–240 px)
    // -----------------------------------------------------------------------
    const medCount = this.mediumPaneBuf.floatCount / 20;
    if (medCount > 0) {
      gl.useProgram(this.progMediumPane.program);
      gl.uniform3f(this.progMediumPane.uCamera, camera.cx, camera.cy, camera.zoom);
      gl.uniform2f(this.progMediumPane.uViewport, viewportWidth, viewportHeight);
      gl.uniform4f(
        this.progMediumPane.uPaneBgColor!,
        this.paneBgRgba[0],
        this.paneBgRgba[1],
        this.paneBgRgba[2],
        1.0,
      );
      gl.uniform4f(
        this.progMediumPane.uHeaderBgColor!,
        this.headerBgRgba[0],
        this.headerBgRgba[1],
        this.headerBgRgba[2],
        1.0,
      );
      gl.uniform1f(this.progMediumPane.uVideoTimeS!, videoTimeS);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this.medRasterAtlasTex);
      gl.uniform1i(this.progMediumPane.uSampler!, 0);

      gl.bindVertexArray(this.vaoMediumPane);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.vboMediumPaneInst);
      gl.bufferData(gl.ARRAY_BUFFER, this.mediumPaneBuf.subarray(), gl.DYNAMIC_DRAW);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, medCount);
      drawCalls++;
    }

    // -----------------------------------------------------------------------
    // Execute Pass 4 — Close LOD Frames, Cell Backgrounds/Cursor, & Glyphs
    // -----------------------------------------------------------------------
    const closeFrameCount = this.sdfCloseFrameBuf.floatCount / 16;
    if (closeFrameCount > 0) {
      this.drawSdfShapes(
        this.sdfCloseFrameBuf,
        closeFrameCount,
        camera,
        viewportWidth,
        viewportHeight,
      );
      drawCalls++;
    }

    const solidQuadCount = this.solidQuadBuf.floatCount / 8;
    if (solidQuadCount > 0) {
      gl.useProgram(this.progSolidQuad.program);
      gl.uniform3f(this.progSolidQuad.uCamera, camera.cx, camera.cy, camera.zoom);
      gl.uniform2f(this.progSolidQuad.uViewport, viewportWidth, viewportHeight);
      gl.bindVertexArray(this.vaoSolidQuad);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.vboSolidQuadInst);
      gl.bufferData(gl.ARRAY_BUFFER, this.solidQuadBuf.subarray(), gl.DYNAMIC_DRAW);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, solidQuadCount);
      drawCalls++;
    }

    const glyphCount = this.glyphBuf.floatCount / 12;
    if (glyphCount > 0) {
      gl.useProgram(this.progGlyph.program);
      gl.uniform3f(this.progGlyph.uCamera, camera.cx, camera.cy, camera.zoom);
      gl.uniform2f(this.progGlyph.uViewport, viewportWidth, viewportHeight);
      gl.activeTexture(gl.TEXTURE0);
      gl.bindTexture(gl.TEXTURE_2D, this.glyphAtlasTex);
      gl.uniform1i(this.progGlyph.uSampler!, 0);

      gl.bindVertexArray(this.vaoGlyph);
      gl.bindBuffer(gl.ARRAY_BUFFER, this.vboGlyphInst);
      gl.bufferData(gl.ARRAY_BUFFER, this.glyphBuf.subarray(), gl.DYNAMIC_DRAW);
      gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, glyphCount);
      drawCalls++;
    }

    gl.bindVertexArray(null);

    this.lastStats = {
      backend: 'webgl2',
      drawCalls,
      farPanes,
      mediumPanes,
      closePanes,
      clusterCount: clusters.length,
      edgeCount: activeEdgeCount,
      timeRingCount: timeRings.length,
      glyphInstances: glyphCount,
      solidQuadInstances: solidQuadCount,
      rasterUploads,
      atlasUploads,
    };
  }

  /** Ensure all queued WebGL2 commands finish (used by M4 deterministic 4K60 export). */
  flush(): void {
    if (!this.disposed) {
      this.gl.finish();
    }
  }

  /**
   * Read back top-down RGBA framebuffer bytes (`width * height * 4`) after
   * `gl.finish()` for deterministic per-frame SHA-256 verification and export.
   */
  readRgbaPixels(): Uint8Array | null {
    if (this.disposed) return null;
    const gl = this.gl;
    gl.finish();
    const w = gl.drawingBufferWidth || Math.floor(this.width * this.dpr);
    const h = gl.drawingBufferHeight || Math.floor(this.height * this.dpr);
    if (w <= 0 || h <= 0 || typeof gl.readPixels !== 'function') {
      return null;
    }
    const raw = new Uint8Array(w * h * 4);
    gl.readPixels(0, 0, w, h, gl.RGBA, gl.UNSIGNED_BYTE, raw);
    // Flip Y from WebGL bottom-left origin to top-left video framebuffer order.
    const flipped = new Uint8Array(w * h * 4);
    const rowBytes = w * 4;
    for (let y = 0; y < h; y++) {
      const srcOffset = (h - 1 - y) * rowBytes;
      flipped.set(raw.subarray(srcOffset, srcOffset + rowBytes), y * rowBytes);
    }
    return flipped;
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    const gl = this.gl;

    gl.deleteProgram(this.progBackdrop.program);
    gl.deleteProgram(this.progSdfShape.program);
    gl.deleteProgram(this.progBezier.program);
    gl.deleteProgram(this.progFarTile.program);
    gl.deleteProgram(this.progMediumPane.program);
    gl.deleteProgram(this.progSolidQuad.program);
    gl.deleteProgram(this.progGlyph.program);

    gl.deleteBuffer(this.unitQuadVbo);
    gl.deleteBuffer(this.bezierStripVbo);
    gl.deleteBuffer(this.vboSdfShapeInst);
    gl.deleteBuffer(this.vboBezierInst);
    gl.deleteBuffer(this.vboFarTileInst);
    gl.deleteBuffer(this.vboMediumPaneInst);
    gl.deleteBuffer(this.vboSolidQuadInst);
    gl.deleteBuffer(this.vboGlyphInst);

    gl.deleteVertexArray(this.vaoBackdrop);
    gl.deleteVertexArray(this.vaoSdfShape);
    gl.deleteVertexArray(this.vaoBezier);
    gl.deleteVertexArray(this.vaoFarTile);
    gl.deleteVertexArray(this.vaoMediumPane);
    gl.deleteVertexArray(this.vaoSolidQuad);
    gl.deleteVertexArray(this.vaoGlyph);

    gl.deleteTexture(this.glyphAtlasTex);
    gl.deleteTexture(this.medRasterAtlasTex);

    this.medRasterAtlas.clear();
    if (this.ownsGlyphAtlas) {
      this.glyphAtlas.dispose();
    }
  }

  // -------------------------------------------------------------------------
  // Pass Staging Helpers
  // -------------------------------------------------------------------------

  private stageTimeRing(ring: TimeRingContour, zoom: number): void {
    const borderW = Math.max(1.5, 1.8 / Math.max(0.05, zoom));
    const diameter = ring.radius * 2;
    this.sdfHaloBuf.push16(
      ring.cx - ring.radius,
      ring.cy - ring.radius,
      diameter,
      diameter,
      0,
      0,
      0,
      0,
      0.58,
      0.64,
      0.72,
      0.2,
      0,
      borderW,
      1.0, // Mode 1 = circle ring contour
      0,
    );

    const charH = Math.min(44, Math.max(14, 14 / Math.max(0.08, zoom)));
    this.stageTextRun(
      ring.label,
      ring.cx + 12,
      ring.cy - ring.radius - charH - 4,
      charH * 0.62,
      charH,
      ring.radius,
      [0.58, 0.64, 0.72, 0.55],
      GLYPH_STYLE_BOLD,
    );
  }

  private stageClusterHalo(cluster: ClusterHalo, globalTimeMs: number, zoom: number): void {
    const { rect } = cluster;
    const [r, g, b] = parseHexColorRgba(cluster.color, 1);
    const borderW = Math.max(2.0, 2.5 / Math.max(0.05, zoom));

    this.sdfHaloBuf.push16(
      rect.x,
      rect.y,
      rect.width,
      rect.height,
      r,
      g,
      b,
      0.09,
      r,
      g,
      b,
      0.45,
      24.0,
      borderW,
      0.0, // Mode 0 = rounded rect halo
      0,
    );

    // Floating cluster title rendered via HiDPI glyph atlas
    const charH = Math.min(36, Math.max(16, 16 / Math.max(0.15, zoom)));
    const charW = charH * 0.6;
    this.stageTextRun(
      cluster.label,
      rect.x + 28,
      rect.y + 18,
      charW,
      charH,
      Math.max(60, rect.width - 56),
      [0.97, 0.98, 0.99, 0.92],
      GLYPH_STYLE_BOLD,
    );

    // Milestone completion progress bar
    if (
      cluster.kind === 'milestone' &&
      cluster.startMs !== undefined &&
      cluster.endMs !== undefined &&
      cluster.endMs > cluster.startMs
    ) {
      const progress = Math.min(
        1,
        Math.max(0, (globalTimeMs - cluster.startMs) / (cluster.endMs - cluster.startMs)),
      );
      const barX = rect.x + 28;
      const barY = rect.y + cluster.headerHeight - 10;
      const barW = Math.max(80, Math.min(360, rect.width - 56));
      const barH = 6;
      this.solidQuadBuf.push8(barX, barY, barW, barH, 0.58, 0.64, 0.72, 0.25);
      if (progress > 0.001) {
        this.solidQuadBuf.push8(barX, barY, barW * progress, barH, r, g, b, 0.88);
      }
    }
  }

  private stageSpawnEdge(edge: SpawnEdge, globalTimeMs: number, zoom: number): boolean {
    if (globalTimeMs < edge.spawnTsMs) return false;

    const sinceSpawnMs = globalTimeMs - edge.spawnTsMs;
    const pulseWindowMs = 1200;
    const pulsing = sinceSpawnMs >= 0 && sinceSpawnMs <= pulseWindowMs;
    const pulsePos = pulsing ? sinceSpawnMs / pulseWindowMs : -1.0;
    const pulseIntensity = pulsing ? 1.0 : 0.0;
    const halfWidth = Math.max(1.5, 2.0 / Math.max(0.05, zoom));

    this.bezierBuf.push16(
      edge.p0.x,
      edge.p0.y,
      edge.p1.x,
      edge.p1.y,
      edge.p2.x,
      edge.p2.y,
      edge.p3.x,
      edge.p3.y,
      pulsing ? 0.22 : 0.58,
      pulsing ? 0.74 : 0.64,
      pulsing ? 0.97 : 0.72,
      pulsing ? 0.82 : 0.4,
      halfWidth,
      pulsePos,
      pulseIntensity,
      0.0,
    );
    return true;
  }

  private stageFarPane(item: RenderPaneItem, zoom: number): void {
    const rect = scaleRectAroundCenter(item.rect, item.lifecycle.scale);
    const [r, g, b] = resolveStatusRimRgba(
      item.lifecycle.status,
      item.lifecycle.antiHaltingRecoveryProgress,
    );
    const borderW = Math.max(2.0, 2.5 / Math.max(0.05, zoom));
    const phase = hashSessionPhase(item.session.session_id);

    this.farTileBuf.push12(
      rect.x,
      rect.y,
      rect.width,
      rect.height,
      r,
      g,
      b,
      item.lifecycle.opacity,
      item.throughput.normalizedHeat,
      phase,
      16.0,
      borderW,
    );
  }

  private stageMediumPane(item: RenderPaneItem, zoom: number): boolean {
    const rect = scaleRectAroundCenter(item.rect, item.lifecycle.scale);
    const [r, g, b] = resolveStatusRimRgba(
      item.lifecycle.status,
      item.lifecycle.antiHaltingRecoveryProgress,
    );
    const borderW = Math.max(2.0, 3.0 / Math.max(0.05, zoom));
    const phase = hashSessionPhase(item.session.session_id);
    const isAntiHalting =
      item.lifecycle.status === 'anti_halting' || item.lifecycle.status === 'anti_halting_recovered'
        ? 1.0
        : 0.0;

    let u0 = 0;
    let v0 = 0;
    let u1 = 0;
    let v1 = 0;
    let hasRaster = 0;
    let rasterRows = 24;
    let uploaded = false;

    if (item.medLodRaster && item.medLodRaster.cols > 0 && item.medLodRaster.rows > 0) {
      const slot = this.medRasterAtlas.uploadIfDirty(
        this.gl,
        this.medRasterAtlasTex,
        item.session.session_id,
        item.medLodRaster,
      );
      u0 = slot.u0;
      v0 = slot.v0;
      u1 = slot.u1;
      v1 = slot.v1;
      hasRaster = 1;
      rasterRows = item.medLodRaster.rows;
      uploaded = slot.uploaded;
    }

    const headerH = PANE_HEADER_HEIGHT * item.lifecycle.scale;
    this.mediumPaneBuf.push20(
      rect.x,
      rect.y,
      rect.width,
      rect.height,
      r,
      g,
      b,
      item.lifecycle.opacity,
      u0,
      v0,
      u1,
      v1,
      item.throughput.normalizedHeat,
      headerH,
      borderW,
      item.lifecycle.antiHaltingRecoveryProgress,
      isAntiHalting,
      rasterRows,
      phase,
      hasRaster,
    );

    // Compact Medium-LOD header label via glyph atlas.
    const labelH = Math.max(10, headerH * 0.52);
    this.stageTextRun(
      `${item.session.session_id} · ${item.session.role}`,
      rect.x + 10,
      rect.y + (headerH - labelH) * 0.5,
      labelH * 0.6,
      labelH,
      Math.max(20, rect.width - 84),
      [0.8, 0.84, 0.88, item.lifecycle.opacity],
      GLYPH_STYLE_BOLD,
    );

    return uploaded;
  }

  private stageClosePane(item: RenderPaneItem, videoTimeS: number, zoom: number): void {
    const rect = scaleRectAroundCenter(item.rect, item.lifecycle.scale);
    const alpha = item.lifecycle.opacity;
    const [rimR, rimG, rimB] = resolveStatusRimRgba(
      item.lifecycle.status,
      item.lifecycle.antiHaltingRecoveryProgress,
    );
    const headerH = PANE_HEADER_HEIGHT * item.lifecycle.scale;
    const borderW = Math.max(1.5, 2.5 / Math.max(0.05, zoom));

    // Subtle drop shadow behind Close-LOD pane
    this.sdfCloseFrameBuf.push16(
      rect.x + 4,
      rect.y + 6,
      rect.width,
      rect.height,
      0.0,
      0.0,
      0.0,
      0.32 * alpha,
      0.0,
      0.0,
      0.0,
      0.0,
      10.0,
      0.0,
      0.0,
      0.0,
    );

    // Close-LOD pane frame + header chrome strip + status dot + semantic rim
    this.sdfCloseFrameBuf.push16(
      rect.x,
      rect.y,
      rect.width,
      rect.height,
      this.paneBgRgba[0],
      this.paneBgRgba[1],
      this.paneBgRgba[2],
      alpha,
      rimR,
      rimG,
      rimB,
      alpha,
      8.0,
      borderW,
      2.0, // Mode 2 = Close-LOD pane frame with header + status dot
      headerH,
    );

    // Crisp header chrome text: session · host · role · milestone · [status]
    const headerText = `${item.session.session_id} · ${item.session.host} · ${item.session.role} · ${item.session.milestone} [${item.lifecycle.status}]`;
    const headerFontH = Math.max(10, headerH * 0.5);
    this.stageTextRun(
      headerText,
      rect.x + 26 * item.lifecycle.scale,
      rect.y + (headerH - headerFontH) * 0.5,
      headerFontH * 0.58,
      headerFontH,
      Math.max(20, rect.width - 36 * item.lifecycle.scale),
      [0.95, 0.96, 0.98, alpha],
      GLYPH_STYLE_BOLD,
    );

    // Terminal cell grid (backgrounds, underlines, glyphs, & active cursor)
    const grid = item.cellGrid;
    if (grid && grid.cols > 0 && grid.rows > 0) {
      this.stageCloseCellGrid(grid, rect, headerH, alpha, item.lifecycle.phase, videoTimeS);
    }
  }

  private stageCloseCellGrid(
    grid: TerminalCellGrid,
    rect: WorldRect,
    headerH: number,
    paneAlpha: number,
    phase: RenderPaneItem['lifecycle']['phase'],
    videoTimeS: number,
  ): void {
    const pad = 6;
    const bodyX = rect.x + pad;
    const bodyY = rect.y + headerH + pad;
    const bodyW = Math.max(1, rect.width - pad * 2);
    const bodyH = Math.max(1, rect.height - headerH - pad * 2);
    const cellW = bodyW / grid.cols;
    const cellH = bodyH / grid.rows;

    const defFgR = this.defaultFgRgba[0];
    const defFgG = this.defaultFgRgba[1];
    const defFgB = this.defaultFgRgba[2];
    const defBgR = this.paneBgRgba[0];
    const defBgG = this.paneBgRgba[1];
    const defBgB = this.paneBgRgba[2];

    for (let r = 0; r < grid.rows; r++) {
      const rowBase = r * grid.cols;
      const py = bodyY + r * cellH;

      for (let c = 0; c < grid.cols; c++) {
        const idx = rowBase + c;
        const attrs = grid.attrs[idx]!;
        if ((attrs & CELL_ATTR_CONTINUATION) !== 0) continue;

        const px = bodyX + c * cellW;
        const isInverse = (attrs & CELL_ATTR_INVERSE) !== 0;
        const fgRaw = isInverse ? grid.bgRgba[idx]! : grid.fgRgba[idx]!;
        const bgRaw = isInverse ? grid.fgRgba[idx]! : grid.bgRgba[idx]!;

        // 1. Per-cell background quad (skip cells matching default pane background)
        const bgAlphaByte = bgRaw >>> 24;
        if (bgAlphaByte !== 0 || isInverse) {
          let br: number;
          let bg: number;
          let bb: number;
          let ba: number;
          if (bgAlphaByte !== 0) {
            const [ur, ug, ub, ua] = unpackRgba(bgRaw);
            br = ur / 255;
            bg = ug / 255;
            bb = ub / 255;
            ba = (ua / 255) * paneAlpha;
          } else {
            // Inverse with default fg as background
            br = defFgR;
            bg = defFgG;
            bb = defFgB;
            ba = paneAlpha;
          }
          this.solidQuadBuf.push8(px, py, cellW + 0.35, cellH + 0.35, br, bg, bb, ba);
        }

        // Resolve foreground color (24-bit TrueColor RGBA with dim attenuation)
        let fr: number;
        let fg: number;
        let fb: number;
        let fa: number;
        const fgAlphaByte = fgRaw >>> 24;
        if (fgAlphaByte !== 0) {
          const [ur, ug, ub, ua] = unpackRgba(fgRaw);
          fr = ur / 255;
          fg = ug / 255;
          fb = ub / 255;
          fa = (ua / 255) * paneAlpha;
        } else if (isInverse) {
          fr = defBgR;
          fg = defBgG;
          fb = defBgB;
          fa = paneAlpha;
        } else {
          fr = defFgR;
          fg = defFgG;
          fb = defFgB;
          fa = paneAlpha;
        }
        if ((attrs & CELL_ATTR_DIM) !== 0) {
          fa *= 0.6;
        }

        // 2. Underline decoration
        if ((attrs & CELL_ATTR_UNDERLINE) !== 0) {
          this.solidQuadBuf.push8(px, py + cellH - 1.5, cellW, 1.25, fr, fg, fb, fa);
        }

        // 3. Foreground glyph instance
        const cp = grid.codepoints[idx]!;
        if (cp === 0 || cp === 0x20) continue;

        const style = cellAttrsToGlyphStyle(attrs);
        const metrics =
          (cp & AHCF_GRAPHEME_POOL_BIT) !== 0
            ? this.glyphAtlas.getGlyph(
                grid.graphemePool[cp & AHCF_GRAPHEME_INDEX_MASK] ?? '\uFFFD',
                style,
              )
            : this.glyphAtlas.getCodepointGlyph(cp, style);

        this.glyphBuf.push12(
          px,
          py,
          cellW,
          cellH,
          metrics.u0,
          metrics.v0,
          metrics.u1,
          metrics.v1,
          fr,
          fg,
          fb,
          fa,
        );
      }
    }

    // 4. Deterministic active cursor (driven purely by videoTimeS, never wall clock!)
    if (grid.cursor.visible && phase === 'active') {
      const blinkOn = Math.floor(videoTimeS * 2) % 2 === 0;
      if (blinkOn) {
        const cx = bodyX + grid.cursor.col * cellW;
        const cy = bodyY + grid.cursor.row * cellH;
        const ca = 0.78 * paneAlpha;
        if (grid.cursor.style === 'beam') {
          this.solidQuadBuf.push8(cx, cy, Math.max(1.5, cellW * 0.2), cellH, 0.89, 0.91, 0.94, ca);
        } else if (grid.cursor.style === 'underline') {
          this.solidQuadBuf.push8(cx, cy + cellH - 2, cellW, 2, 0.89, 0.91, 0.94, ca);
        } else {
          this.solidQuadBuf.push8(cx, cy, cellW, cellH, 0.89, 0.91, 0.94, ca);
        }
      }
    }
  }

  private stageTextRun(
    text: string,
    startX: number,
    startY: number,
    charW: number,
    charH: number,
    maxWidth: number,
    color: readonly [number, number, number, number],
    style: GlyphStyleMask = GLYPH_STYLE_NORMAL,
  ): void {
    const maxChars = Math.max(0, Math.floor(maxWidth / Math.max(1, charW)));
    if (maxChars === 0) return;

    let x = startX;
    let count = 0;
    for (const ch of text) {
      if (count >= maxChars) break;
      if (ch !== ' ') {
        const m = this.glyphAtlas.getGlyph(ch, style);
        this.glyphBuf.push12(
          x,
          startY,
          charW,
          charH,
          m.u0,
          m.v0,
          m.u1,
          m.v1,
          color[0],
          color[1],
          color[2],
          color[3],
        );
      }
      x += charW;
      count++;
    }
  }

  // -------------------------------------------------------------------------
  // GPU Resource & Texture Sync Helpers
  // -------------------------------------------------------------------------

  private drawSdfShapes(
    buf: DynamicFloatBuffer,
    count: number,
    camera: SceneRenderFrame['camera'],
    viewportWidth: number,
    viewportHeight: number,
  ): void {
    const gl = this.gl;
    gl.useProgram(this.progSdfShape.program);
    gl.uniform3f(this.progSdfShape.uCamera, camera.cx, camera.cy, camera.zoom);
    gl.uniform2f(this.progSdfShape.uViewport, viewportWidth, viewportHeight);
    gl.uniform4f(
      this.progSdfShape.uHeaderBgColor!,
      this.headerBgRgba[0],
      this.headerBgRgba[1],
      this.headerBgRgba[2],
      1.0,
    );
    gl.bindVertexArray(this.vaoSdfShape);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.vboSdfShapeInst);
    gl.bufferData(gl.ARRAY_BUFFER, buf.subarray(), gl.DYNAMIC_DRAW);
    gl.drawArraysInstanced(gl.TRIANGLES, 0, 6, count);
  }

  private syncGlyphAtlasTexture(): number {
    const gl = this.gl;
    gl.bindTexture(gl.TEXTURE_2D, this.glyphAtlasTex);

    if (this.glyphAtlas.needsFullUpload()) {
      const canvasSrc = this.glyphAtlas.getCanvasSource();
      if (canvasSrc) {
        gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, canvasSrc);
      } else {
        const px = this.glyphAtlas.getPixelBuffer();
        if (px) {
          gl.texSubImage2D(
            gl.TEXTURE_2D,
            0,
            0,
            0,
            this.glyphAtlas.atlasWidth,
            this.glyphAtlas.atlasHeight,
            gl.RGBA,
            gl.UNSIGNED_BYTE,
            px,
          );
        }
      }
      this.glyphAtlas.markFullUploaded();
      return 1;
    }

    const dirty = this.glyphAtlas.consumeDirtyRegions();
    if (dirty.length === 0) return 0;

    const canvasSrc = this.glyphAtlas.getCanvasSource();
    if (canvasSrc) {
      // Canvas2D atlas changed: upload full canvas texture once per dirty frame.
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, gl.RGBA, gl.UNSIGNED_BYTE, canvasSrc);
      return 1;
    }

    let uploads = 0;
    for (const region of dirty) {
      if (region.pixels) {
        gl.texSubImage2D(
          gl.TEXTURE_2D,
          0,
          region.x,
          region.y,
          region.width,
          region.height,
          gl.RGBA,
          gl.UNSIGNED_BYTE,
          region.pixels,
        );
        uploads++;
      }
    }
    return uploads;
  }

  private createUniformCache(
    program: WebGLProgram,
    opts: {
      bg?: boolean;
      dot?: boolean;
      paneBg?: boolean;
      headerBg?: boolean;
      time?: boolean;
      sampler?: string;
    },
  ): ShaderUniformCache {
    const gl = this.gl;
    return {
      program,
      uCamera: gl.getUniformLocation(program, 'u_camera'),
      uViewport: gl.getUniformLocation(program, 'u_viewport'),
      ...(opts.bg ? { uBgColor: gl.getUniformLocation(program, 'u_bgColor') } : {}),
      ...(opts.dot ? { uDotColor: gl.getUniformLocation(program, 'u_dotColor') } : {}),
      ...(opts.paneBg ? { uPaneBgColor: gl.getUniformLocation(program, 'u_paneBgColor') } : {}),
      ...(opts.headerBg
        ? { uHeaderBgColor: gl.getUniformLocation(program, 'u_headerBgColor') }
        : {}),
      ...(opts.time ? { uVideoTimeS: gl.getUniformLocation(program, 'u_videoTimeS') } : {}),
      ...(opts.sampler ? { uSampler: gl.getUniformLocation(program, opts.sampler) } : {}),
    };
  }

  private mustCreateVao(): WebGLVertexArrayObject {
    const vao = this.gl.createVertexArray();
    if (!vao) throw new Error('WebGL2: failed to create VAO');
    return vao;
  }

  private mustCreateBuffer(): WebGLBuffer {
    const buf = this.gl.createBuffer();
    if (!buf) throw new Error('WebGL2: failed to create VBO');
    return buf;
  }

  private createStaticVbo(data: Float32Array): WebGLBuffer {
    const gl = this.gl;
    const vbo = this.mustCreateBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, vbo);
    gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
    return vbo;
  }

  private createInstancedQuadVao(instVecSizes: readonly number[]): {
    vao: WebGLVertexArrayObject;
    instVbo: WebGLBuffer;
  } {
    const gl = this.gl;
    const vao = this.mustCreateVao();
    const instVbo = this.mustCreateBuffer();

    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.unitQuadVbo);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    gl.bindBuffer(gl.ARRAY_BUFFER, instVbo);
    const totalFloats = instVecSizes.reduce((acc, s) => acc + s, 0);
    const stride = totalFloats * 4;
    let offset = 0;
    for (let i = 0; i < instVecSizes.length; i++) {
      const size = instVecSizes[i]!;
      const loc = i + 1;
      gl.enableVertexAttribArray(loc);
      gl.vertexAttribPointer(loc, size, gl.FLOAT, false, stride, offset);
      gl.vertexAttribDivisor(loc, 1);
      offset += size * 4;
    }

    gl.bindVertexArray(null);
    return { vao, instVbo };
  }

  private createInstancedBezierVao(instVecSizes: readonly number[]): {
    vao: WebGLVertexArrayObject;
    instVbo: WebGLBuffer;
  } {
    const gl = this.gl;
    const vao = this.mustCreateVao();
    const instVbo = this.mustCreateBuffer();

    gl.bindVertexArray(vao);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.bezierStripVbo);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 2, gl.FLOAT, false, 0, 0);

    gl.bindBuffer(gl.ARRAY_BUFFER, instVbo);
    const totalFloats = instVecSizes.reduce((acc, s) => acc + s, 0);
    const stride = totalFloats * 4;
    let offset = 0;
    for (let i = 0; i < instVecSizes.length; i++) {
      const size = instVecSizes[i]!;
      const loc = i + 1;
      gl.enableVertexAttribArray(loc);
      gl.vertexAttribPointer(loc, size, gl.FLOAT, false, stride, offset);
      gl.vertexAttribDivisor(loc, 1);
      offset += size * 4;
    }

    gl.bindVertexArray(null);
    return { vao, instVbo };
  }

  private createAtlasTexture(width: number, height: number, filter: number): WebGLTexture {
    const gl = this.gl;
    const tex = gl.createTexture();
    if (!tex) throw new Error('WebGL2: failed to create texture');
    gl.bindTexture(gl.TEXTURE_2D, tex);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, filter);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, filter);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, null);
    return tex;
  }
}

/**
 * Probe whether WebGL2 is available on `canvas` (or a detached probe canvas).
 */
export function isWebGL2Supported(canvas?: HTMLCanvasElement): boolean {
  try {
    const target =
      canvas ??
      (typeof document !== 'undefined' && typeof document.createElement === 'function'
        ? document.createElement('canvas')
        : null);
    if (!target) return false;
    return target.getContext('webgl2') !== null;
  } catch {
    return false;
  }
}

/**
 * Factory creating a `WebGL2Renderer` when WebGL2 is available, with clean
 * automatic fallback to `Canvas2DRenderer` when WebGL2 is unavailable or fails
 * to initialize (e.g. headless software contexts) (`ICSR-AREQ4`).
 */
export function createSceneRenderer(
  canvas: HTMLCanvasElement,
  options: CreateSceneRendererOptions = {},
): SceneRenderer {
  if (!options.preferCanvas2D) {
    try {
      return new WebGL2Renderer(canvas, options);
    } catch (err) {
      options.onFallback?.(err);
    }
  }
  return new Canvas2DRenderer(canvas, options.theme);
}
