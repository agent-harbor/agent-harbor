/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Splitting a localized sentence around its link placeholder
 * (message-link.ts; specs/Localization.md § Message API).
 *
 * @vitest-environment node
 */

import { describe, expect, it } from 'vitest';

import { aroundLink, LINK_MARK } from './message-link';

const FSI = '\u2068';
const RLI = '\u2067';
const PDI = '\u2069';

describe('aroundLink', () => {
  it('splits at a mark in the middle', () => {
    expect(aroundLink(`Go to the ${LINK_MARK} and create a key.`)).toEqual([
      'Go to the ',
      ' and create a key.',
    ]);
  });

  it('splits at a mark at the start or the end', () => {
    expect(aroundLink(`${LINK_MARK} first.`)).toEqual(['', ' first.']);
    expect(aroundLink(`Last: ${LINK_MARK}`)).toEqual(['Last: ', '']);
  });

  it('puts the link after the text, separated by a space, when the mark is missing', () => {
    expect(aroundLink('No link here.')).toEqual(['No link here. ', '']);
  });

  it('drops the bidi isolation marks around the mark', () => {
    expect(aroundLink(`before ${FSI}${LINK_MARK}${PDI} after`)).toEqual(['before ', ' after']);
    expect(aroundLink(`before ${RLI}${LINK_MARK}${PDI} after`)).toEqual(['before ', ' after']);
    // Isolates around other placeholders are left alone.
    expect(aroundLink(`${FSI}x${PDI} ${FSI}${LINK_MARK}${PDI}`)).toEqual([`${FSI}x${PDI} `, '']);
  });

  it('keeps the first of repeated marks and removes the others', () => {
    expect(aroundLink(`a ${LINK_MARK} b ${FSI}${LINK_MARK}${PDI} c`)).toEqual(['a ', ' b  c']);
  });
});
