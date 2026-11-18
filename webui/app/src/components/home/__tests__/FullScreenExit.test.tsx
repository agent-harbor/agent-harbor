/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WHOME-AREQ3 (specs/WebUI-PRD.md): in the sidebar's full-screen mode
 * (`/dashboard`), the button again or Escape returns to the page the operator
 * came from; reached directly, it returns to the home page.
 */

import { MemoryRouter, Route, createMemoryHistory, useNavigate } from '@solidjs/router';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import { FullScreenExit } from '../FullScreenExit';

afterEach(() => cleanup());

function Conversation() {
  const navigate = useNavigate();
  return (
    <button
      data-testid="go-fullscreen"
      onClick={() => navigate('/dashboard', { state: { fullScreenFrom: '/c/abc' } })}
    >
      conversation
    </button>
  );
}

function Dashboard() {
  return (
    <div data-testid="dashboard">
      <input data-testid="dashboard-input" />
      <FullScreenExit />
    </div>
  );
}

function setup(start: string) {
  const history = createMemoryHistory();
  history.set({ value: start });
  render(() => (
    <MemoryRouter history={history}>
      <Route path="/c/:id" component={Conversation} />
      <Route path="/home" component={() => <div data-testid="home" />} />
      <Route path="/dashboard" component={Dashboard} />
    </MemoryRouter>
  ));
  return history;
}

describe('FullScreenExit', () => {
  it('Escape goes back to the page that opened the full-screen mode', async () => {
    setup('/c/abc');
    fireEvent.click(await screen.findByTestId('go-fullscreen'));
    await screen.findByTestId('dashboard');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(await screen.findByTestId('go-fullscreen')).toBeTruthy();
  });

  it('the exit button does the same', async () => {
    setup('/c/abc');
    fireEvent.click(await screen.findByTestId('go-fullscreen'));
    fireEvent.click(await screen.findByTestId('fullscreen-exit'));
    expect(await screen.findByTestId('go-fullscreen')).toBeTruthy();
  });

  it('reached directly, it returns to the home page', async () => {
    setup('/dashboard');
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(await screen.findByTestId('home')).toBeTruthy();
  });

  it('leaves Escape to a field or a dialog that has the focus', async () => {
    setup('/dashboard');
    const input = await screen.findByTestId('dashboard-input');
    fireEvent.keyDown(input, { key: 'Escape' });
    expect(screen.getByTestId('dashboard')).toBeTruthy();
    const dialog = document.createElement('div');
    dialog.setAttribute('role', 'dialog');
    document.body.appendChild(dialog);
    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.getByTestId('dashboard')).toBeTruthy();
    dialog.remove();
  });

  it('leaves Escape to whatever consumed it first (an open list closing)', async () => {
    setup('/dashboard');
    await screen.findByTestId('dashboard');
    const consume = (e: KeyboardEvent) => e.preventDefault();
    document.addEventListener('keydown', consume, { capture: true });
    fireEvent.keyDown(document, { key: 'Escape' });
    document.removeEventListener('keydown', consume, { capture: true });
    expect(screen.getByTestId('dashboard')).toBeTruthy();
  });
});
