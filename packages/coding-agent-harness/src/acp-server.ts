/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ACP server output mode for the coding harness.
 *
 * When enabled, the agent loop emits JSON-RPC 2.0 notifications to stdout
 * following the ACP session/update protocol. This makes the harness
 * consumable by any ACP client (TUI, WebUI, other harnesses).
 */

interface AcpServerConfig {
  /** Session ID to use in notifications */
  sessionId: string;
}

class AcpServerEmitter {
  private sessionId: string;

  constructor(config: AcpServerConfig) {
    this.sessionId = config.sessionId;
  }

  /** Emit an agent message chunk (text output from the harness) */
  emitMessage(text: string): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'agent_message_chunk',
        content: { type: 'text', text },
      },
    });
  }

  /** Emit an agent thought chunk (internal reasoning) */
  emitThought(text: string): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'agent_thought_chunk',
        content: { type: 'text', text },
      },
    });
  }

  /** Emit a tool call event (h.run, h.read, etc.) */
  emitToolCall(toolName: string, args: string, executionId: string): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'tool_call',
        toolCallId: executionId,
        title: toolName,
        kind: 'execute',
        status: 'in_progress',
        rawInput: args,
      },
    });
  }

  /** Emit a tool call completion */
  emitToolResult(executionId: string, output: string, ok: boolean): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'tool_call_update',
        toolCallId: executionId,
        status: ok ? 'completed' : 'failed',
        rawOutput: output,
      },
    });
  }

  /** Emit a sub-agent event (for delegating harness) */
  emitSubAgent(kind: string, subAgentId: string, payload: Record<string, unknown>): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'custom',
        customType: `harbor/sub_agent_${kind}`,
        payload: { subAgentId, ...payload },
      },
    });
  }

  /** Emit a delegation event */
  emitDelegation(kind: string, payload: Record<string, unknown>): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'custom',
        customType: `harbor/delegation_${kind}`,
        payload,
      },
    });
  }

  /** Emit an orchestration event (for manager harness) */
  emitOrchestration(kind: string, payload: Record<string, unknown>): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'custom',
        customType: `harbor/orchestration_${kind}`,
        payload,
      },
    });
  }

  /** Emit a context files tracking event */
  emitContextFiles(
    kind: string,
    files: Array<{ path: string; contentHash: string; reason: string }>,
    totalCount: number,
  ): void {
    this.emit('session/update', {
      sessionId: this.sessionId,
      update: {
        sessionUpdate: 'custom',
        customType: `harbor/context_files_${kind}`,
        payload: { files, totalCount },
      },
    });
  }

  /** Emit a raw JSON-RPC notification */
  private emit(method: string, params: unknown): void {
    const notification = {
      jsonrpc: '2.0' as const,
      method,
      params,
    };
    process.stdout.write(JSON.stringify(notification) + '\n');
  }
}

export { AcpServerEmitter, type AcpServerConfig };
