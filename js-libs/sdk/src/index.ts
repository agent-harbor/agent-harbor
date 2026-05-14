/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export interface SdkCapabilities {
  version: string;
  taskId: string;
  capabilities: string[];
}

export type SubSessionRole =
  | 'implementation'
  | 'coordinator'
  | 'reviewer'
  | 'supervisor'
  | 'research'
  | 'planning';

export interface SpawnSessionRequest {
  role: SubSessionRole;
  prompt: string;
  parentSessionIds?: string[];
  continuesFrom?: string;
  compactionPrompt?: string;
  labels?: Record<string, string>;
  metadata?: unknown;
  timeoutMinutes?: number;
}

export interface TaskSessionInfo {
  id: string;
  role?: string;
  status: string;
  parentSessionIds?: string[];
  continuesFrom?: string;
  prompt?: string;
}

export interface LoopStateRead {
  stateJson: unknown;
  etag: string;
}

export interface AppendMilestoneEntryRequest {
  type:
    | 'deliverable_marked_done'
    | 'milestone_started'
    | 'milestone_completed'
    | 'manager_note'
    | 'supervisor_decision';
  milestoneId: string;
  payload: unknown;
}

export interface MemoryFile {
  filename: string;
  content?: string;
  size: number;
  etag: string;
}

export interface MemorySearchMatch {
  filename: string;
  snippet: string;
  score: number;
}

export interface NotificationRequest {
  category: 'status' | 'completion' | 'blocker' | 'info';
  urgency: 'low' | 'medium' | 'high';
  title: string;
  body: string;
  links?: Array<{ label: string; href: string }>;
}

export interface TaskOrchestrationSdkOptions {
  baseUrl?: string;
  token?: string;
  taskId?: string;
  fetch?: typeof fetch;
}

export class SdkError extends Error {
  override readonly name: string = 'SdkError';

  constructor(
    message: string,
    public readonly status: number,
    public readonly detail?: unknown,
  ) {
    super(message);
  }
}

export class SdkScopeViolation extends SdkError {
  override readonly name = 'SdkScopeViolation';
}

export class LoopStateConflict extends SdkError {
  override readonly name = 'LoopStateConflict';
}

export class TaskOrchestrationSDK {
  private readonly baseUrl: string;
  private readonly token: string;
  private readonly fetchImpl: typeof fetch;
  private discoveredTaskId: string | undefined;

  constructor(options: TaskOrchestrationSdkOptions = {}) {
    const env = typeof process === 'undefined' ? undefined : process.env;
    const baseUrl = options.baseUrl ?? env?.['AH_SDK_BASE_URL'];
    const token = options.token ?? env?.['AH_SDK_TOKEN'];
    if (!baseUrl) {
      throw new Error('AH_SDK_BASE_URL is required');
    }
    if (!token) {
      throw new Error('AH_SDK_TOKEN is required');
    }
    this.baseUrl = normalizeBaseUrl(baseUrl);
    this.token = token;
    this.fetchImpl = options.fetch ?? fetch;
    this.discoveredTaskId = options.taskId;
  }

  async discover(): Promise<SdkCapabilities> {
    const capabilities = await this.request<SdkCapabilities>('/sdk');
    this.discoveredTaskId = capabilities.taskId;
    return capabilities;
  }

  async spawnSession(request: SpawnSessionRequest): Promise<TaskSessionInfo> {
    const taskId = await this.taskId();
    return this.request<TaskSessionInfo>(`/tasks/${encodeURIComponent(taskId)}/sub-sessions`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  async readTask(): Promise<Record<string, unknown>> {
    const taskId = await this.taskId();
    return this.request<Record<string, unknown>>(`/tasks/${encodeURIComponent(taskId)}`);
  }

  async readTaskSessions(): Promise<unknown> {
    const taskId = await this.taskId();
    return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/sessions`);
  }

  async readMilestones(): Promise<unknown> {
    const taskId = await this.taskId();
    return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/milestones`);
  }

  async readLoopState(): Promise<LoopStateRead> {
    const taskId = await this.taskId();
    return this.request<LoopStateRead>(`/tasks/${encodeURIComponent(taskId)}/loop-state`);
  }

  async writeLoopState(stateJson: unknown, etag: string): Promise<{ etag: string }> {
    const taskId = await this.taskId();
    return this.request<{ etag: string }>(`/tasks/${encodeURIComponent(taskId)}/loop-state`, {
      method: 'PUT',
      headers: { 'If-Match': etag },
      body: JSON.stringify(stateJson),
    });
  }

  async appendMilestoneEntry(
    request: AppendMilestoneEntryRequest,
  ): Promise<Record<string, unknown>> {
    const taskId = await this.taskId();
    return this.request<Record<string, unknown>>(
      `/tasks/${encodeURIComponent(taskId)}/milestones/append`,
      {
        method: 'POST',
        body: JSON.stringify(request),
      },
    );
  }

  readonly memory = {
    read: async (filename: string): Promise<MemoryFile> => {
      const taskId = await this.taskId();
      return this.request<MemoryFile>(
        `/tasks/${encodeURIComponent(taskId)}/memory/${encodeURIComponent(filename)}`,
      );
    },
    write: async (filename: string, content: string): Promise<MemoryFile> => {
      const taskId = await this.taskId();
      return this.request<MemoryFile>(
        `/tasks/${encodeURIComponent(taskId)}/memory/${encodeURIComponent(filename)}`,
        {
          method: 'PUT',
          body: JSON.stringify({ content }),
        },
      );
    },
    append: async (filename: string, entry: string): Promise<MemoryFile> => {
      const taskId = await this.taskId();
      return this.request<MemoryFile>(
        `/tasks/${encodeURIComponent(taskId)}/memory/${encodeURIComponent(filename)}/append`,
        {
          method: 'POST',
          body: JSON.stringify({ entry }),
        },
      );
    },
    search: async (query: string, limit = 5): Promise<MemorySearchMatch[]> => {
      const taskId = await this.taskId();
      const response = await this.request<{ results: MemorySearchMatch[] }>(
        `/tasks/${encodeURIComponent(taskId)}/memory/search`,
        {
          method: 'POST',
          body: JSON.stringify({ query, limit }),
        },
      );
      return response.results;
    },
  };

  readonly contextFiles = {
    list: async (): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/context-files`);
    },
    get: async (name: string): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}`,
      );
    },
    put: async (name: string, content: string, etag?: string): Promise<unknown> => {
      const taskId = await this.taskId();
      const headers: Record<string, string> = {};
      if (etag) {
        headers['If-Match'] = etag;
      }
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}`,
        {
          method: 'PUT',
          headers,
          body: JSON.stringify({ content }),
        },
      );
    },
    append: async (name: string, text: string): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}/append`,
        {
          method: 'POST',
          body: JSON.stringify({ text }),
        },
      );
    },
    remove: async (name: string): Promise<undefined> => {
      const taskId = await this.taskId();
      await this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/context-files/${encodeURIComponent(name)}`,
        {
          method: 'DELETE',
        },
      );
      return undefined;
    },
  };

  readonly feedback = {
    queue: async (request: unknown): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(`/tasks/${encodeURIComponent(taskId)}/feedback`, {
        method: 'POST',
        body: JSON.stringify(request),
      });
    },
    ask: async (request: unknown): Promise<unknown> => this.feedback.queue(request),
    get: async (feedbackId: string): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}`,
      );
    },
    respond: async (feedbackId: string, response: unknown): Promise<unknown> => {
      const taskId = await this.taskId();
      return this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}/respond`,
        {
          method: 'POST',
          body: JSON.stringify(response),
        },
      );
    },
    withdraw: async (feedbackId: string): Promise<undefined> => {
      const taskId = await this.taskId();
      await this.request<unknown>(
        `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}`,
        {
          method: 'DELETE',
        },
      );
      return undefined;
    },
  };

  readonly channels = {
    notify: async (request: NotificationRequest): Promise<Record<string, unknown>> =>
      this.request<Record<string, unknown>>('/manager/notifications', {
        method: 'POST',
        body: JSON.stringify(request),
      }),
  };

  async *subscribeEvents(sessionId: string): AsyncGenerator<unknown> {
    const response = await this.rawRequest(`/sessions/${encodeURIComponent(sessionId)}/events`, {
      headers: { Accept: 'text/event-stream' },
    });
    if (!response.body) {
      return;
    }
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = '';
    try {
      while (true) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let boundary = buffer.indexOf('\n\n');
        while (boundary >= 0) {
          const frame = buffer.slice(0, boundary);
          buffer = buffer.slice(boundary + 2);
          const data = frame
            .split('\n')
            .filter(line => line.startsWith('data:'))
            .map(line => line.slice('data:'.length).trimStart())
            .join('\n');
          if (data.length > 0) {
            yield JSON.parse(data) as unknown;
          }
          boundary = buffer.indexOf('\n\n');
        }
      }
    } finally {
      reader.releaseLock();
    }
  }

  async pauseSession(sessionId: string): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/pause`, {
      method: 'POST',
    });
  }

  async resumeSession(sessionId: string): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/resume`, {
      method: 'POST',
    });
  }

  async stopSession(sessionId: string): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/stop`, {
      method: 'POST',
    });
  }

  async branchSession(sessionId: string, request: unknown): Promise<unknown> {
    return this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}/branch`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  async cancelSession(sessionId: string): Promise<undefined> {
    await this.request<unknown>(`/sessions/${encodeURIComponent(sessionId)}`, {
      method: 'DELETE',
    });
    return undefined;
  }

  async rawRequest(path: string, init: RequestInit = {}): Promise<Response> {
    const headers = new Headers(init.headers);
    headers.set('Authorization', `AhSdkToken ${this.token}`);
    if (!headers.has('Content-Type') && init.body !== undefined) {
      headers.set('Content-Type', 'application/json');
    }
    return this.fetchImpl(`${this.baseUrl}${path}`, {
      ...init,
      headers,
    });
  }

  private async taskId(): Promise<string> {
    if (!this.discoveredTaskId) {
      await this.discover();
    }
    return this.discoveredTaskId!;
  }

  private async request<T>(path: string, init: RequestInit = {}): Promise<T> {
    const response = await this.rawRequest(path, init);
    if (!response.ok) {
      throw await errorFromResponse(response);
    }
    if (response.status === 204) {
      return undefined as T;
    }
    return (await response.json()) as T;
  }
}

export function createSdk(options?: TaskOrchestrationSdkOptions): TaskOrchestrationSDK {
  return new TaskOrchestrationSDK(options);
}

export const sdk = createLazySdk();

function createLazySdk(): TaskOrchestrationSDK {
  return new Proxy({} as TaskOrchestrationSDK, {
    get(_target, property) {
      const instance = new TaskOrchestrationSDK();
      const value = Reflect.get(instance, property);
      return typeof value === 'function' ? value.bind(instance) : value;
    },
  });
}

async function errorFromResponse(response: Response): Promise<SdkError> {
  let detail: unknown;
  try {
    detail = await response.json();
  } catch {
    detail = await response.text().catch(() => response.statusText);
  }
  const message = problemDetail(detail) ?? `HTTP ${response.status}`;
  if (response.status === 403) {
    return new SdkScopeViolation(message, response.status, detail);
  }
  if (response.status === 412) {
    return new LoopStateConflict(message, response.status, detail);
  }
  return new SdkError(message, response.status, detail);
}

function problemDetail(detail: unknown): string | undefined {
  if (typeof detail === 'object' && detail !== null && 'detail' in detail) {
    const value = (detail as { detail?: unknown }).detail;
    return typeof value === 'string' ? value : undefined;
  }
  return undefined;
}

function normalizeBaseUrl(baseUrl: string): string {
  return baseUrl.replace(/\/+$/, '');
}
