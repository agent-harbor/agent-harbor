// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//
// activate-system-extension: Minimal CLI utility to activate macOS system extensions
//
// Usage: activate-system-extension <bundle-identifier>
//
// This utility submits an activation request to OSSystemExtensionManager for the
// specified system extension bundle identifier. It handles the delegate callbacks
// and exits with an appropriate status code.
//
// Exit codes:
//   0 - Success (extension activated or already active)
//   1 - Invalid arguments
//   2 - Activation request failed
//   3 - User cancelled or denied authorization
//

#import <Foundation/Foundation.h>
#import <SystemExtensions/SystemExtensions.h>

// MARK: - Delegate Implementation

@interface SystemExtensionActivator : NSObject <OSSystemExtensionRequestDelegate>
@property (nonatomic, assign) BOOL requestCompleted;
@property (nonatomic, assign) int exitCode;
@end

@implementation SystemExtensionActivator

- (instancetype)init {
    self = [super init];
    if (self) {
        _requestCompleted = NO;
        _exitCode = 0;
    }
    return self;
}

// Called when the extension request needs user approval
- (OSSystemExtensionReplacementAction)request:(OSSystemExtensionRequest *)request
                  actionForReplacingExtension:(OSSystemExtensionProperties *)existing
                                withExtension:(OSSystemExtensionProperties *)extension {
    NSLog(@"Extension replacement requested: %@ -> %@", existing.bundleShortVersion, extension.bundleShortVersion);
    // Allow replacement (upgrade) by default
    return OSSystemExtensionReplacementActionReplace;
}

// Called when the request completes successfully
- (void)requestDidFinish:(OSSystemExtensionRequest *)request {
    NSLog(@"System extension activation request completed successfully");
    self.requestCompleted = YES;
    self.exitCode = 0;
    CFRunLoopStop(CFRunLoopGetCurrent());
}

// Called when the request fails
- (void)request:(OSSystemExtensionRequest *)request didFailWithError:(NSError *)error {
    // Check if this is a "user cancelled" error
    if (error.code == OSSystemExtensionErrorAuthorizationRequired) {
        NSLog(@"System extension activation requires authorization (user may have cancelled)");
        self.exitCode = 3;
    } else if (error.code == OSSystemExtensionErrorRequestCanceled) {
        NSLog(@"System extension activation cancelled by user");
        self.exitCode = 3;
    } else {
        NSLog(@"System extension activation failed: %@", error.localizedDescription);
        self.exitCode = 2;
    }
    self.requestCompleted = YES;
    CFRunLoopStop(CFRunLoopGetCurrent());
}

// Called when the extension will be activated (awaiting user approval)
- (void)request:(OSSystemExtensionRequest *)request
        didFinishWithResult:(OSSystemExtensionRequestResult)result {
    switch (result) {
        case OSSystemExtensionRequestCompleted:
            NSLog(@"Extension activation completed");
            break;
        case OSSystemExtensionRequestWillCompleteAfterReboot:
            NSLog(@"Extension will complete after reboot");
            break;
    }
}

// Called when the request needs user approval (informational only)
- (void)requestNeedsUserApproval:(OSSystemExtensionRequest *)request {
    NSLog(@"System extension activation requires user approval");
    NSLog(@"Please approve the extension in the system dialog");
}

@end

// MARK: - Main

int main(int argc, const char * argv[]) {
    @autoreleasepool {
        // Validate arguments
        if (argc != 2) {
            fprintf(stderr, "Usage: %s <bundle-identifier>\n", argv[0]);
            fprintf(stderr, "Example: %s com.agentharbor.AgentHarbor.AgentHarborFS\n", argv[0]);
            return 1;
        }

        NSString *bundleIdentifier = [NSString stringWithUTF8String:argv[1]];

        NSLog(@"Requesting activation for system extension: %@", bundleIdentifier);

        // Create delegate
        SystemExtensionActivator *activator = [[SystemExtensionActivator alloc] init];

        // Create activation request
        OSSystemExtensionRequest *request = [OSSystemExtensionRequest
            activationRequestForExtension:bundleIdentifier
            queue:dispatch_get_main_queue()];

        request.delegate = activator;

        // Submit the request
        [[OSSystemExtensionManager sharedManager] submitRequest:request];

        NSLog(@"Activation request submitted, waiting for response...");

        // Run the event loop until the delegate signals completion
        // Timeout after 60 seconds in case something goes wrong
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(60.0 * NSEC_PER_SEC)),
                      dispatch_get_main_queue(), ^{
            if (!activator.requestCompleted) {
                NSLog(@"Timeout waiting for activation response");
                activator.exitCode = 2;
                CFRunLoopStop(CFRunLoopGetCurrent());
            }
        });

        CFRunLoopRun();

        NSLog(@"Exiting with code: %d", activator.exitCode);
        return activator.exitCode;
    }
}
