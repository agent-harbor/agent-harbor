/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, type Locator } from '@playwright/test';

/**
 * The dashboard launcher's agent picker: the shared `ModelsDropdown`
 * (webui/shared/src/components/common/ModelsDropdown.tsx), rendered by the
 * draft card with `data-testid="model-selector"`.
 *
 * Its public surface: the control (`group` "Selected models") holds one chip
 * per chosen agent ([− count +] name [×], buttons "Fewer <name> agents",
 * "More <name> agents", "Remove <name>") or the placeholder; the toggle
 * (`aria-haspopup="listbox"`, "Open model list" / "Close") opens a listbox
 * whose first row is the "Type to filter..." input and whose options each
 * carry − count + (named like the chip's: "Fewer <name> agents", "More <name>
 * agents") and the display name. A model is shown by its display name
 * (model-names.json: the dashboard's "Codex latest" is "Codex", "Claude-code
 * latest" is "Claude Code"), the value it stands for in its tooltip.
 */
export class ModelsDropdownDriver {
  readonly root: Locator;
  readonly control: Locator;
  readonly toggle: Locator;
  readonly list: Locator;
  readonly filter: Locator;
  readonly options: Locator;
  readonly chips: Locator;

  constructor(scope: Locator) {
    this.root = scope.getByTestId('model-selector');
    this.control = this.root.getByRole('group', { name: 'Selected models', exact: true });
    this.toggle = this.root.locator('button[aria-haspopup="listbox"]');
    this.list = this.root.getByRole('listbox');
    this.filter = this.list.getByPlaceholder('Type to filter...');
    this.options = this.list.getByRole('option');
    this.chips = this.control
      .getByRole('listitem')
      .filter({ has: this.root.page().getByRole('button', { name: /^Remove / }) });
  }

  /** Opens the list through the toggle (a no-op when it is open) and waits for the focused filter. */
  async open(): Promise<void> {
    if ((await this.toggle.getAttribute('aria-expanded')) !== 'true') {
      await this.toggle.click();
    }
    await expect(this.toggle).toHaveAttribute('aria-expanded', 'true');
    await expect(this.filter).toBeFocused();
  }

  /** Closes the list with Escape from the filter input. */
  async close(): Promise<void> {
    await this.filter.press('Escape');
    await expect(this.toggle).toHaveAttribute('aria-expanded', 'false');
    await expect(this.list).toHaveCount(0);
  }

  /** The list option whose display name is `label`. */
  option(label: string): Locator {
    return this.options.filter({
      has: this.root.page().getByText(label, { exact: true }),
    });
  }

  /** An option's (or a chip's) instance count. */
  count(row: Locator): Locator {
    return row.locator('span').first();
  }

  /** An option's + ("More <name> agents"). */
  optionIncrement(option: Locator): Locator {
    return option.getByRole('button', { name: /^More .+ agents$/ });
  }

  /** An option's − ("Fewer <name> agents"). */
  optionDecrement(option: Locator): Locator {
    return option.getByRole('button', { name: /^Fewer .+ agents$/ });
  }

  /** The chip of the chosen agent named `label`. */
  chip(label: string): Locator {
    return this.chips.filter({
      has: this.root.page().getByRole('button', { name: `Remove ${label}`, exact: true }),
    });
  }

  chipIncrement(label: string): Locator {
    return this.control.getByRole('button', { name: `More ${label} agents`, exact: true });
  }

  chipDecrement(label: string): Locator {
    return this.control.getByRole('button', { name: `Fewer ${label} agents`, exact: true });
  }

  chipRemove(label: string): Locator {
    return this.control.getByRole('button', { name: `Remove ${label}`, exact: true });
  }
}
