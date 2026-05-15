/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { RestApiClient, SessionEvent } from '@agent-harbor/webui-shared/api';
import {
  createApiClientService,
  type ApiClient,
} from '@agent-harbor/webui-shared/services/api-client';
import {
  createSSEManagerService,
  type SSEManager,
} from '@agent-harbor/webui-shared/services/sse-manager';
import type { SessionEventSubscriber } from '@agent-harbor/webui-shared/lib/sse-manager';

interface VSCodeApi<State> {
  postMessage(message: unknown): void;
  getState(): State | undefined;
  setState(state: State): void;
}

declare const acquireVsCodeApi: <State>() => VSCodeApi<State>;

export interface SidebarPersistedState {
  selectedTaskId?: string | undefined;
  selectedSessionId?: string | undefined;
  timelineScrollTop?: number | undefined;
  mode?: 'timeline' | 'task-entry' | 'reply-active' | undefined;
}

type WebviewToHostMessage =
  | { type: 'agentHarbor.ready' }
  | { type: 'agentHarbor.api.request'; requestId: string; method: string; args: unknown[] }
  | { type: 'agentHarbor.sse.subscribe'; subscriptionId: string; sessionId: string }
  | { type: 'agentHarbor.sse.unsubscribe'; subscriptionId: string };

type HostToWebviewMessage =
  | { type: 'agentHarbor.diagnostics'; diagnostics: unknown }
  | { type: 'agentHarbor.selectTask'; taskId: string }
  | { type: 'agentHarbor.api.response'; requestId: string; ok: true; value: unknown }
  | { type: 'agentHarbor.api.response'; requestId: string; ok: false; error: string }
  | { type: 'agentHarbor.sse.open'; subscriptionId: string }
  | { type: 'agentHarbor.sse.close'; subscriptionId: string }
  | { type: 'agentHarbor.sse.error'; subscriptionId: string; error: string }
  | { type: 'agentHarbor.sse.event'; subscriptionId: string; event: SessionEvent };

interface PendingRequest {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
}

class BridgeEventSource extends EventTarget implements EventSource {
  readonly CONNECTING = 0;
  readonly OPEN = 1;
  readonly CLOSED = 2;
  readonly url = 'vscode-webview-postmessage://agent-harbor';
  readonly withCredentials = false;

  readyState = this.CONNECTING;
  onerror: ((this: EventSource, event: Event) => unknown) | null = null;
  onmessage: ((this: EventSource, event: MessageEvent<string>) => unknown) | null = null;
  onopen: ((this: EventSource, event: Event) => unknown) | null = null;

  constructor(
    private readonly postMessage: (message: WebviewToHostMessage) => void,
    readonly subscriptionId: string,
    readonly sessionId: string,
  ) {
    super();
    this.postMessage({
      type: 'agentHarbor.sse.subscribe',
      subscriptionId,
      sessionId,
    });
  }

  addEventListener<K extends keyof EventSourceEventMap>(
    type: K,
    listener: (this: EventSource, event: EventSourceEventMap[K]) => unknown,
    options?: boolean | AddEventListenerOptions,
  ): void;
  addEventListener(
    type: string,
    listener: (this: EventSource, event: MessageEvent<string>) => unknown,
    options?: boolean | AddEventListenerOptions,
  ): void;
  addEventListener(
    type: string,
    listener: unknown,
    options?: boolean | AddEventListenerOptions,
  ): void {
    super.addEventListener(type, listener as EventListenerOrEventListenerObject | null, options);
  }

  removeEventListener<K extends keyof EventSourceEventMap>(
    type: K,
    listener: (this: EventSource, event: EventSourceEventMap[K]) => unknown,
    options?: boolean | EventListenerOptions,
  ): void;
  removeEventListener(
    type: string,
    listener: (this: EventSource, event: MessageEvent<string>) => unknown,
    options?: boolean | EventListenerOptions,
  ): void;
  removeEventListener(
    type: string,
    listener: unknown,
    options?: boolean | EventListenerOptions,
  ): void {
    super.removeEventListener(type, listener as EventListenerOrEventListenerObject | null, options);
  }

  close(): void {
    if (this.readyState === this.CLOSED) {
      return;
    }
    this.readyState = this.CLOSED;
    this.postMessage({ type: 'agentHarbor.sse.unsubscribe', subscriptionId: this.subscriptionId });
  }

  markClosed(): void {
    this.readyState = this.CLOSED;
  }

  markOpen(): void {
    if (this.readyState === this.CLOSED) {
      return;
    }
    this.readyState = this.OPEN;
    const event = new Event('open');
    this.onopen?.call(this, event);
    this.dispatchEvent(event);
  }

  emit(event: SessionEvent): void {
    if (this.readyState === this.CLOSED) {
      return;
    }
    this.readyState = this.OPEN;
    const message = new MessageEvent<string>('message', { data: JSON.stringify(event) });
    this.onmessage?.call(this, message);
    this.dispatchEvent(message);
  }

  fail(message: string): void {
    if (this.readyState === this.CLOSED) {
      return;
    }
    const event = new ErrorEvent('error', { message });
    this.onerror?.call(this, event);
    this.dispatchEvent(event);
  }
}

function nextId(prefix: string): string {
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

function restClientProxy(
  request: (method: string, args: unknown[]) => Promise<unknown>,
): RestApiClient {
  return new Proxy(
    {},
    {
      get(_target, prop) {
        if (typeof prop !== 'string') {
          return undefined;
        }
        return (...args: unknown[]) => request(prop, args);
      },
    },
  ) as RestApiClient;
}

export interface AgentHarborWebviewBridge {
  apiClient: ApiClient;
  sseManager: SSEManager;
  request<T>(method: string, ...args: unknown[]): Promise<T>;
  subscribeToSessionEvents: SessionEventSubscriber;
  getState(): SidebarPersistedState;
  setState(next: SidebarPersistedState): void;
  onDiagnostics(callback: (diagnostics: unknown) => void): () => void;
  onSelectTask(callback: (taskId: string) => void): () => void;
  ready(): void;
}

export function createAgentHarborWebviewBridge(): AgentHarborWebviewBridge {
  const vscode = acquireVsCodeApi<SidebarPersistedState>();
  const pendingRequests = new Map<string, PendingRequest>();
  const eventSources = new Map<string, BridgeEventSource>();
  const diagnosticsListeners = new Set<(diagnostics: unknown) => void>();
  const selectTaskListeners = new Set<(taskId: string) => void>();

  const postMessage = (message: WebviewToHostMessage) => vscode.postMessage(message);

  window.addEventListener('message', event => {
    const message = event.data as HostToWebviewMessage;
    if (!message || typeof message !== 'object' || !('type' in message)) {
      return;
    }

    switch (message.type) {
      case 'agentHarbor.diagnostics':
        for (const listener of diagnosticsListeners) {
          listener(message.diagnostics);
        }
        break;
      case 'agentHarbor.selectTask':
        for (const listener of selectTaskListeners) {
          listener(message.taskId);
        }
        break;
      case 'agentHarbor.api.response': {
        const pending = pendingRequests.get(message.requestId);
        if (!pending) {
          return;
        }
        pendingRequests.delete(message.requestId);
        if (message.ok) {
          pending.resolve(message.value);
        } else {
          pending.reject(new Error(message.error));
        }
        break;
      }
      case 'agentHarbor.sse.open':
        eventSources.get(message.subscriptionId)?.markOpen();
        break;
      case 'agentHarbor.sse.close':
        eventSources.get(message.subscriptionId)?.markClosed();
        eventSources.delete(message.subscriptionId);
        break;
      case 'agentHarbor.sse.error':
        eventSources.get(message.subscriptionId)?.fail(message.error);
        break;
      case 'agentHarbor.sse.event':
        eventSources.get(message.subscriptionId)?.emit(message.event);
        break;
      default:
        break;
    }
  });

  const request = <T>(method: string, args: unknown[]): Promise<T> =>
    new Promise<T>((resolve, reject) => {
      const requestId = nextId('api');
      pendingRequests.set(requestId, {
        resolve: value => resolve(value as T),
        reject,
      });
      postMessage({
        type: 'agentHarbor.api.request',
        requestId,
        method,
        args,
      });
    });

  const createBridgeEventSource = (sessionId: string): BridgeEventSource => {
    const subscriptionId = nextId('sse');
    const source = new BridgeEventSource(postMessage, subscriptionId, sessionId);
    eventSources.set(subscriptionId, source);
    return source;
  };

  const restProxy = restClientProxy((method, args) => request(method, args));
  const apiClient = createApiClientService(restProxy) as unknown as ApiClient;
  const sseManager = createSSEManagerService((sessionId, _onEvent, onError) => {
    const source = createBridgeEventSource(sessionId);
    source.onerror = () => onError(new Error(`SSE connection error for session ${sessionId}`));
    return source;
  }) as SSEManager;

  const subscribeToSessionEvents: SessionEventSubscriber = (sessionId, callback) => {
    const source = createBridgeEventSource(sessionId);
    const listener = (message: MessageEvent<string>) => {
      callback(JSON.parse(message.data) as SessionEvent);
    };
    source.addEventListener('message', listener);
    source.onerror = event => {
      console.error('[Agent Harbor] SSE bridge error', event);
    };
    return () => {
      source.removeEventListener('message', listener);
      eventSources.delete(source.subscriptionId);
      source.close();
    };
  };

  return {
    apiClient,
    sseManager,
    request: (method, ...args) => request(method, args),
    subscribeToSessionEvents,
    getState: () => vscode.getState() ?? {},
    setState: next => vscode.setState(next),
    onDiagnostics: callback => {
      diagnosticsListeners.add(callback);
      return () => diagnosticsListeners.delete(callback);
    },
    onSelectTask: callback => {
      selectTaskListeners.add(callback);
      return () => selectTaskListeners.delete(callback);
    },
    ready: () => postMessage({ type: 'agentHarbor.ready' }),
  };
}
