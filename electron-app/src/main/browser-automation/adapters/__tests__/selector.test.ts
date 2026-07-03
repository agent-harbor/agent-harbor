/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for Selector interface and SelectorBuilder class.
 * Uses mock Frame to test selector logic without browser automation.
 */

import { test, expect } from '@playwright/test';
import type { Frame, ElementHandle } from 'playwright';
import {
  SelectorBuilder,
  selector,
  testId,
  ariaLabel,
  role,
  fromSelector,
  type Selector,
} from '../selector.js';
import { ChatError } from '../errors.js';
import type { AutomationBrowserRuntime } from '../runtime.js';

/**
 * Create a mock Frame for testing.
 * Allows configuration of which selectors match elements.
 */
function createMockFrame(elementMap: Map<string, ElementHandle | null> = new Map()): Frame {
  return {
    $: async (sel: string) => elementMap.get(sel) ?? null,
    $$: async (sel: string) => {
      const el = elementMap.get(sel);
      return el ? [el] : [];
    },
  } as unknown as Frame;
}

/**
 * Create a mock ElementHandle.
 */
function createMockElement(id: string = 'mock-element'): ElementHandle {
  return {
    id,
    evaluate: async () => null,
    focus: async () => {},
    fill: async () => {},
    click: async () => {},
    isVisible: async () => true,
  } as unknown as ElementHandle;
}

test.describe('SelectorBuilder', () => {
  test('should create selector with primary only', () => {
    const sel = new SelectorBuilder('[data-testid="submit"]');

    expect(sel.primary).toBe('[data-testid="submit"]');
    expect(sel.fallbacks).toEqual([]);
    expect(sel.description).toBe('');
  });

  test('should add fallbacks with chaining', () => {
    const sel = new SelectorBuilder('[data-testid="submit"]')
      .withFallback('button[type="submit"]')
      .withFallback('.submit-btn');

    expect(sel.primary).toBe('[data-testid="submit"]');
    expect(sel.fallbacks).toEqual(['button[type="submit"]', '.submit-btn']);
  });

  test('should set description', () => {
    const sel = new SelectorBuilder('[data-testid="submit"]').withDescription('Submit button');

    expect(sel.description).toBe('Submit button');
  });

  test('should return all selectors in order', () => {
    const sel = new SelectorBuilder('[data-testid="submit"]')
      .withFallback('button[type="submit"]')
      .withFallback('.submit-btn');

    const all = sel.all();

    expect(all).toEqual(['[data-testid="submit"]', 'button[type="submit"]', '.submit-btn']);
  });

  test('should convert to string for debugging', () => {
    const sel = new SelectorBuilder('[data-testid="submit"]')
      .withFallback('button[type="submit"]')
      .withDescription('Submit button');

    const str = sel.toString();

    expect(str).toContain('[data-testid="submit"]');
    expect(str).toContain('+1 fallbacks');
    expect(str).toContain('Submit button');
  });

  test('should convert to plain Selector object', () => {
    const builder = new SelectorBuilder('[data-testid="submit"]')
      .withFallback('button[type="submit"]')
      .withObservation({
        observedAt: '2026-07-03',
        browserMajorRange: { min: 130, max: 133 },
        notes: 'Current composer UI',
      })
      .withDescription('Submit button');

    const sel: Selector = builder.toSelector();

    expect(sel.primary).toBe('[data-testid="submit"]');
    expect(sel.fallbacks).toEqual(['button[type="submit"]']);
    expect(sel.description).toBe('Submit button');
    expect(sel.observations).toEqual([
      {
        observedAt: '2026-07-03',
        browserMajorRange: { min: 130, max: 133 },
        notes: 'Current composer UI',
      },
    ]);

    // Should be a plain object, not SelectorBuilder
    expect(sel).not.toBeInstanceOf(SelectorBuilder);
  });
});

test.describe('SelectorBuilder.findOn', () => {
  test('should find element with primary selector', async () => {
    const mockElement = createMockElement('primary-el');
    const mockFrame = createMockFrame(new Map([['[data-testid="submit"]', mockElement]]));

    const sel = selector('[data-testid="submit"]');
    const element = await sel.findOn(mockFrame);

    expect(element).toBe(mockElement);
  });

  test('should find element with fallback selector', async () => {
    const mockElement = createMockElement('fallback-el');
    const mockFrame = createMockFrame(
      new Map([
        // Primary not found, but fallback exists
        ['button[type="submit"]', mockElement],
      ]),
    );

    const sel = selector('[data-testid="submit"]').withFallback('button[type="submit"]');

    const element = await sel.findOn(mockFrame);

    expect(element).toBe(mockElement);
  });

  test('should try selectors in order', async () => {
    const primaryElement = createMockElement('primary-el');
    const fallbackElement = createMockElement('fallback-el');
    const mockFrame = createMockFrame(
      new Map([
        ['[data-testid="submit"]', primaryElement],
        ['button[type="submit"]', fallbackElement],
      ]),
    );

    const sel = selector('[data-testid="submit"]').withFallback('button[type="submit"]');

    // Should return primary even though fallback also exists
    const element = await sel.findOn(mockFrame);
    expect(element).toBe(primaryElement);
  });

  test('should return null when no selectors match', async () => {
    const mockFrame = createMockFrame(new Map());

    const sel = selector('[data-testid="submit"]').withFallback('button[type="submit"]');

    const element = await sel.findOn(mockFrame);

    expect(element).toBeNull();
  });

  test('should handle invalid selectors gracefully', async () => {
    const validElement = createMockElement('valid-el');

    // Create a mock frame that throws on invalid selector
    const mockFrame = {
      $: async (sel: string) => {
        if (sel === 'invalid[[[selector') {
          throw new Error('Invalid selector');
        }
        if (sel === '[data-testid="valid"]') {
          return validElement;
        }
        return null;
      },
    } as unknown as Frame;

    const sel = selector('invalid[[[selector').withFallback('[data-testid="valid"]');

    // Should skip invalid and find with valid fallback
    const element = await sel.findOn(mockFrame);
    expect(element).toBe(validElement);
  });
});

test.describe('SelectorBuilder.waitOn', () => {
  test('should return immediately when element exists', async () => {
    const mockElement = createMockElement('test-el');
    const mockFrame = createMockFrame(new Map([['[data-testid="submit"]', mockElement]]));

    const sel = selector('[data-testid="submit"]');
    const startTime = Date.now();
    const element = await sel.waitOn(mockFrame);
    const elapsed = Date.now() - startTime;

    expect(element).toBe(mockElement);
    // Should complete quickly (less than 500ms polling interval)
    expect(elapsed).toBeLessThan(500);
  });

  test('should throw ChatError on timeout', async () => {
    const mockFrame = createMockFrame(new Map());
    const runtime: AutomationBrowserRuntime = {
      browserFamily: 'chromium',
      chromium: { raw: '131.0.6778.85', major: 131, minor: 0, patch: 6778, build: 85 },
    };

    const sel = selector('[data-testid="submit"]')
      .withObservation({
        observedAt: '2026-07-03',
        browserMajorRange: { min: 130, max: 133 },
        notes: 'Observed on the current supported runtime band',
      })
      .withDescription('Submit button');

    let errorCaught: unknown = null;
    try {
      await sel.waitOn(mockFrame, { timeout: 200, runtime });
    } catch (e) {
      errorCaught = e;
    }

    expect(errorCaught).not.toBeNull();
    expect(ChatError.isChatError(errorCaught)).toBe(true);
    if (ChatError.isChatError(errorCaught)) {
      expect(errorCaught.code).toBe('ElementNotFound');
      expect(errorCaught.message).toContain('Submit button');
      expect(errorCaught.details?.runtime).toMatchObject({
        browserFamily: 'chromium',
      });
      expect(errorCaught.details?.observations).toEqual([
        {
          observedAt: '2026-07-03',
          browserMajorRange: { min: 130, max: 133 },
          notes: 'Observed on the current supported runtime band',
        },
      ]);
    }
  });

  test('should respect custom timeout', async () => {
    const mockFrame = createMockFrame(new Map());

    const sel = selector('[data-testid="submit"]');
    const startTime = Date.now();

    try {
      await sel.waitOn(mockFrame, { timeout: 300 });
    } catch {
      // Expected to throw
    }

    const elapsed = Date.now() - startTime;
    // Should wait approximately the timeout duration
    expect(elapsed).toBeGreaterThanOrEqual(290);
    expect(elapsed).toBeLessThan(600);
  });

  test('should find element that appears during wait', async () => {
    let callCount = 0;
    const mockElement = createMockElement('delayed-el');

    // Element appears on third call
    const mockFrame = {
      $: async (sel: string) => {
        callCount++;
        if (sel === '[data-testid="submit"]' && callCount >= 3) {
          return mockElement;
        }
        return null;
      },
    } as unknown as Frame;

    const sel = selector('[data-testid="submit"]');
    const element = await sel.waitOn(mockFrame, { timeout: 2000 });

    expect(element).toBe(mockElement);
    expect(callCount).toBeGreaterThanOrEqual(3);
  });
});

test.describe('SelectorBuilder.findAllOn', () => {
  test('should find all matching elements', async () => {
    const el1 = createMockElement('el-1');
    const el2 = createMockElement('el-2');

    const mockFrame = {
      $$: async (sel: string) => {
        if (sel === '.chat-item') {
          return [el1, el2];
        }
        return [];
      },
      $: async () => null,
    } as unknown as Frame;

    const sel = selector('.chat-item');
    const elements = await sel.findAllOn(mockFrame);

    expect(elements).toHaveLength(2);
    expect(elements[0]).toBe(el1);
    expect(elements[1]).toBe(el2);
  });

  test('should return empty array when no matches', async () => {
    const mockFrame = {
      $$: async () => [],
      $: async () => null,
    } as unknown as Frame;

    const sel = selector('.nonexistent');
    const elements = await sel.findAllOn(mockFrame);

    expect(elements).toHaveLength(0);
  });

  test('should use first selector that has matches', async () => {
    const fallbackEl = createMockElement('fallback-el');

    const mockFrame = {
      $$: async (sel: string) => {
        if (sel === '[data-testid="item"]') {
          return []; // Primary has no matches
        }
        if (sel === '.item') {
          return [fallbackEl]; // Fallback has matches
        }
        return [];
      },
      $: async () => null,
    } as unknown as Frame;

    const sel = selector('[data-testid="item"]').withFallback('.item');

    const elements = await sel.findAllOn(mockFrame);

    expect(elements).toHaveLength(1);
    expect(elements[0]).toBe(fallbackEl);
  });
});

test.describe('SelectorBuilder.existsOn', () => {
  test('should return true when element exists', async () => {
    const mockElement = createMockElement('test-el');
    const mockFrame = createMockFrame(new Map([['[data-testid="submit"]', mockElement]]));

    const sel = selector('[data-testid="submit"]');
    const exists = await sel.existsOn(mockFrame);

    expect(exists).toBe(true);
  });

  test('should return false when element does not exist', async () => {
    const mockFrame = createMockFrame(new Map());

    const sel = selector('[data-testid="submit"]');
    const exists = await sel.existsOn(mockFrame);

    expect(exists).toBe(false);
  });
});

test.describe('selector helper function', () => {
  test('should create SelectorBuilder', () => {
    const sel = selector('[data-testid="submit"]');

    expect(sel).toBeInstanceOf(SelectorBuilder);
    expect(sel.primary).toBe('[data-testid="submit"]');
  });

  test('should support chaining', () => {
    const sel = selector('[data-testid="submit"]')
      .withFallback('button[type="submit"]')
      .withDescription('Submit button');

    expect(sel.primary).toBe('[data-testid="submit"]');
    expect(sel.fallbacks).toHaveLength(1);
    expect(sel.description).toBe('Submit button');
  });
});

test.describe('testId helper function', () => {
  test('should create selector for data-testid', () => {
    const sel = testId('submit-button');

    expect(sel.primary).toBe('[data-testid="submit-button"]');
  });

  test('should support chaining', () => {
    const sel = testId('submit-button')
      .withFallback('button[type="submit"]')
      .withDescription('Submit button');

    expect(sel.primary).toBe('[data-testid="submit-button"]');
    expect(sel.fallbacks).toContain('button[type="submit"]');
    expect(sel.description).toBe('Submit button');
  });
});

test.describe('ariaLabel helper function', () => {
  test('should create selector for aria-label', () => {
    const sel = ariaLabel('Send message');

    expect(sel.primary).toBe('[aria-label="Send message"]');
  });

  test('should support chaining', () => {
    const sel = ariaLabel('Send message')
      .withFallback('[data-testid="send"]')
      .withDescription('Send button');

    expect(sel.primary).toBe('[aria-label="Send message"]');
    expect(sel.fallbacks).toContain('[data-testid="send"]');
  });
});

test.describe('role helper function', () => {
  test('should create selector for role only', () => {
    const sel = role('button');

    expect(sel.primary).toBe('[role="button"]');
  });

  test('should create selector for role with name', () => {
    const sel = role('button', 'Submit');

    expect(sel.primary).toBe('[role="button"][aria-label="Submit"]');
  });

  test('should support chaining', () => {
    const sel = role('textbox', 'Message')
      .withFallback('textarea')
      .withDescription('Message input');

    expect(sel.primary).toBe('[role="textbox"][aria-label="Message"]');
    expect(sel.fallbacks).toContain('textarea');
  });
});

test.describe('fromSelector helper function', () => {
  test('should create SelectorBuilder from Selector object', () => {
    const selectorObj: Selector = {
      primary: '[data-testid="submit"]',
      fallbacks: ['button[type="submit"]', '.submit-btn'],
      description: 'Submit button',
    };

    const builder = fromSelector(selectorObj);

    expect(builder).toBeInstanceOf(SelectorBuilder);
    expect(builder.primary).toBe('[data-testid="submit"]');
    expect(builder.fallbacks).toEqual(['button[type="submit"]', '.submit-btn']);
    expect(builder.description).toBe('Submit button');
  });

  test('should handle Selector with empty fallbacks', () => {
    const selectorObj: Selector = {
      primary: '[data-testid="submit"]',
      fallbacks: [],
      description: '',
    };

    const builder = fromSelector(selectorObj);

    expect(builder.fallbacks).toEqual([]);
    expect(builder.description).toBe('');
  });

  test('should allow further chaining', () => {
    const selectorObj: Selector = {
      primary: '[data-testid="submit"]',
      fallbacks: [],
      description: '',
    };

    const builder = fromSelector(selectorObj)
      .withFallback('.new-fallback')
      .withDescription('New description');

    expect(builder.fallbacks).toEqual(['.new-fallback']);
    expect(builder.description).toBe('New description');
  });
});

test.describe('Selector interface implementation', () => {
  test('SelectorBuilder should implement Selector interface', () => {
    const builder: Selector = new SelectorBuilder('[data-testid="submit"]')
      .withFallback('button')
      .withDescription('Submit');

    // Should satisfy Selector interface
    expect(builder.primary).toBe('[data-testid="submit"]');
    expect(builder.fallbacks).toEqual(['button']);
    expect(builder.description).toBe('Submit');
  });

  test('should be usable where Selector is expected', () => {
    // Function that accepts Selector interface
    function useSelector(sel: Selector): string {
      return `Primary: ${sel.primary}, Fallbacks: ${sel.fallbacks.length}, Desc: ${sel.description}`;
    }

    const builder = selector('[data-testid="test"]')
      .withFallback('.fallback')
      .withDescription('Test element');

    const result = useSelector(builder);

    expect(result).toBe('Primary: [data-testid="test"], Fallbacks: 1, Desc: Test element');
  });
});
