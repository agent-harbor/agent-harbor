// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_agents::antigravity_gui::AntigravityGuiAgent;
use ah_agents::{AgentExecutor, AgentLaunchConfig};
use std::path::{Path, PathBuf};
use tempfile::tempdir;

/// Helper to write the mock agentapi CLI script.
fn write_mock_agentapi(dir: &Path) -> PathBuf {
    let path = dir.join("mock_agentapi.py");
    let state_file = dir.join("state.json");

    let content = format!(
        r#"#!/usr/bin/env python3
import sys
import json
import os

state_file = "{}"

def main():
    args = sys.argv[1:]
    if len(args) == 0:
        sys.exit(0)
        
    cmd = args[0]
    if cmd == "agentapi" and len(args) > 1:
        args = args[1:]
        cmd = args[0]
        
    if cmd == "new-conversation":
        print("new-conversation created: aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee")
        sys.exit(0)
    elif cmd == "send-message":
        sys.exit(0)
    elif cmd == "get-conversation-metadata":
        try:
            with open(state_file, "r") as f:
                state = json.load(f)
        except Exception:
            state = {{"polls": 0}}
            
        state["polls"] += 1
        with open(state_file, "w") as f:
            json.dump(state, f)
            
        if state["polls"] >= 3:
            print("Completed At: 2026-07-18T10:00:00Z")
        else:
            print("Completed At: unspecified")
        sys.exit(0)
    else:
        sys.exit(0)

if __name__ == "__main__":
    main()
"#,
        state_file.to_string_lossy()
    );

    std::fs::write(&path, content).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }

    path
}

#[tokio::test]
async fn verify_contract_suite_against_fake_agentapi() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join("home");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();

    let mock_api = write_mock_agentapi(tmp.path());

    // 1. Setup mock environment
    std::env::set_var("AH_TEST_ANTIGRAVITY_MOCK", "1");
    std::env::set_var("ANTIGRAVITY_LS_ADDRESS", "127.0.0.1:9090");
    std::env::set_var("AH_AGENTAPI_PATH", &mock_api);

    let agent = AntigravityGuiAgent::new(&home);
    assert_eq!(agent.name(), "antigravity");

    // 2. Prepare launch
    let config = AgentLaunchConfig::new(&home)
        .working_dir(&workspace)
        .interactive(false)
        .prompt("Test prompt");

    let mut cmd = agent.prepare_launch(config).await.unwrap();

    // 3. Spawn and execute mock shim
    let mut child: tokio::process::Child = cmd.spawn().expect("failed to spawn shim");
    let status = child.wait().await.expect("shim execution failed");
    assert!(status.success(), "Shim must exit with status 0");

    // Cleanup env
    std::env::remove_var("AH_TEST_ANTIGRAVITY_MOCK");
    std::env::remove_var("ANTIGRAVITY_LS_ADDRESS");
    std::env::remove_var("AH_AGENTAPI_PATH");
}
