/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { ContextReconstructionHint } from '@agent-harbor/webui-shared/components/task-details/ContextReconstructionHint';
import { buildTaskDetailsContextReconstructionHint } from '@agent-harbor/webui-shared/viewmodel/task-details-context-reconstruction-vm';

describe('ContextReconstructionHint', () => {
  afterEach(() => {
    cleanup();
  });

  it('renders the replay hint with the warning as text and tooltip', () => {
    const hint = buildTaskDetailsContextReconstructionHint({
      contextReconstruction: 'replay',
      contextReconstructionWarning: 'AntiGravity cannot resume a restored session',
    });

    render(() => <ContextReconstructionHint hint={hint} />);

    const element = screen.getByTestId('task-details-context-reconstruction-hint');
    expect(element.getAttribute('data-method')).toBe('replay');
    expect(element.getAttribute('title')).toBe('AntiGravity cannot resume a restored session');
    expect(element.textContent).toContain('Context replayed');
    expect(screen.getByTestId('task-details-context-reconstruction-warning').textContent).toBe(
      'AntiGravity cannot resume a restored session',
    );
  });

  it('renders nothing for a session that was not reconstructed', () => {
    render(() => <ContextReconstructionHint hint={null} />);

    expect(screen.queryByTestId('task-details-context-reconstruction-hint')).toBeNull();
  });
});
