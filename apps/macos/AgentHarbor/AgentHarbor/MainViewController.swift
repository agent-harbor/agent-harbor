//
//  MainViewController.swift
//  AgentHarbor
//

import Cocoa

// Import SystemExtensions only if available (macOS 10.15+)
#if canImport(SystemExtensions)
import SystemExtensions
#endif

class MainViewController: NSViewController {

    private let statusLabel = NSTextField(labelWithString: "Agent Harbor")
    private let extensionStatusLabel = NSTextField(labelWithString: "Extension Status: Checking...")
    private let infoScrollView = NSScrollView()
    private let infoTextView = NSTextView()
    private let approveButton = NSButton(title: "Open Settings to Approve", target: nil, action: nil)
    private let retryButton = NSButton(title: "Retry Activation", target: nil, action: nil)

    override func loadView() {
        let view = NSView(frame: NSRect(x: 0, y: 0, width: 800, height: 600))
        self.view = view
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        setupUI()
        checkExtensionStatus()
        observeStatusNotifications()
    }

    private func setupUI() {
        statusLabel.font = NSFont.systemFont(ofSize: 24, weight: .bold)
        statusLabel.alignment = .center
        statusLabel.translatesAutoresizingMaskIntoConstraints = false

        extensionStatusLabel.font = NSFont.systemFont(ofSize: 14)
        extensionStatusLabel.alignment = .center
        extensionStatusLabel.translatesAutoresizingMaskIntoConstraints = false

        // Setup text view with proper scroll view for selection to work
        infoTextView.isEditable = false
        infoTextView.isSelectable = true
        infoTextView.isRichText = false
        infoTextView.font = NSFont.systemFont(ofSize: 13)
        infoTextView.textColor = .labelColor
        infoTextView.backgroundColor = .clear
        infoTextView.string = """
        Agent Harbor macOS Application

        This application hosts system extensions for the Agent Harbor platform,
        including filesystem extensions for AgentHarborFS.
        """

        infoScrollView.documentView = infoTextView
        infoScrollView.hasVerticalScroller = true
        infoScrollView.hasHorizontalScroller = false
        infoScrollView.autohidesScrollers = true
        infoScrollView.borderType = .noBorder
        infoScrollView.backgroundColor = .clear
        infoScrollView.translatesAutoresizingMaskIntoConstraints = false

        view.addSubview(statusLabel)
        view.addSubview(extensionStatusLabel)
        view.addSubview(infoScrollView)
        view.addSubview(approveButton)
        view.addSubview(retryButton)

        NSLayoutConstraint.activate([
            statusLabel.topAnchor.constraint(equalTo: view.topAnchor, constant: 50),
            statusLabel.centerXAnchor.constraint(equalTo: view.centerXAnchor),

            extensionStatusLabel.topAnchor.constraint(equalTo: statusLabel.bottomAnchor, constant: 20),
            extensionStatusLabel.centerXAnchor.constraint(equalTo: view.centerXAnchor),

            infoScrollView.topAnchor.constraint(equalTo: extensionStatusLabel.bottomAnchor, constant: 40),
            infoScrollView.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 50),
            infoScrollView.trailingAnchor.constraint(equalTo: view.trailingAnchor, constant: -50),
            infoScrollView.bottomAnchor.constraint(equalTo: view.bottomAnchor, constant: -50)
        ])

        approveButton.target = self
        approveButton.action = #selector(openSettingsToFSKitPane)
        approveButton.translatesAutoresizingMaskIntoConstraints = false
        approveButton.isHidden = true

        retryButton.target = self
        retryButton.action = #selector(requestActivation)
        retryButton.translatesAutoresizingMaskIntoConstraints = false
        retryButton.isHidden = true

        NSLayoutConstraint.activate([
            approveButton.topAnchor.constraint(equalTo: extensionStatusLabel.bottomAnchor, constant: 8),
            approveButton.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            retryButton.topAnchor.constraint(equalTo: approveButton.bottomAnchor, constant: 8),
            retryButton.centerXAnchor.constraint(equalTo: view.centerXAnchor)
        ])
    }

    private func checkExtensionStatus() {
        updateExtensionStatus()

        // Set up periodic status checking
        Timer.scheduledTimer(withTimeInterval: 5.0, repeats: true) { [weak self] _ in
            self?.updateExtensionStatus()
        }
    }

    private func updateExtensionStatus() {
        // FSKit extensions should be in Contents/Extensions/ (macOS 15+)
        // Legacy system extensions are in Contents/PlugIns/
        let extensionName = "AgentHarborFSKitExtension.appex"

        // Try Extensions/ first (correct location for FSKit)
        var extensionURL: URL?
        var foundLocation = ""

        let bundleURL = Bundle.main.bundleURL
        let extensionsURL = bundleURL.appendingPathComponent("Contents/Extensions").appendingPathComponent(extensionName)
        if FileManager.default.fileExists(atPath: extensionsURL.path) {
            extensionURL = extensionsURL
            foundLocation = "Contents/Extensions/"
        } else if let plugInsURL = Bundle.main.builtInPlugInsURL?.appendingPathComponent(extensionName),
                  FileManager.default.fileExists(atPath: plugInsURL.path) {
            extensionURL = plugInsURL
            foundLocation = "Contents/PlugIns/"
        }

        if extensionURL != nil {
            // Extension bundle exists - it will be automatically registered by the system
            DispatchQueue.main.async {
                self.extensionStatusLabel.stringValue = "Extension Status: Available"
                self.updateInfoText(withSuccess: """
                Extension bundle found at:
                \(foundLocation)\(extensionName)

                If the extension is disabled in System Settings, click the button below to approve and enable it.
                """)
                self.approveButton.isHidden = false
                self.retryButton.isHidden = false
            }
        } else {
            // Extension not found - provide detailed error for debugging
            let searchPaths = """
            Searched locations:
            - \(bundleURL.path)/Contents/Extensions/\(extensionName)
            - \(bundleURL.path)/Contents/PlugIns/\(extensionName)
            """

            DispatchQueue.main.async {
                self.extensionStatusLabel.stringValue = "Extension Status: Not Found"
                self.updateInfoText(withError: """
                ❌ Extension bundle not found in app bundle

                \(searchPaths)

                This indicates a build issue. Please rebuild the app using:
                  just build-agent-harbor
                """)
                self.approveButton.isHidden = true
                self.retryButton.isHidden = true
            }
        }
    }


    private func updateInfoText(withError error: String) {
        infoTextView.string = """
        Agent Harbor macOS Application

        This application hosts system extensions for the Agent Harbor platform,
        including filesystem extensions for AgentHarborFS.

        Status:
        \(error)
        """
    }

    private func updateInfoText(withSuccess message: String) {
        infoTextView.string = """
        Agent Harbor macOS Application

        This application hosts system extensions for the Agent Harbor platform,
        including filesystem extensions for AgentHarborFS.

        \(message)
        """
    }

    private func observeStatusNotifications() {
        NotificationCenter.default.addObserver(forName: .awSystemExtensionNeedsUserApproval, object: nil, queue: .main) { [weak self] _ in
            self?.approveButton.isHidden = false
        }
        NotificationCenter.default.addObserver(forName: .awSystemExtensionStatusChanged, object: nil, queue: .main) { [weak self] note in
            if let status = note.userInfo?["status"] as? String {
                self?.extensionStatusLabel.stringValue = "Extension Status: \(status)"
                self?.approveButton.isHidden = (status == "Enabled")
            }
        }
    }

    @objc private func openSettingsToFSKitPane() {
        // macOS 15 File System Extensions pane deep link
        // x-apple.systempreferences:com.apple.ExtensionsPreferences?extensionPointIdentifier=com.apple.fskit.fsmodule
        let urlString = "x-apple.systempreferences:com.apple.ExtensionsPreferences?extensionPointIdentifier=com.apple.fskit.fsmodule"
        if let url = URL(string: urlString) {
            NSWorkspace.shared.open(url)
        } else {
            NSSound.beep()
        }
    }

    @objc private func requestActivation() {
        NotificationCenter.default.post(name: .awRequestSystemExtensionActivation, object: nil)
    }
}