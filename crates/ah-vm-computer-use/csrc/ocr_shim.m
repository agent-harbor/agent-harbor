// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// VM3 OCR shim implementation — Apple Vision recognition + a Core Text fixture
// renderer. See ocr_shim.h for the contract. Compiled only on macOS by build.rs
// with ARC (-fobjc-arc) and linked against Vision / CoreGraphics / CoreText /
// Foundation.

#import "ocr_shim.h"

#import <CoreGraphics/CoreGraphics.h>
#import <CoreText/CoreText.h>
#import <Foundation/Foundation.h>
#import <Vision/Vision.h>

// Build a CGImage from the caller's row-major RGBA (top-left origin) bytes. The
// returned image must be CGImageRelease()d by the caller. Returns NULL on error.
static CGImageRef ah_ocr_cgimage_from_rgba(const uint8_t *rgba, size_t width,
                                           size_t height) {
  if (rgba == NULL || width == 0 || height == 0) {
    return NULL;
  }
  const size_t bytes_per_row = width * 4;
  const size_t total = bytes_per_row * height;

  CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
  if (cs == NULL) {
    return NULL;
  }
  // Copy the pixels so the data provider owns a stable buffer independent of the
  // caller's lifetime.
  CFDataRef data = CFDataCreate(kCFAllocatorDefault, rgba, (CFIndex)total);
  if (data == NULL) {
    CGColorSpaceRelease(cs);
    return NULL;
  }
  CGDataProviderRef provider = CGDataProviderCreateWithCFData(data);
  CGImageRef image = NULL;
  if (provider != NULL) {
    image = CGImageCreate(
        width, height, /*bitsPerComponent=*/8, /*bitsPerPixel=*/32,
        bytes_per_row, cs,
        (CGBitmapInfo)(kCGImageAlphaPremultipliedLast | kCGBitmapByteOrderDefault),
        provider, /*decode=*/NULL, /*shouldInterpolate=*/false,
        kCGRenderingIntentDefault);
    CGDataProviderRelease(provider);
  }
  CFRelease(data);
  CGColorSpaceRelease(cs);
  return image;
}

int ah_ocr_recognize(const uint8_t *rgba, size_t width, size_t height,
                     ah_ocr_observation_cb cb, void *ctx) {
  if (cb == NULL) {
    return -1;
  }
  @autoreleasepool {
    CGImageRef cg = ah_ocr_cgimage_from_rgba(rgba, width, height);
    if (cg == NULL) {
      return -2;
    }

    VNImageRequestHandler *handler =
        [[VNImageRequestHandler alloc] initWithCGImage:cg options:@{}];

    VNRecognizeTextRequest *request = [[VNRecognizeTextRequest alloc] init];
    request.recognitionLevel = VNRequestTextRecognitionLevelAccurate;
    // Keep the recognized glyphs faithful to what was drawn (no dictionary
    // rewrites), so the test's known words come back verbatim.
    request.usesLanguageCorrection = NO;

    NSError *error = nil;
    BOOL ok = [handler performRequests:@[ request ] error:&error];
    CGImageRelease(cg);
    if (!ok) {
      return -3;
    }

    for (VNRecognizedTextObservation *obs in request.results) {
      VNRecognizedText *top = [[obs topCandidates:1] firstObject];
      if (top == nil) {
        continue;
      }
      const char *utf8 = [top.string UTF8String];
      CGRect bb = obs.boundingBox; // normalized, bottom-left origin
      cb(ctx, utf8 != NULL ? utf8 : "", (double)top.confidence,
         (double)bb.origin.x, (double)bb.origin.y, (double)bb.size.width,
         (double)bb.size.height);
    }
    return 0;
  }
}

int ah_ocr_render_text(uint8_t *rgba, size_t width, size_t height,
                       const char *text, double origin_x, double origin_y,
                       double font_size, double *out_x, double *out_y,
                       double *out_w, double *out_h) {
  if (rgba == NULL || text == NULL || width == 0 || height == 0) {
    return -1;
  }
  @autoreleasepool {
    const size_t bytes_per_row = width * 4;
    CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
    if (cs == NULL) {
      return -2;
    }
    // A bitmap context BACKED BY the caller's buffer, so drawing composites over
    // any prior content and sequential calls accumulate.
    CGContextRef ctx = CGBitmapContextCreate(
        rgba, width, height, /*bitsPerComponent=*/8, bytes_per_row, cs,
        (CGBitmapInfo)(kCGImageAlphaPremultipliedLast | kCGBitmapByteOrderDefault));
    CGColorSpaceRelease(cs);
    if (ctx == NULL) {
      return -3;
    }

    NSString *str = [NSString stringWithUTF8String:text];
    if (str == nil) {
      CGContextRelease(ctx);
      return -4;
    }

    CTFontRef font = CTFontCreateWithName(CFSTR("Helvetica"), font_size, NULL);
    // Only the font is needed as a text attribute; the glyph color comes from the
    // context's fill color (set to opaque black below), which avoids pulling in
    // AppKit's NSColor just to build a foreground-color attribute.
    NSDictionary *fontAttrs =
        @{(__bridge NSString *)kCTFontAttributeName : (__bridge id)font};
    NSAttributedString *astr =
        [[NSAttributedString alloc] initWithString:str attributes:fontAttrs];
    CTLineRef line = CTLineCreateWithAttributedString(
        (__bridge CFAttributedStringRef)astr);

    CGFloat ascent = 0, descent = 0, leading = 0;
    double line_width =
        CTLineGetTypographicBounds(line, &ascent, &descent, &leading);

    // Draw opaque black glyphs. Core Graphics text is bottom-left origin: place
    // the baseline so the glyph TOP sits at top-left pixel `origin_y`.
    CGContextSetRGBFillColor(ctx, 0.0, 0.0, 0.0, 1.0);
    CGContextSetShouldAntialias(ctx, true);
    double baseline_y_cg = (double)height - (origin_y + (double)ascent);
    CGContextSetTextPosition(ctx, origin_x, baseline_y_cg);
    CTLineDraw(line, ctx);
    CGContextFlush(ctx);

    if (out_x) *out_x = origin_x;
    if (out_y) *out_y = origin_y;
    if (out_w) *out_w = line_width;
    if (out_h) *out_h = (double)ascent + (double)descent;

    CFRelease(line);
    CFRelease(font);
    CGContextRelease(ctx);
    return 0;
  }
}
