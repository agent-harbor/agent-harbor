//
//  CLISymlinkHelper.swift
//  AgentHarbor
//
//  First-launch helper that creates /usr/local/bin/ah symlink with user consent.
//
//  When the app launches for the first time, this helper:
//    1. Checks if /usr/local/bin/ah already exists
//    2. If not, shows a dialog asking user permission to create the symlink
//    3. Uses osascript with administrator privileges to create the symlink
//    4. Stores preference to not ask again
//
//  This enables users to run `ah` commands from any terminal after installing
//  the app to /Applications.
//
//  See: specs/Public/Packaging.status.org (M7: macOS DMG Assembly)
//

import Cocoa

/// Helper class for managing CLI symlink creation on first launch
class CLISymlinkHelper {

    // UserDefaults keys for tracking symlink setup state
    private static let hasAskedAboutSymlinkKey = "CLISymlinkHelper.hasAskedAboutSymlink"
    private static let userDeclinedSymlinkKey = "CLISymlinkHelper.userDeclinedSymlink"

    /// Path where the symlink should be created
    static let symlinkPath = "/usr/local/bin/ah"

    /// Path to the CLI binary inside the app bundle
    static var cliBinaryPath: String? {
        // The CLI binary is at Contents/Resources/cli/ah inside the app bundle
        guard let bundlePath = Bundle.main.bundlePath as String? else {
            return nil
        }
        return "\(bundlePath)/Contents/Resources/cli/ah"
    }

    /// Check if this is the first launch and prompt for symlink creation if appropriate
    static func checkAndPromptForSymlink() {
        // Skip if we've already asked and user declined
        if UserDefaults.standard.bool(forKey: userDeclinedSymlinkKey) {
            print("CLISymlinkHelper: User previously declined symlink creation")
            return
        }

        // Skip if symlink already exists and points to our binary
        if symlinkExists() {
            print("CLISymlinkHelper: Symlink already exists at \(symlinkPath)")
            markAsAsked()
            return
        }

        // Skip if CLI binary doesn't exist in the bundle
        guard let cliPath = cliBinaryPath, FileManager.default.fileExists(atPath: cliPath) else {
            print("CLISymlinkHelper: CLI binary not found in app bundle")
            return
        }

        // Skip if we've already asked
        if UserDefaults.standard.bool(forKey: hasAskedAboutSymlinkKey) {
            print("CLISymlinkHelper: Already asked about symlink (user may have cancelled)")
            return
        }

        // Verify app is running from /Applications (required for system extensions to work)
        if !isRunningFromApplications() {
            print("CLISymlinkHelper: App not running from /Applications, skipping symlink prompt")
            return
        }

        // Show the permission dialog
        promptForSymlinkCreation(cliPath: cliPath)
    }

    /// Check if the symlink already exists
    private static func symlinkExists() -> Bool {
        let fileManager = FileManager.default

        // Check if the path exists
        guard fileManager.fileExists(atPath: symlinkPath) else {
            return false
        }

        // Check if it's a symlink
        var isDir: ObjCBool = false
        if fileManager.fileExists(atPath: symlinkPath, isDirectory: &isDir) {
            // Try to read the symlink destination
            do {
                let destination = try fileManager.destinationOfSymbolicLink(atPath: symlinkPath)
                print("CLISymlinkHelper: Existing symlink points to: \(destination)")
                return true
            } catch {
                // Not a symlink, but something exists there
                print("CLISymlinkHelper: Path exists but is not a symlink")
                return true
            }
        }

        return false
    }

    /// Check if the app is running from /Applications
    private static func isRunningFromApplications() -> Bool {
        guard let bundlePath = Bundle.main.bundlePath as String? else {
            return false
        }
        return bundlePath.hasPrefix("/Applications/")
    }

    /// Mark that we've asked about the symlink
    private static func markAsAsked() {
        UserDefaults.standard.set(true, forKey: hasAskedAboutSymlinkKey)
    }

    /// Mark that user declined symlink creation
    private static func markAsDeclined() {
        UserDefaults.standard.set(true, forKey: userDeclinedSymlinkKey)
    }

    /// Show dialog asking user permission to create the symlink
    private static func promptForSymlinkCreation(cliPath: String) {
        let alert = NSAlert()
        alert.messageText = "Add Command Line Tool?"
        alert.informativeText = """
            Would you like to add the 'ah' command to your terminal?

            This will create a symlink at:
            \(symlinkPath)

            You'll be asked for your password to create this symlink in /usr/local/bin.

            You can skip this and run the command manually later:
            \(cliPath)
            """
        alert.alertStyle = .informational
        alert.addButton(withTitle: "Add Command")
        alert.addButton(withTitle: "Not Now")
        alert.addButton(withTitle: "Don't Ask Again")

        // Set the first button as the default (highlighted)
        alert.buttons[0].keyEquivalent = "\r"

        let response = alert.runModal()

        switch response {
        case .alertFirstButtonReturn:
            // User clicked "Add Command"
            markAsAsked()
            createSymlink(cliPath: cliPath)

        case .alertSecondButtonReturn:
            // User clicked "Not Now" - we'll ask again next launch
            print("CLISymlinkHelper: User clicked 'Not Now'")

        case .alertThirdButtonReturn:
            // User clicked "Don't Ask Again"
            markAsDeclined()
            print("CLISymlinkHelper: User clicked 'Don't Ask Again'")

        default:
            print("CLISymlinkHelper: Unknown response")
        }
    }

    /// Create the symlink using osascript with administrator privileges
    private static func createSymlink(cliPath: String) {
        // Build the shell command to create the symlink
        // We need to:
        // 1. Create /usr/local/bin if it doesn't exist
        // 2. Remove any existing file/symlink at the target path
        // 3. Create the new symlink
        let shellCommand = """
            mkdir -p /usr/local/bin && \\
            rm -f '\(symlinkPath)' && \\
            ln -sf '\(cliPath)' '\(symlinkPath)'
            """

        // Escape the shell command for AppleScript
        let escapedCommand = shellCommand
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")

        // Use osascript to run with admin privileges
        // This will prompt the user for their password via the standard macOS auth dialog
        let appleScript = """
            do shell script "\(escapedCommand)" with administrator privileges
            """

        print("CLISymlinkHelper: Running AppleScript to create symlink...")

        // Execute the AppleScript
        var error: NSDictionary?
        if let scriptObject = NSAppleScript(source: appleScript) {
            let output = scriptObject.executeAndReturnError(&error)

            if let error = error {
                print("CLISymlinkHelper: AppleScript error: \(error)")

                // Show error alert if the user didn't just cancel
                let errorNumber = error["NSAppleScriptErrorNumber"] as? Int ?? 0
                if errorNumber != -128 { // -128 is "user cancelled"
                    showErrorAlert(error: error)
                } else {
                    print("CLISymlinkHelper: User cancelled admin authentication")
                }
            } else {
                print("CLISymlinkHelper: Symlink created successfully")
                print("CLISymlinkHelper: Output: \(output.stringValue ?? "(none)")")
                showSuccessAlert()
            }
        } else {
            print("CLISymlinkHelper: Failed to create NSAppleScript")
        }
    }

    /// Show success alert after symlink creation
    private static func showSuccessAlert() {
        let alert = NSAlert()
        alert.messageText = "Command Line Tool Added"
        alert.informativeText = """
            The 'ah' command is now available in your terminal.

            Open a new terminal window and try:
              ah --help
            """
        alert.alertStyle = .informational
        alert.addButton(withTitle: "OK")
        alert.runModal()
    }

    /// Show error alert if symlink creation failed
    private static func showErrorAlert(error: NSDictionary) {
        let errorMessage = error["NSAppleScriptErrorMessage"] as? String ?? "Unknown error"

        let alert = NSAlert()
        alert.messageText = "Failed to Add Command"
        alert.informativeText = """
            Could not create the command line symlink:
            \(errorMessage)

            You can create it manually by running:
            sudo ln -sf "\(cliBinaryPath ?? "path/to/ah")" \(symlinkPath)
            """
        alert.alertStyle = .warning
        alert.addButton(withTitle: "OK")
        alert.runModal()
    }

    /// Reset the helper state (for testing)
    static func resetState() {
        UserDefaults.standard.removeObject(forKey: hasAskedAboutSymlinkKey)
        UserDefaults.standard.removeObject(forKey: userDeclinedSymlinkKey)
    }
}
