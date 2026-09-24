# AH CLI: Desktop Automation and Accessibility

[← Back to CLI Overview](README.md)

---

## Desktop Automation (`ah desktop ...`)

CLI subcommands for inspecting host desktop UI accessibility trees, window matching, OCR captures, and synthetic input injection for GUI-class agent sessions.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal arguments, options, and streaming outputs. For OS accessibility backend integration, display virtualization, and computer-use sandboxing, see the domain specification: [Computer-Use/Computer-Use.md](../Computer-Use/Computer-Use.md).

### ah desktop

```text
ah desktop <SUBCOMMAND> [OPTIONS]

SUBCOMMANDS
  tree                         Dump the accessibility tree of active windows
  windows                      List open GUI application windows with titles and process IDs
  focus <WINDOW_ID>            Bring a specific application window to the foreground
  screenshot [PATH]            Capture a display or window screenshot
  click <X> <Y>                Inject a synthetic mouse click at coordinate
  type <TEXT>                  Inject keystrokes into the currently focused window

OPTIONS
  --app <NAME>                 Filter window tree by application name (e.g. "Cursor", "Antigravity")
  --format <FORMAT>            Output format for tree dump (text, json, xml; default: text)
  --display <ID>               Target display index for multi-monitor setups
```

BEHAVIOR:
- **GUI-Class Agent Binding**: Used by `ah cursor-gui` and `ah antigravity` to verify window creation, focus target windows, and pre-fill prompts via synthetic accessibility actions.
- **Security Floor**: Enforces operator visibility; headless execution without an active desktop session returns an error.

---

[← Back to CLI Overview](README.md)
