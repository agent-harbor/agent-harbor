/*
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M0.c Stage B, matrix item 3: is a fixture app launched in the created session
 * reachable through NSAccessibility?
 *
 * Milestone test pointer: just computer-use-macos-stage-b-session-viability
 *
 * Scope, stated precisely, because the milestone asks for "Appium/NSAccessibility"
 * and this probe only covers one of the two.
 * ---------------------------------------------------------------------------
 * Appium's Mac2 driver drives WebDriverAgentMac, an XCTest target, and XCTest
 * needs a full Xcode — not the Command Line Tools. The pinned base image
 * (ghcr.io/metacraft-labs/macos-tart-runner:tahoe-nix-v1) ships Command Line
 * Tools only, so the Mac2 driver cannot run there at all. What Mac2 ultimately
 * queries, though, is NSAccessibility via AXUIElement, and that *can* be
 * measured directly. This probe measures that layer, so the result is "the
 * accessibility surface Appium would read is reachable in this session",
 * not "Appium works here".
 *
 * Attribution matters as much as it does for capture: AXUIElement calls are
 * gated on kTCCServiceAccessibility, which TCC evaluates against the
 * responsible process. Run this as its own launchd job, signed with the
 * identity the image granted, or AXIsProcessTrusted() reports 0 and every
 * attribute read comes back kAXErrorAPIDisabled.
 *
 * Output lines:
 *   AX-TRUSTED=0|1                 whether the process holds Accessibility
 *   AX-TARGET-PID=<pid> (<name>)   the located fixture process, 0 if absent
 *   AX-APP-TITLE=<title>           the application element's AXTitle
 *   AX-WINDOWS rc=<err> count=<n>  window enumeration result
 *   AX <indent> role=… title=… value=…    one line per visited element
 *   AX-RESULT OK nodes=<n>         the tree was walked successfully
 *   AX-RESULT ERROR <reason>       and why it was not
 *
 * Usage: macos_stage_b_accessibility_probe [executable-name]   (default: fixture)
 */
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Foundation/Foundation.h>

/* Bounds so a pathological tree cannot turn a test into a hang. The fixture's
 * contract is a handful of controls, so these are generous. */
static const int kMaxDepth = 5;
static const int kMaxNodes = 200;

static NSString *CopyAttr(AXUIElementRef element, CFStringRef attribute) {
  CFTypeRef value = NULL;
  if (AXUIElementCopyAttributeValue(element, attribute, &value) ==
          kAXErrorSuccess &&
      value != NULL) {
    NSString *described = [NSString stringWithFormat:@"%@", (__bridge id)value];
    CFRelease(value);
    return described;
  }
  return nil;
}

static void Walk(AXUIElementRef element, int depth, int *nodes) {
  if (depth > kMaxDepth || *nodes >= kMaxNodes) return;

  NSString *role = CopyAttr(element, kAXRoleAttribute);
  NSString *title = CopyAttr(element, kAXTitleAttribute);
  NSString *value = CopyAttr(element, kAXValueAttribute);
  printf("AX%*s role=%s title=%s value=%s\n", depth * 2, "",
         role ? role.UTF8String : "?", title ? title.UTF8String : "-",
         value ? value.UTF8String : "-");
  (*nodes)++;

  CFTypeRef children = NULL;
  if (AXUIElementCopyAttributeValue(element, kAXChildrenAttribute, &children) ==
          kAXErrorSuccess &&
      children != NULL) {
    for (id child in (__bridge NSArray *)children)
      Walk((__bridge AXUIElementRef)child, depth + 1, nodes);
    CFRelease(children);
  }
}

int main(int argc, char **argv) {
  @autoreleasepool {
    NSString *wanted = [NSString
        stringWithUTF8String:(argc > 1 ? argv[1] : "fixture")];

    printf("AX-TRUSTED=%d\n", AXIsProcessTrusted() ? 1 : 0);

    pid_t pid = 0;
    for (NSRunningApplication *app in
         [[NSWorkspace sharedWorkspace] runningApplications]) {
      if ([app.executableURL.lastPathComponent isEqualToString:wanted]) {
        pid = app.processIdentifier;
        break;
      }
    }
    printf("AX-TARGET-PID=%d (%s)\n", pid, wanted.UTF8String);
    fflush(stdout);
    if (pid == 0) {
      /* NSWorkspace only sees applications registered with the window server,
       * so "not running" here also covers "running, but outside this session". */
      printf("AX-RESULT ERROR target-not-running-in-this-session\n");
      return 2;
    }

    AXUIElementRef app = AXUIElementCreateApplication(pid);
    NSString *title = CopyAttr(app, kAXTitleAttribute);
    printf("AX-APP-TITLE=%s\n", title ? title.UTF8String : "(nil)");

    CFTypeRef windows = NULL;
    AXError err =
        AXUIElementCopyAttributeValue(app, kAXWindowsAttribute, &windows);
    printf("AX-WINDOWS rc=%d count=%ld\n", err,
           windows ? (long)CFArrayGetCount(windows) : -1L);
    if (windows) CFRelease(windows);
    fflush(stdout);
    if (err != kAXErrorSuccess) {
      printf("AX-RESULT ERROR cannot-read-windows rc=%d\n", err);
      CFRelease(app);
      return 3;
    }

    int nodes = 0;
    Walk(app, 0, &nodes);
    printf("AX-RESULT OK nodes=%d\n", nodes);
    CFRelease(app);
  }
  return 0;
}
