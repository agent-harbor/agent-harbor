/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Availability } from './comparison-data';

const labels: Record<Availability, string> = {
  shipped: 'Available',
  planned: 'Planned',
};

const styles: Record<Availability, string> = {
  shipped: 'border-primary/50 text-primary',
  planned: 'border-secondary/60 text-secondary',
};

/**
 * Says in words whether an Agent Harbor capability ships today or is planned.
 * The color only repeats what the word says, so the state never depends on
 * color alone (WCAG 2.2, 1.4.1 Use of Color).
 */
export default function AvailabilityBadge({ availability }: { availability: Availability }) {
  return (
    <span
      data-availability={availability}
      className={`inline-block shrink-0 border px-1.5 py-0.5 font-label text-[10px] font-bold uppercase tracking-widest ${styles[availability]}`}
    >
      {labels[availability]}
    </span>
  );
}
