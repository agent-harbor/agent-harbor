// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// AppKit test fixture for computer-use accessibility testing (macOS).
//
// A single-file Swift application creating a login form with:
//   - Username and password fields with accessibility labels
//   - Login button, disabled button
//   - Status text that changes on form submission
//   - Cmd+S Save shortcut (for keyboard shortcut testing)
//
// Build:  swiftc -o fixture fixture.swift -framework Cocoa
// Run:    ./fixture

import Cocoa

class FixtureDelegate: NSObject, NSApplicationDelegate {
    var window: NSWindow!
    var statusField: NSTextField!

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Window
        window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 480, height: 360),
            styleMask: [.titled, .closable, .resizable],
            backing: .buffered,
            defer: false
        )
        window.title = "Agent Harbor Test Fixture"
        window.center()

        let contentView = NSView(frame: window.contentView!.bounds)
        contentView.autoresizingMask = [.width, .height]
        window.contentView = contentView

        var y: CGFloat = 300

        // Username label + field
        let usernameLabel = NSTextField(labelWithString: "Username")
        usernameLabel.frame = NSRect(x: 20, y: y, width: 100, height: 24)
        usernameLabel.setAccessibilityLabel("Username Label")
        contentView.addSubview(usernameLabel)
        y -= 30

        let usernameField = NSTextField(frame: NSRect(x: 20, y: y, width: 200, height: 24))
        usernameField.placeholderString = "Username"
        usernameField.setAccessibilityLabel("Username")
        contentView.addSubview(usernameField)
        y -= 40

        // Password label + field
        let passwordLabel = NSTextField(labelWithString: "Password")
        passwordLabel.frame = NSRect(x: 20, y: y, width: 100, height: 24)
        passwordLabel.setAccessibilityLabel("Password Label")
        contentView.addSubview(passwordLabel)
        y -= 30

        let passwordField = NSSecureTextField(frame: NSRect(x: 20, y: y, width: 200, height: 24))
        passwordField.placeholderString = "Password"
        passwordField.setAccessibilityLabel("Password")
        contentView.addSubview(passwordField)
        y -= 40

        // Login button
        let loginButton = NSButton(title: "Login", target: self, action: #selector(loginClicked))
        loginButton.frame = NSRect(x: 20, y: y, width: 100, height: 32)
        loginButton.setAccessibilityLabel("Login")
        contentView.addSubview(loginButton)

        // Disabled button
        let disabledButton = NSButton(title: "Disabled Action", target: nil, action: nil)
        disabledButton.frame = NSRect(x: 130, y: y, width: 130, height: 32)
        disabledButton.isEnabled = false
        disabledButton.setAccessibilityLabel("Disabled Action")
        contentView.addSubview(disabledButton)
        y -= 40

        // Status text
        statusField = NSTextField(labelWithString: "Status: Ready")
        statusField.frame = NSRect(x: 20, y: y, width: 300, height: 24)
        statusField.setAccessibilityLabel("Status")
        contentView.addSubview(statusField)

        window.makeKeyAndOrderFront(nil)

        // Save menu item with Cmd+S shortcut
        let mainMenu = NSMenu()
        let fileMenuItem = NSMenuItem()
        mainMenu.addItem(fileMenuItem)
        let fileMenu = NSMenu(title: "File")
        let saveItem = NSMenuItem(
            title: "Save",
            action: #selector(saveAction),
            keyEquivalent: "s"
        )
        fileMenu.addItem(saveItem)
        fileMenuItem.submenu = fileMenu
        NSApplication.shared.mainMenu = mainMenu
    }

    @objc func loginClicked() {
        statusField.stringValue = "Status: Logged in"
    }

    @objc func saveAction() {
        statusField.stringValue = "Status: Saved"
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        return true
    }
}

let app = NSApplication.shared
let delegate = FixtureDelegate()
app.delegate = delegate
app.run()
