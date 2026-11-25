/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The forms money may take on a WebUI surface (specs/WebUI-PRD.md § WUI-AREQ1,
 * amended 2026-11-25), as one check that the unit tests and the Playwright
 * specs share:
 *
 * - a cost is shown in subscription-equivalent dollars: the session cost chips
 *   (`session-cost-chip` on a card or list row, `status-chip-cost` and
 *   `status-chip-rate` in the task page's status row);
 * - an API-rate equivalent appears only inside a detail popup (`role="dialog"`)
 *   or detail area (`data-money="detail"`, such as the budget card's spend),
 *   where the surface labels it (its own tests assert the labels);
 * - a saving is labelled as one (`Saved vs API rates`, `Cost more than API rates`);
 * - a budget amount the operator authorizes (`data-money="top-up"`: the budget
 *   card's top-ups, in the ceiling's unit) is not a cost.
 *
 * Any other amount (a dollar or other currency figure, or a `/h` rate) is
 * unlabelled money, and a figure labelled as an API-rate equivalent outside a
 * popup is reported apart.
 */

/** What {@link moneyForms} found under a root element. */
export interface MoneyForms {
  /** Each amount in no allowed form, with the text of the element it sits in. */
  unlabelled: string[];
  /** Each amount labelled as an API-rate equivalent outside a detail popup. */
  apiRateOutsidePopup: string[];
  /** The text of each subscription-equivalent cost chip, in document order. */
  chips: string[];
}

/**
 * The money under `root`, sorted into its allowed forms and the rest.
 *
 * Self-contained, so that a Playwright spec can run it in the page:
 * `await locator.evaluate(moneyForms)`. It reads no module-level binding.
 */
export function moneyForms(root: Element): MoneyForms {
  const amount = /[$€£¥]\s?\d|\d\s?\/h\b/;
  const amounts = /[~-]?[$€£¥]\s?\d[\d,]*(?:\.\d+)?(?:\s?\/h\b)?|\d[\d,.]*\s?\/h\b/g;
  const chipSelector =
    '[data-testid="session-cost-chip"], [data-testid="status-chip-cost"], [data-testid="status-chip-rate"]';
  const apiRateLabel = /API-equivalent|API-rate equivalent|at API rates/;
  const savingsLabel = /Saved vs API rates|Cost more than API rates/;

  const found: MoneyForms = { unlabelled: [], apiRateOutsidePopup: [], chips: [] };
  const chips = new Set<Element>();
  const doc = root.ownerDocument;
  const walker = doc.createTreeWalker(root, 4 /* NodeFilter.SHOW_TEXT */);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const text = node.textContent ?? '';
    const element = node.parentElement;
    if (!element || !amount.test(text) || element.closest('script, style')) continue;
    const chip = element.closest(chipSelector);
    if (chip) {
      chips.add(chip);
      continue;
    }
    if (element.closest('[role="dialog"], [data-money="detail"], [data-money="top-up"]')) {
      continue;
    }
    // The label sits beside the figure: the row the figure's element is in.
    const row = (element.parentElement ?? element).textContent ?? text;
    for (const match of text.match(amounts) ?? []) {
      if (savingsLabel.test(row)) continue;
      const where = `${match} in "${row.trim().slice(0, 120)}"`;
      if (apiRateLabel.test(row)) found.apiRateOutsidePopup.push(where);
      else found.unlabelled.push(where);
    }
  }
  found.chips = [...chips].map(chip => (chip.textContent ?? '').trim());
  return found;
}
