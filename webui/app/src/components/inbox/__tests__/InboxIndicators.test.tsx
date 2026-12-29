/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The originating-session and tag pills (specs/Design-System/WebUI/inbox-page.md
 * INBP-17; WINBOX-REQ4, AFB-REQ8): each is a native `<button type="button">`
 * (a Tab stop the platform activates with Enter and Space), its activation sets
 * the search to `session:<id>` or `tag:<tag>`, and it never reaches the element
 * around it (a card's click handler, a form's submit).
 *
 * Mock justification: none; the component is rendered over a fixture item from
 * the inbox stand-ins.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { InboxItem } from '@agent-harbor/rest-client';

import { storyInboxPageItems } from '../../../stand-ins/inbox';
import { InboxIndicators, originLabel } from '../InboxIndicators';

const [base] = storyInboxPageItems(1) as [InboxItem];
const item: InboxItem = { ...base, tags: ['bios', 'sitting at:desk'] };

afterEach(cleanup);

/** The pills inside a clickable card and a form, with the handlers spied on. */
function renderInCard(search = '', shown: InboxItem = item) {
  const onSearch = vi.fn();
  const onCard = vi.fn();
  const onSubmit = vi.fn((event: Event) => event.preventDefault());
  render(() => (
    <form onSubmit={onSubmit}>
      <div data-testid="card" onClick={onCard}>
        <InboxIndicators item={shown} search={search} onSearch={onSearch} />
      </div>
    </form>
  ));
  return { onSearch, onCard, onSubmit };
}

describe('inbox indicators', () => {
  it('inbp17_each_pill_is_a_native_button_tab_stop', () => {
    renderInCard();
    const pills = [
      screen.getByTestId('inbox-session-pill'),
      ...screen.getAllByTestId('inbox-tag-pill'),
    ];
    expect(pills).toHaveLength(3);
    for (const pill of pills) {
      // A native button: Enter and Space activate it as a click on every
      // platform, and Tab reaches it.
      expect(pill.tagName).toBe('BUTTON');
      expect(pill.getAttribute('type')).toBe('button');
      expect(pill.hasAttribute('tabindex')).toBe(false);
      pill.focus();
      expect(document.activeElement).toBe(pill);
    }
    expect(screen.getAllByTestId('inbox-tag-pill').map(pill => pill.textContent)).toEqual([
      '#bios',
      '#sitting at:desk',
    ]);
  });

  it('inbp17_a_tag_pill_sets_the_tag_search_and_stops_there', () => {
    const { onSearch, onCard, onSubmit } = renderInCard();
    const [bios, spaced] = screen.getAllByTestId('inbox-tag-pill') as [HTMLElement, HTMLElement];
    fireEvent.click(bios);
    expect(onSearch).toHaveBeenLastCalledWith('tag:bios');
    // A tag with a space is quoted, so it stays one term.
    fireEvent.click(spaced);
    expect(onSearch).toHaveBeenLastCalledWith('tag:"sitting at:desk"');
    // Neither click reached the card or submitted the form.
    expect(onCard).not.toHaveBeenCalled();
    expect(onSubmit).not.toHaveBeenCalled();
  });

  it('inbp17_the_session_pill_sets_the_session_search_by_id', () => {
    const { onSearch, onCard } = renderInCard();
    const pill = screen.getByTestId('inbox-session-pill');
    expect(pill.getAttribute('title')).toBe(originLabel(item));
    fireEvent.click(pill);
    expect(onSearch).toHaveBeenCalledWith(`session:${item.session!.id}`);
    expect(onCard).not.toHaveBeenCalled();
  });

  it('inbp17_the_pill_of_the_active_search_is_pressed', () => {
    renderInCard('tag:BIOS');
    const [bios, spaced] = screen.getAllByTestId('inbox-tag-pill') as [HTMLElement, HTMLElement];
    expect(bios.getAttribute('aria-pressed')).toBe('true');
    expect(spaced.getAttribute('aria-pressed')).toBe('false');
    expect(screen.getByTestId('inbox-session-pill').getAttribute('aria-pressed')).toBe('false');
  });

  it('inbp17_an_item_without_tags_shows_only_its_session', () => {
    renderInCard('', { ...base, tags: [] });
    expect(screen.queryAllByTestId('inbox-tag-pill')).toHaveLength(0);
    expect(screen.getByTestId('inbox-session-pill')).toBeTruthy();
  });
});
