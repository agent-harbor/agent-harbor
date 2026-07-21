// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// VM3 OCR shim — thin Objective-C wrapper over Apple Vision
// (VNRecognizeTextRequest) and Core Text (for the test fixture renderer).
//
// All Vision / CoreGraphics / CoreText object handling lives here (macOS only);
// the ALLOW/DENY-free contract with Rust is:
//   - `ah_ocr_recognize` runs OCR and reports each observation via a callback in
//     Vision's NATIVE coordinates: normalized [0,1], BOTTOM-LEFT origin. The Rust
//     side (crate ah-vm-computer-use, ocr::vision_norm_to_pixel) flips + scales
//     those into top-left pixels, so the easy-to-botch transform stays in pure,
//     unit-tested Rust.
//   - `ah_ocr_render_text` is a TEST helper: it draws a known string at a known
//     top-left pixel origin onto an RGBA buffer and reports back the exact pixel
//     rectangle it occupied, so the OCR test knows the ground-truth region.

#ifndef AH_OCR_SHIM_H
#define AH_OCR_SHIM_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// Called once per recognized text run. `text` is a NUL-terminated UTF-8 string
// (valid only for the duration of the call). `confidence` is Vision's
// VNConfidence in [0,1]. `(x, y, w, h)` is the observation's boundingBox in
// Vision's native space: NORMALIZED [0,1], BOTTOM-LEFT origin.
typedef void (*ah_ocr_observation_cb)(void *ctx, const char *text,
                                      double confidence, double x, double y,
                                      double w, double h);

// Run Apple Vision text recognition (accurate level, language correction off)
// over the RGBA image (`width` * `height`, 4 bytes/pixel, top-left origin,
// row-major). Invokes `cb(ctx, ...)` for each observation. Returns 0 on success,
// or a non-zero error code (negative for shim-side argument/image errors;
// positive is unused). Does NOT free anything owned by the caller.
int ah_ocr_recognize(const uint8_t *rgba, size_t width, size_t height,
                     ah_ocr_observation_cb cb, void *ctx);

// TEST fixture helper: draw `text` (UTF-8) in opaque black onto the RGBA buffer
// (`width` * `height`, top-left origin), compositing over existing content, with
// the text's top-left corner at pixel (`origin_x`, `origin_y`) using
// `font_size`-point Helvetica. On success writes the ACTUAL drawn pixel rectangle
// (top-left origin) into *out_x/*out_y/*out_w/*out_h and returns 0; non-zero on
// failure. Callers pre-fill the buffer (e.g. white) before the first draw.
int ah_ocr_render_text(uint8_t *rgba, size_t width, size_t height,
                       const char *text, double origin_x, double origin_y,
                       double font_size, double *out_x, double *out_y,
                       double *out_w, double *out_h);

#ifdef __cplusplus
}
#endif

#endif // AH_OCR_SHIM_H
