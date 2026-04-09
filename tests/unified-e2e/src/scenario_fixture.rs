// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Embedded test scenario for the unified E2E test.

pub const UNIFIED_SCENARIO: &str = r#"
name: unified-e2e-test
tags: ['e2e', 'unified']

server:
  mode: mock
  roles:
    manager_agent:
      llmApiStyle: anthropic
    implementation:
      llmApiStyle: anthropic

timeline:
  # User sends task via Slack
  - channelInbound:
      channel: slack
      content: "Implement a greet() function in hello.py"
      sender: "U12345"
      threadId: "1700000001.000100"

  # Manager Agent responds
  - role: manager_agent
    llmResponse:
      - assistant:
          - relativeTime: 100
            content: "I'll delegate this task with ONE-OFF strategy."
  - role: manager_agent
    complete: true

  # Verify status was sent to Slack
  - assert:
      channelOutbound:
        channel: slack

  # Implementation Agent works
  - role: implementation
    llmResponse:
      - assistant:
          - relativeTime: 100
            content: "Creating hello.py with greet function."
  - role: implementation
    agentToolUse:
      toolName: writeFile
      args:
        path: "src/hello.py"
        content: |
          def greet(name):
              return f"Hello, {name}!"

  # User switches to Telegram
  - presenceChange:
      activeChannel: telegram

  - role: implementation
    llmResponse:
      - assistant:
          - relativeTime: 100
            content: "File created. Task complete."
  - role: implementation
    complete: true

  # Completion notification should go to Telegram (user switched)
  - assert:
      channelOutbound:
        channel: telegram
"#;

/// Multi-phase long-horizon loop scenario exercising all 5 roles.
pub const MULTI_PHASE_LOOP_SCENARIO: &str =
    include_str!("../../unified-e2e/scenarios/multi-phase-loop.yaml");
