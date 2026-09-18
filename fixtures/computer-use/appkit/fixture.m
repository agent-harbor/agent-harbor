// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// AppKit test fixture for computer-use accessibility testing (macOS).
//
// A single-file Objective-C application creating a login form with:
//   - Username and password fields with accessibility labels
//   - Login button, disabled button
//   - Status text that changes on form submission
//   - Cmd+S Save shortcut (for keyboard shortcut testing)
//
// Objective-C rather than Swift on purpose.  The fixture must build
// hermetically inside the repository dev shell, which pins the macOS SDK
// through Nix (SDKROOT/DEVELOPER_DIR) and ships clang, but cannot ship an
// Apple Swift toolchain (Apple's Swift compiler is not redistributable via
// nixpkgs).  Mixing the pinned Nix SDK with Xcode's /usr/bin/swiftc couples
// two independently versioned components and fails.  clang + the pinned SDK
// links against system frameworks only: no Xcode dependency, no SDK/compiler
// version coupling.
//
// The fixture is built as a minimal `.app` bundle, not as a bare executable.
// golden-contract.json requires the root accessibility node to be
// `role: "application", name: "Agent Harbor Test Fixture"`, and on macOS that
// name comes from LaunchServices, which only honours CFBundleName when the
// executable sits inside a real bundle layout.  See Info.plist for the
// measurements behind that statement.
//
// Build:
//   mkdir -p Fixture.app/Contents/MacOS
//   cp Info.plist Fixture.app/Contents/Info.plist
//   clang -o Fixture.app/Contents/MacOS/fixture fixture.m \
//       -framework Cocoa -fobjc-arc
// Run:
//   ./Fixture.app/Contents/MacOS/fixture

#import <Cocoa/Cocoa.h>

@interface FixtureDelegate : NSObject <NSApplicationDelegate>
@property (nonatomic, strong) NSWindow *window;
@property (nonatomic, strong) NSTextField *statusField;
@end

@implementation FixtureDelegate

// The status label's accessibility name must track its displayed text so the
// exposed tree keeps matching the golden contract ("Status: Ready").
- (void)setStatusText:(NSString *)text {
  self.statusField.stringValue = text;
  [self.statusField setAccessibilityLabel:text];
}

- (void)applicationDidFinishLaunching:(NSNotification *)notification {
  // Window
  self.window =
      [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 480, 360)
                                  styleMask:(NSWindowStyleMaskTitled |
                                             NSWindowStyleMaskClosable |
                                             NSWindowStyleMaskResizable)
                                    backing:NSBackingStoreBuffered
                                      defer:NO];
  self.window.title = @"Agent Harbor Test Fixture";
  [self.window center];

  NSView *contentView =
      [[NSView alloc] initWithFrame:self.window.contentView.bounds];
  contentView.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
  self.window.contentView = contentView;

  CGFloat y = 300;

  // Username label + field
  NSTextField *usernameLabel = [NSTextField labelWithString:@"Username"];
  usernameLabel.frame = NSMakeRect(20, y, 100, 24);
  [usernameLabel setAccessibilityLabel:@"Username Label"];
  [contentView addSubview:usernameLabel];
  y -= 30;

  NSTextField *usernameField =
      [[NSTextField alloc] initWithFrame:NSMakeRect(20, y, 200, 24)];
  usernameField.placeholderString = @"Username";
  [usernameField setAccessibilityLabel:@"Username"];
  [contentView addSubview:usernameField];
  y -= 40;

  // Password label + field
  NSTextField *passwordLabel = [NSTextField labelWithString:@"Password"];
  passwordLabel.frame = NSMakeRect(20, y, 100, 24);
  [passwordLabel setAccessibilityLabel:@"Password Label"];
  [contentView addSubview:passwordLabel];
  y -= 30;

  NSSecureTextField *passwordField =
      [[NSSecureTextField alloc] initWithFrame:NSMakeRect(20, y, 200, 24)];
  passwordField.placeholderString = @"Password";
  [passwordField setAccessibilityLabel:@"Password"];
  [contentView addSubview:passwordField];
  y -= 40;

  // Login button
  NSButton *loginButton = [NSButton buttonWithTitle:@"Login"
                                             target:self
                                             action:@selector(loginClicked)];
  loginButton.frame = NSMakeRect(20, y, 100, 32);
  [loginButton setAccessibilityLabel:@"Login"];
  [contentView addSubview:loginButton];

  // Disabled button
  NSButton *disabledButton = [NSButton buttonWithTitle:@"Disabled Action"
                                                target:nil
                                                action:nil];
  disabledButton.frame = NSMakeRect(130, y, 130, 32);
  disabledButton.enabled = NO;
  [disabledButton setAccessibilityLabel:@"Disabled Action"];
  [contentView addSubview:disabledButton];
  y -= 40;

  // Status text
  self.statusField = [NSTextField labelWithString:@"Status: Ready"];
  self.statusField.frame = NSMakeRect(20, y, 300, 24);
  [self setStatusText:@"Status: Ready"];
  [contentView addSubview:self.statusField];

  [self.window makeKeyAndOrderFront:nil];

  // Save menu item with Cmd+S shortcut
  NSMenu *mainMenu = [[NSMenu alloc] init];
  NSMenuItem *fileMenuItem = [[NSMenuItem alloc] init];
  [mainMenu addItem:fileMenuItem];
  NSMenu *fileMenu = [[NSMenu alloc] initWithTitle:@"File"];
  NSMenuItem *saveItem = [[NSMenuItem alloc] initWithTitle:@"Save"
                                                   action:@selector(saveAction)
                                            keyEquivalent:@"s"];
  [fileMenu addItem:saveItem];
  fileMenuItem.submenu = fileMenu;
  NSApplication.sharedApplication.mainMenu = mainMenu;
}

// Request that an assistive application speak `text` (M3.b2).
//
// This is the *only* macOS mechanism by which an application can put a string
// into the screen reader's mouth, and it is what the M3.b2 notification
// fallback observes: `NSAccessibilityAnnouncementRequestedNotification`
// carries the string under `NSAccessibilityAnnouncementKey`, and an
// `AXObserver` created with `AXObserverCreateWithInfoCallback` receives it as
// `kAXAnnouncementKey`.
//
// Two details are load-bearing rather than decorative:
//
//   * it is posted for the *application* element, which is what
//     NSAccessibilityConstants.h says to do ("This notification should be
//     posted for the application element") and what the observer registers on;
//   * NSAccessibilityPriorityKey is required for this notification, not
//     optional, so it is always supplied.
//
// Nothing here changes the exposed accessibility tree, which is why the
// fixture's golden contract is untouched by this addition.
- (void)announce:(NSString *)text {
  NSAccessibilityPostNotificationWithUserInfo(
      NSApplication.sharedApplication,
      NSAccessibilityAnnouncementRequestedNotification, @{
        NSAccessibilityAnnouncementKey : text,
        NSAccessibilityPriorityKey : @(NSAccessibilityPriorityHigh),
      });
}

- (void)loginClicked {
  [self setStatusText:@"Status: Logged in"];
  // Classifies as `label` under the shared classifier, giving the fallback a
  // third reachable kind.
  [self announce:@"Login button activated"];
}

- (void)saveAction {
  [self setStatusText:@"Status: Saved"];

  // Two announcements from one keyboard-reachable trigger (Cmd+S), chosen so
  // that a capture that measures nothing cannot pass:
  //
  //   * they classify into two *different* kinds (`alert`, then
  //     `announcement`), so a tap that hardcoded one kind fails; and
  //   * the first carries a C0 control character and doubled spaces, so the
  //     "normalized utterance" the milestone asks about is a real assertion
  //     rather than an identity — the observed text must be
  //     "Alert: changes were saved", not the bytes posted here.
  [self announce:@"Alert:\001  changes  were saved"];
  [self announce:@"Agent Harbor announcement fallback online"];
}

- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)sender {
  return YES;
}

@end

int main(int argc, const char *argv[]) {
  @autoreleasepool {
    // The application node's name comes from CFBundleName in
    // Fixture.app/Contents/Info.plist; nothing here can set it (see the
    // comment at the top of this file).
    //
    // The Regular activation policy is what gives the process a menu bar and a
    // foreground accessibility application element.  Measured on macOS 26.5 /
    // arm64 (against the Nix-pinned macOS 15.5 SDK), the bundle already
    // launches Regular without this call, but it is kept explicit so the
    // fixture does not silently depend on that default.
    NSApplication *app = NSApplication.sharedApplication;
    [app setActivationPolicy:NSApplicationActivationPolicyRegular];

    FixtureDelegate *delegate = [[FixtureDelegate alloc] init];
    app.delegate = delegate;
    [app run];
  }
  return 0;
}
