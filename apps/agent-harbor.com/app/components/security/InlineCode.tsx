/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Fragment, type ReactNode } from 'react';

/**
 * A flag, path or command inside running text. Set in monospace because the
 * body font joins `--` into a dash, which would misspell every long flag.
 */
export function Code({ children }: { children: string }) {
  return (
    <code className="font-mono text-[0.85em] text-primary-fixed whitespace-nowrap">{children}</code>
  );
}

/**
 * Renders a plain string in which each span in backticks is a literal (a flag,
 * path or command), as text with those spans set as `Code`. Lets data files
 * keep copy as strings.
 */
export function withCode(text: string): ReactNode {
  return text
    .split('`')
    .map((part, index) =>
      index % 2 === 1 ? <Code key={index}>{part}</Code> : <Fragment key={index}>{part}</Fragment>,
    );
}
