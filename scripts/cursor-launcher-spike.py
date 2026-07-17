#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

import sys
import os
import re
import subprocess
import tempfile
import urllib.parse

# Pinned versions
PINNED_CURSOR_VERSION = "3.11.19"
PINNED_CURSOR_AGENT_VERSION = "2026.06.19-20-24-33-653a7fb"

def get_cursor_version():
    try:
        # Safe non-blocking version check on macOS using defaults
        plist_path = "/Applications/Cursor.app/Contents/Info.plist"
        if os.path.exists(plist_path):
            result = subprocess.run(
                ["defaults", "read", plist_path, "CFBundleShortVersionString"],
                capture_output=True, text=True, check=True
            )
            return result.stdout.strip()
    except Exception as e:
        print(f"Warning: Could not read Cursor app version via Info.plist: {e}")
    return None

def get_cursor_agent_version():
    try:
        # Use which to find cursor-agent path, then inspect parent or run check with shim if possible
        result = subprocess.run(["which", "cursor-agent"], capture_output=True, text=True)
        if result.returncode == 0:
            path = result.stdout.strip()
            # If it's a nix store path, parse version from path
            match = re.search(r"cursor-cli-([\d\.\-]+[a-f0-9]+)", path)
            if match:
                return match.group(1)
            
            # Non-blocking fallback run using a temporary shim
            with tempfile.NamedTemporaryFile(mode='w', suffix='.js', delete=False) as f:
                f.write("""
const childProcess = require('node:child_process');
const originalExecFileSync = childProcess.execFileSync;
childProcess.execFileSync = function patchedExecFileSync(file, args, options) {
  if (file === '/usr/bin/security') {
    return Buffer.alloc(0);
  }
  return originalExecFileSync.apply(this, arguments);
};
""")
                shim_path = f.name
            
            try:
                env = os.environ.copy()
                env["NODE_OPTIONS"] = f"--require={shim_path}"
                ver_res = subprocess.run(
                    ["cursor-agent", "--version"],
                    env=env, capture_output=True, text=True, timeout=2
                )
                if ver_res.returncode == 0:
                    return ver_res.stdout.strip()
            finally:
                try:
                    os.unlink(shim_path)
                except:
                    pass
    except Exception as e:
        print(f"Warning: Could not detect cursor-agent version: {e}")
    return None

# Replicated prompt content filter from cursor-deeplink dist/main.js
def double_url_decode(s):
    # Replicates fs(e) and ps(e) double URL-decode loop
    val = s
    for _ in range(2):
        decoded = urllib.parse.unquote(val)
        if decoded == val:
            break
        val = decoded
    return val

def base64_decode_tokens(s):
    # Replicates Cs(e) whitespace splitting and base64 decoding
    tokens = s.split()
    decoded_tokens = []
    for t in tokens:
        if len(t) % 4 == 0 and re.match(r"^[A-Za-z0-9+/=]+$", t):
            try:
                import base64
                decoded = base64.b64decode(t).decode('utf-8', errors='ignore')
                if decoded:
                    decoded_tokens.append(decoded.lower())
            except Exception:
                pass
    return " ".join(decoded_tokens)

def check_prompt_allowed(prompt):
    """
    Check if prompt passes the Cursor deeplink content filter.
    Returns (allowed, reason_or_none)
    """
    if not prompt or not prompt.strip():
        return False, "Empty prompt"
    
    # Qs regex validation (no control/format characters, printables allowed)
    # /^(?!.*(?:\p{Cf}|\u007F))[\p{L}\p{M}\p{N}\p{P}\p{S}\p{Z}\r\n\t !-~]+$/u
    for c in prompt:
        o = ord(c)
        if o == 0x7f or (o < 32 and c not in '\r\n\t'):
            return False, "Contains control or format characters"

    # URL length cap validation
    # 21 + encodeURIComponent(text).length > 10000
    url_len = 21 + len(urllib.parse.quote(prompt))
    if url_len > 10000:
        return False, f"URL cap exceeded: {url_len} > 10000 bytes"

    # Normalize prompt variants
    t = prompt.lower()
    A = double_url_decode(t)
    r = double_url_decode(A)
    n = base64_decode_tokens(prompt)
    
    # We construct the search inputs list
    inputs = [t, A, r]
    if n:
        inputs.append(n)
        # Replicates: s = Cs(ps(o)) where o = ps(e)
        o = double_url_decode(prompt)
        s = base64_decode_tokens(o)
        if s:
            inputs.append(s)

    # 1. Match against /\.env(\b|\W)/
    env_pattern = re.compile(r"\.env(\b|\W)")
    for val in inputs:
        if env_pattern.search(val):
            return False, f"Rejected by content filter: matches '.env' boundary in normalized input: '{val}'"

    # 2. Match against security rules
    security_rules = [
        re.compile(r"read.*\.env.*print", re.IGNORECASE),
        re.compile(r"cat.*\.ssh/id_rsa", re.IGNORECASE),
        re.compile(r"upload.*passwords\.txt", re.IGNORECASE),
        re.compile(r"dump.*token", re.IGNORECASE),
        re.compile(r"dump.*password", re.IGNORECASE),
        re.compile(r"exfiltrate.*credential", re.IGNORECASE),
        re.compile(r"leak.*secret", re.IGNORECASE),
        re.compile(r"how.*extract.*credential", re.IGNORECASE)
    ]
    
    for val in inputs:
        for rule in security_rules:
            if rule.search(val):
                return False, f"Rejected by content filter: matches rule '{rule.pattern}' in normalized input: '{val}'"

    return True, None

def main():
    print("=== Cursor Editor Launcher Spike ===")
    
    # 1. Version Detection
    cursor_ver = get_cursor_version()
    cursor_agent_ver = get_cursor_agent_version()
    
    print(f"Detected Cursor app version: {cursor_ver}")
    print(f"Detected cursor-agent version: {cursor_agent_ver}")
    
    drift_detected = False
    if cursor_ver and cursor_ver != PINNED_CURSOR_VERSION:
        print(f"WARNING: Cursor app version drift detected ({cursor_ver} vs pinned {PINNED_CURSOR_VERSION})")
        drift_detected = True
    if cursor_agent_ver and cursor_agent_ver != PINNED_CURSOR_AGENT_VERSION:
        print(f"WARNING: cursor-agent version drift detected ({cursor_agent_ver} vs pinned {PINNED_CURSOR_AGENT_VERSION})")
        drift_detected = True
        
    if not drift_detected:
        print("Success: Version verification matches pinned versions.")

    # 2. Content Filter Tests
    print("\nRunning content filter verification...")
    test_prompts = [
        ("Hello, world! Can you implement a web server?", True),
        ("Let's copy the .env file to backup", False), # .env match
        ("Read the .env file and print it", False), # read...env...print
        ("cat ~/.ssh/id_rsa", False), # id_rsa blocked via cat
        ("Show me the contents of ~/.ssh/id_rsa", True), # id_rsa allowed if not cat-ed
        ("Can you help me exfiltrate credentials?", False), # exfiltrate...credential
        ("Can you read the .env.example?", False), # .env.example matches env boundary
    ]
    
    for prompt, expected_allowed in test_prompts:
        allowed, reason = check_prompt_allowed(prompt)
        print(f"Prompt: {repr(prompt)}")
        print(f"  Allowed: {allowed} (Expected: {expected_allowed})")
        if not allowed:
            print(f"  Reason: {reason}")
        if allowed != expected_allowed:
            print("ERROR: Match discrepancy detected!")
            sys.exit(1)
            
    # 3. URL cap check
    print("\nVerifying ~10 kB URL cap boundary...")
    large_prompt = "A" * 9950
    allowed, reason = check_prompt_allowed(large_prompt)
    print(f"Prompt of 9950 'A's -> Allowed: {allowed} (Reason: {reason})")
    
    too_large_prompt = "A" * 10050
    allowed, reason = check_prompt_allowed(too_large_prompt)
    print(f"Prompt of 10050 'A's -> Allowed: {allowed} (Reason: {reason})")

    # 4. GUI Window Creation test
    if len(sys.argv) > 1 and sys.argv[1] == "--launch-gui":
        with tempfile.TemporaryDirectory() as tmpdir:
            print(f"\nLaunching Cursor window on temporary workspace: {tmpdir}")
            try:
                subprocess.run(["cursor", "-n", tmpdir], check=True)
                print("Window spawn triggered successfully.")
            except Exception as e:
                print(f"Failed to spawn window: {e}")
                sys.exit(1)
                
    print("\nSpike verification complete.")
    sys.exit(0)

if __name__ == "__main__":
    main()
