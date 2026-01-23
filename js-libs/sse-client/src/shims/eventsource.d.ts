/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

declare module 'eventsource' {
  export interface EventSourceInit {
    fetch?: typeof fetch;
    headers?: Record<string, string>;
    withCredentials?: boolean;
  }

  export class EventSource {
    static readonly CONNECTING: number;
    static readonly OPEN: number;
    static readonly CLOSED: number;
    readonly readyState: number;
    onopen: ((this: EventSource, ev: Event) => unknown) | null;
    onerror: ((this: EventSource, ev: Event) => unknown) | null;
    onmessage: ((this: EventSource, ev: MessageEvent<string>) => unknown) | null;

    constructor(url: string, eventSourceInitDict?: EventSourceInit);

    close(): void;
    addEventListener(type: string, listener: (event: MessageEvent<string>) => void): void;
    removeEventListener(type: string, listener: (event: MessageEvent<string>) => void): void;
  }
}
