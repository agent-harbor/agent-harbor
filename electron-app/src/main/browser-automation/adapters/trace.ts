/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Adapter step tracing. Each line goes to stderr, which `ah` keeps as debug
 * output of the `electron_stderr` target, and, when `AH_ADAPTER_TRACE_FILE`
 * names a file, is appended there too: the shared `ah` log rotates within a
 * minute on a busy host, which loses a slow run's trace.
 */

import { appendFileSync } from 'node:fs';

export function adapterTrace(service: string, message: string): void {
  const line = `[${service}] ${message}`;
  console.error(line);
  const file = process.env.AH_ADAPTER_TRACE_FILE;
  if (file) {
    try {
      appendFileSync(file, `${new Date().toISOString()} ${line}\n`);
    } catch {
      // Tracing must never fail the request.
    }
  }
}
