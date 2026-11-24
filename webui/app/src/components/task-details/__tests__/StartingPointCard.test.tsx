/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The STARTED card at the top of the activity timeline: the headline, the
 * pending or failed states, and the details behind the expand control.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { StartingPointCard } from '@agent-harbor/webui-shared/components/task-details/cards/StartingPointCard';
import type { StartingPointEventVM } from '@agent-harbor/webui-shared/viewmodel/task-details-starting-point-event-vm';

afterEach(() => cleanup());

const event: StartingPointEventVM = {
  kind: 'starting-point-event',
  name: 'sp-core-clean',
  parts: ['build abcdef012345 built', 'image 0123456789ab'],
  headline: 'Started from sp-core-clean · build abcdef012345 built · image 0123456789ab',
  details: [
    { label: 'Starting point', value: 'sp-core-clean' },
    { label: 'Artifact', value: 'sha256:0123456789abcdef0123' },
  ],
  alerts: [{ kind: 'image-cleanup', tone: 'failed', label: 'Image cleanup reconcile failed' }],
  at: '2026-11-18T09:00:00Z',
};

describe('StartingPointCard', () => {
  it('is a STARTED card in the timeline style with the headline', () => {
    render(() => <StartingPointCard event={event} />);
    const card = screen.getByTestId('activity-card');
    expect(card.getAttribute('data-card-type')).toBe('started');
    expect(screen.getByTestId('starting-point-headline').textContent).toContain(
      'Started from sp-core-clean',
    );
    expect(screen.getByTestId('starting-point-name').textContent).toBe('sp-core-clean');
    expect(screen.getByTestId('starting-point-headline').getAttribute('title')).toContain(
      'Artifact: sha256:0123456789abcdef0123',
    );
    const alert = screen.getByTestId('starting-point-alert-image-cleanup');
    expect(alert.getAttribute('data-tone')).toBe('failed');
  });

  it('shows the details when expanded, and hides them again', () => {
    render(() => <StartingPointCard event={event} />);
    expect(screen.queryByTestId('starting-point-details')).toBeNull();
    fireEvent.click(screen.getByTestId('card-expand-button'));
    expect(screen.getByTestId('starting-point-details').textContent).toContain(
      'sha256:0123456789abcdef0123',
    );
    fireEvent.click(screen.getByTestId('card-expand-button'));
    expect(screen.queryByTestId('starting-point-details')).toBeNull();
  });
});
