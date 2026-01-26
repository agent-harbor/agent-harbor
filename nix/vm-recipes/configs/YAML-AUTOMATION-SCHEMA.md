# YAML Automation Schema

This document defines the native YAML schema for VM automation configs.

## Overview

Previous format used a nested DSL with strings like `<wait 'text'>`.
New format uses native YAML structures for better validation, IDE support, and maintainability.

## Top-Level Structure

```yaml
# Seconds to wait after VM boots before starting automation
boot_wait: 60

# Maximum time for entire installation (optional)
max_install_time: 3600

# List of automation commands (executed sequentially)
boot_commands:
  - <command>
  - <command>
  ...

# SSH health check to verify setup completed
health_check:
  type: ssh
  host: 127.0.0.1
  port: 2222
  user: admin
  password: admin
  timeout: 30
  retries: 10
  retry_delay: 15
  command: "sw_vers"  # Command to run for health check
```

## Command Types

### 1. Wait for Text (OCR-based)

Wait for text to appear on screen using OCR.

```yaml
- wait:
    text: 'Continue'
    timeout: 300 # seconds (default: 120)
```

### 2. Delay

Fixed time delay in seconds.

```yaml
- delay: 5 # seconds (can be float: 2.5)
```

### 3. Type Text

Type a string (sent as keyboard events).

```yaml
- type: 'hello world'
```

### 4. Click on Text

Click on text found via OCR.

```yaml
# Simple click (first occurrence)
- click: 'Continue'

# Click with parameters
- click:
    text: 'Agree'
    index: -1 # -1 = last occurrence, 0 = first, 1 = second, etc.
    offset: # optional offset from text center
      x: 50 # pixels right (+) or left (-)
      y: 0 # pixels down (+) or up (-)
```

### 5. Click at Coordinates

Click at absolute screen coordinates.

```yaml
- click_at:
    x: 815
    y: 480
```

### 6. Special Keys

Press special keys (enter, tab, space, escape, arrows, function keys).

```yaml
# Simple form (just key name)
- key: enter
- key: tab
- key: space
- key: escape
- key: backspace

# Arrow keys
- key: up
- key: down
- key: left
- key: right

# Function keys
- key: f1
- key: f2
# ... through f12
```

### 7. Hotkeys (Key Combinations)

Press key combinations with modifiers.

```yaml
- hotkey:
    modifiers: [cmd, shift] # or [ctrl, alt], etc.
    key: t

# Common examples:
- hotkey:
    modifiers: [cmd]
    key: space # Spotlight on macOS

- hotkey:
    modifiers: [shift]
    key: tab
```

**Modifier names:**

- `shift` - Shift key
- `ctrl` - Control key
- `alt` - Alt key (Option on macOS)
- `cmd` / `meta` / `super` - Command key (macOS) / Windows key (Linux/Windows)

### 8. Mouse Movement

Move mouse to coordinates (without clicking).

```yaml
- move_mouse:
    x: 960
    y: 540
```

## Complete Example

```yaml
boot_wait: 60

boot_commands:
  # Wait for installer
  - wait:
      text: 'Continue'
      timeout: 300

  - delay: 5

  # Open terminal with hotkey
  - hotkey:
      modifiers: [shift, cmd]
      key: t

  - delay: 3

  # Wait for terminal
  - wait:
      text: 'Terminal'
      timeout: 30

  # Type command
  - type: 'echo hello'
  - key: enter

  # Navigate with keyboard
  - key: tab
  - delay: 1
  - key: space

  # Click on button
  - click: 'Agree'

  # Click with offset (50 pixels right of text)
  - click:
      text: 'Label'
      offset:
        x: 50
        y: 0

  # Click at absolute coordinates
  - click_at:
      x: 815
      y: 480

health_check:
  type: ssh
  host: 127.0.0.1
  port: 2222
  user: admin
  password: admin
  timeout: 30
  retries: 10
  retry_delay: 15
  command: 'uname -a'
```

## Schema Validation

The automation runner should validate:

1. **boot_wait** is a positive number
2. Each command has required fields for its type
3. **timeout** values are positive integers
4. **coordinates** (x, y) are non-negative integers
5. **modifiers** are from the allowed list
6. **keys** are from the allowed list (enter, tab, space, a-z, 0-9, f1-f12, arrows, etc.)

## Backwards Compatibility

The old `<command>` string format will be deprecated but supported during transition:

- Parser should try native YAML structure first
- Fall back to string parsing if the command is a string
- Emit deprecation warning for string format

## Parser Implementation Notes

For the nixos-modules yaml-automation-runner Python implementation:

```python
def parse_command(cmd):
    """Parse a command from YAML (dict or legacy string)."""

    # Native YAML format (dict)
    if isinstance(cmd, dict):
        return parse_native_command(cmd)

    # Legacy string format (backwards compatibility)
    if isinstance(cmd, str):
        warnings.warn("String command format is deprecated, use native YAML")
        return parse_legacy_command(cmd)

    # Simple key press (string key name)
    if isinstance(cmd, str) and cmd in SPECIAL_KEYS:
        return KeyPress(key=cmd)

    raise ValueError(f"Invalid command format: {cmd}")

def parse_native_command(cmd):
    """Parse native YAML command dict."""

    # Single-key commands: {key: value}
    if len(cmd) == 1:
        cmd_type, params = next(iter(cmd.items()))

        # Simple value commands
        if cmd_type == "delay":
            return Delay(duration=params)
        if cmd_type == "type":
            return TypeText(text=params)
        if cmd_type == "key":
            return KeyPress(key=params)
        if cmd_type == "click" and isinstance(params, str):
            return ClickText(text=params)

        # Structured commands
        if cmd_type == "wait":
            return WaitForText(**params)
        if cmd_type == "click":
            return ClickText(**params)
        if cmd_type == "click_at":
            return ClickAt(**params)
        if cmd_type == "hotkey":
            return Hotkey(**params)
        if cmd_type == "move_mouse":
            return MoveMouse(**params)

    raise ValueError(f"Unknown command type: {cmd}")
```

## Migration Guide

To migrate from old format to new format:

**Old:**

```yaml
- "<wait 'Continue', timeout=300>"
- '<delay 5>'
- '<shift+cmd+t>'
- "<type 'hello'>"
- "<click 'Agree', index=-1>"
```

**New:**

```yaml
- wait:
    text: 'Continue'
    timeout: 300
- delay: 5
- hotkey:
    modifiers: [shift, cmd]
    key: t
- type: 'hello'
- click:
    text: 'Agree'
    index: -1
```
