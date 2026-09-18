/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.c Stage B, matrix item 4: does screen capture work?
 *
 * Milestone test pointer: just computer-use-macos-stage-b-session-viability
 *
 * Why this exists rather than a `screencapture(1)` call.
 * -----------------------------------------------------
 * M0.d measured `screencapture(1)` failing with exit 1 and
 *
 *     could not create image from display
 *
 * and read that as "a --no-graphics guest has no display at all". That reading
 * is wrong, and this probe is the instrument that shows why. `screencapture(1)`
 * prints that one string for *every* failure to obtain a frame, including a
 * plain TCC refusal, so the message cannot distinguish "there is no display"
 * from "you may not look at it". ScreenCaptureKit, which is what the CLI sits
 * on since macOS 15, reports the two apart: a refusal comes back as
 * SCStreamErrorDomain code -3801, "The user declined TCCs for application,
 * window, display capture", while a genuinely display-less system would fail to
 * enumerate any SCDisplay.
 *
 * What the probe prints, and what each line means:
 *
 *   SCK-RESULT ERROR domain=… code=… msg=…   the capture was refused or failed;
 *                                            code -3801 is specifically TCC
 *   SCK-RESULT OK displays=N windows=N apps=N   shareable content enumerated
 *   SCK-DISPLAY id=… WxH                     one line per display that exists
 *   SHOT-RESULT OK WxH written=1 path=…      a real frame reached a real PNG
 *   SHOT-RESULT TIMEOUT                      the callback never fired at all,
 *                                            which is what happens outside an
 *                                            Aqua session: not a refusal, not a
 *                                            missing display, just silence
 *
 * The TIMEOUT case is the load-bearing one for Stage B. Run from a system
 * LaunchDaemon — no GUI session — this binary times out even when it carries a
 * grant that works. Run from a LaunchAgent inside an Aqua session, the very
 * same signed binary writes a PNG. That difference is the whole finding: the
 * Aqua session is the discriminator, not the display and not the grant alone.
 *
 * TCC attributes a decision to the responsible process, so this must be run as
 * its own launchd job and must be signed with the identity the image granted
 * kTCCServiceScreenCapture to. Run as an ordinary SSH child it is attributed to
 * sshd instead and is refused with -3801.
 *
 * Usage: macos_stage_b_screencapture_probe [output.png]
 *        With no argument it only enumerates (SCK-RESULT) and does not capture.
 */
#import <CoreImage/CoreImage.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

/* Bounded so a hung callback still produces a verdict line rather than a job
 * that launchd reaps with no output and no explanation. */
static const int kTimeoutSeconds = 30;

int main(int argc, char **argv) {
  @autoreleasepool {
    const char *out = argc > 1 ? argv[1] : NULL;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);

    [SCShareableContent
        getShareableContentWithCompletionHandler:^(SCShareableContent *content,
                                                   NSError *error) {
          if (error || content == nil) {
            printf("SCK-RESULT ERROR domain=%s code=%ld msg=%s\n",
                   error ? error.domain.UTF8String : "(nil)",
                   error ? (long)error.code : 0L,
                   error ? error.localizedDescription.UTF8String : "no content");
            fflush(stdout);
            dispatch_semaphore_signal(done);
            return;
          }

          printf("SCK-RESULT OK displays=%lu windows=%lu apps=%lu\n",
                 (unsigned long)content.displays.count,
                 (unsigned long)content.windows.count,
                 (unsigned long)content.applications.count);
          for (SCDisplay *display in content.displays)
            printf("  SCK-DISPLAY id=%u %ldx%ld\n", display.displayID,
                   (long)display.width, (long)display.height);
          fflush(stdout);

          if (out == NULL || content.displays.count == 0) {
            dispatch_semaphore_signal(done);
            return;
          }

          SCDisplay *display = content.displays.firstObject;
          SCContentFilter *filter =
              [[SCContentFilter alloc] initWithDisplay:display
                                      excludingWindows:@[]];
          SCStreamConfiguration *config = [SCStreamConfiguration new];
          config.width = display.width;
          config.height = display.height;

          [SCScreenshotManager
              captureImageWithFilter:filter
                       configuration:config
                   completionHandler:^(CGImageRef image, NSError *captureError) {
                     if (captureError || image == NULL) {
                       printf("SHOT-RESULT ERROR %s\n",
                              captureError
                                  ? captureError.localizedDescription.UTF8String
                                  : "nil image");
                       fflush(stdout);
                       dispatch_semaphore_signal(done);
                       return;
                     }
                     NSURL *url = [NSURL
                         fileURLWithPath:[NSString stringWithUTF8String:out]];
                     CGImageDestinationRef dest = CGImageDestinationCreateWithURL(
                         (__bridge CFURLRef)url, CFSTR("public.png"), 1, NULL);
                     bool written = false;
                     if (dest) {
                       CGImageDestinationAddImage(dest, image, NULL);
                       written = CGImageDestinationFinalize(dest);
                       CFRelease(dest);
                     }
                     printf("SHOT-RESULT OK %zux%zu written=%d path=%s\n",
                            CGImageGetWidth(image), CGImageGetHeight(image),
                            written ? 1 : 0, out);
                     fflush(stdout);
                     dispatch_semaphore_signal(done);
                   }];
        }];

    if (dispatch_semaphore_wait(
            done, dispatch_time(DISPATCH_TIME_NOW,
                                (int64_t)kTimeoutSeconds * NSEC_PER_SEC)) != 0) {
      /* No Aqua session: ScreenCaptureKit never calls back at all. */
      printf("SHOT-RESULT TIMEOUT callback-never-fired after=%ds\n",
             kTimeoutSeconds);
      fflush(stdout);
    }
  }
  return 0;
}
