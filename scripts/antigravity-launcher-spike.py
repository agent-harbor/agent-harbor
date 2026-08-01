#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

import os
import sys
import re
import plistlib
import subprocess
import json
import glob

def log_step(name, status, details=""):
    print(f"[{status}] {name} {details}")

def main():
    print("--- Antigravity Handshake Spike Script ---")
    
    # 1. Locate the App
    app_path = "/Applications/Antigravity.app"
    if not os.path.exists(app_path):
        log_step("Locate Antigravity.app", "FAIL", f"Path not found: {app_path}")
        sys.exit(1)
    log_step("Locate Antigravity.app", "OK", f"Found at {app_path}")
    
    # 2. Check version (Info.plist)
    plist_path = os.path.join(app_path, "Contents", "Info.plist")
    if not os.path.exists(plist_path):
        log_step("Read Info.plist", "FAIL", "Info.plist not found")
        sys.exit(1)
        
    try:
        with open(plist_path, 'rb') as f:
            plist = plistlib.load(f)
        version = plist.get("CFBundleShortVersionString", "unknown")
        # Version pin warning/assertion
        if version not in ["2.2.1", "2.3.0"]:
            log_step("Version check", "WARN", f"Expected pinned version 2.2.1 or 2.3.0, but found: {version}")
        else:
            log_step("Version check", "OK", f"Matches pinned version {version}")
    except Exception as e:
        log_step("Read Info.plist", "FAIL", f"Failed to parse plist: {e}")
        sys.exit(1)
        
    # 3. Discover running ports from most recent log file
    log_dir = os.path.expanduser("~/.gemini/antigravity-cli/log")
    if not os.path.exists(log_dir):
        log_step("Locate log directory", "FAIL", f"Log directory not found: {log_dir}")
        sys.exit(1)
        
    log_files = glob.glob(os.path.join(log_dir, "cli-*.log"))
    if not log_files:
        log_step("Find log files", "FAIL", "No log files found matching cli-*.log")
        sys.exit(1)
        
    # Sort log files by modification time descending
    log_files.sort(key=os.path.getmtime, reverse=True)
    
    http_port = None
    https_port = None
    
    # Scan the most recent log file that contains the port assignments
    for log_file in log_files:
        try:
            with open(log_file, 'r') as f:
                content = f.read()
            # Match the port log lines
            m_https = re.search(r"Language server listening on random port at (\d+) for HTTPS", content)
            m_http = re.search(r"Language server listening on random port at (\d+) for HTTP\b", content)
            if m_https and m_http:
                https_port = m_https.group(1)
                http_port = m_http.group(1)
                log_step("Discover ports", "OK", f"Found HTTP={http_port}, HTTPS={https_port} in {os.path.basename(log_file)}")
                break
        except Exception as e:
            continue
            
    if not http_port or not https_port:
        log_step("Discover ports", "FAIL", "Could not extract active port assignments from log files")
        sys.exit(1)
        
    # 4. Probe agentapi with get-conversation-metadata
    agentapi_path = os.path.expanduser("~/.gemini/antigravity-cli/bin/agentapi")
    if not os.path.exists(agentapi_path):
        # Fallback to homebrew path
        agentapi_path = "/opt/homebrew/bin/agy"
        if not os.path.exists(agentapi_path):
            log_step("Locate agentapi", "FAIL", "agentapi wrapper / agy binary not found")
            sys.exit(1)
            
    env = os.environ.copy()
    env["ANTIGRAVITY_LS_ADDRESS"] = f"127.0.0.1:{http_port}"
    env["ANTIGRAVITY_CSRF_TOKEN"] = "dummy"
    env["ANTIGRAVITY_PROJECT_ID"] = "dummy"
    
    cmd = [agentapi_path, "get-conversation-metadata", "dummy-id"]
    if os.path.basename(agentapi_path) == "agy":
        cmd = [agentapi_path, "agentapi", "get-conversation-metadata", "dummy-id"]
        
    try:
        proc = subprocess.run(cmd, env=env, capture_output=True, text=True)
        # We expect a non-zero exit code because trajectory is not found, but a structured JSON error response
        output = (proc.stdout or "").strip() or (proc.stderr or "").strip()
        try:
            res = json.loads(output)
            if "error" in res and "trajectory not found" in res["error"]:
                log_step("Agentapi query", "OK", "Successfully communicated with LS and received structured trajectory-not-found error")
            else:
                log_step("Agentapi query", "FAIL", f"Unexpected JSON response: {output}")
                sys.exit(1)
        except json.JSONDecodeError as jde:
            log_step("Agentapi query", "FAIL", f"Response is not valid JSON: {repr(output)}. Returncode: {proc.returncode}. Stdout: {repr(proc.stdout)}. Stderr: {repr(proc.stderr)}. Error: {jde}")
            sys.exit(1)
    except Exception as e:
        log_step("Agentapi query", "FAIL", f"Process execution failed: {e}")
        sys.exit(1)
        
    print("\n[SUCCESS] Spike script completed all verification steps successfully!")

if __name__ == "__main__":
    main()
