/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A long diff line is not clipped: each hunk scrolls sideways on its own,
 * its lines as wide as the widest of them.
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { DiffViewer } from '@agent-harbor/webui-shared/components/task-details/DiffViewer';

afterEach(() => cleanup());

const LONG = `use data_pipeline::validate::{validate_email, validate_range, validate_required, ValidationError, ValidationResult};`;
const DIFF = `@@ -1,2 +1,3 @@
 //! Unit tests.
+${LONG}
 
@@ -10,2 +11,2 @@
-fn old() {}
+fn new() {}
`;

describe('DiffViewer long lines', () => {
  it('puts each hunk in its own horizontal scroller, the whole line kept', () => {
    render(() => <DiffViewer content={DIFF} lazyLoad={false} />);
    const hunks = screen.getAllByTestId('diff-hunk');
    expect(hunks).toHaveLength(2);
    for (const hunk of hunks) {
      expect(hunk.className).toContain('overflow-x-auto');
      expect((hunk.firstElementChild as HTMLElement).className).toContain('w-max');
    }
    expect(hunks[0]!.textContent).toContain(LONG);
  });
});
