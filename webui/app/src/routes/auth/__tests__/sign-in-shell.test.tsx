/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WSIGN-AREQ2 (specs/WebUI-PRD.md): the hub's sign-in pages on the shared
 * `SignInShell`, with "Keep me signed in". These tests render the real
 * `/auth/password` and `/auth/passkey` routes and check what the requirement
 * names: the checkbox's default and that `keepSignedIn` is sent only when it is
 * checked (and carried to the passkey step), the keyboard contract, the busy
 * state, and each message, including the two states the requirement adds (no
 * password set, with the hub's own command; throttled, counting down).
 *
 * Mock justification: `fetch` is a stub that answers as the hub does, because
 * these component tests run without a hub; the hub's side is covered against a
 * real server in `crates/ah-rest-server/tests/webui_sessions.rs` and, in a
 * browser against a real hub, by
 * `webui/e2e-tests/sign-in/e2e_webui_sign_in_keep_signed_in.spec.ts`.
 * `navigator.credentials` is a stub because jsdom has no WebAuthn; it returns
 * fixed bytes, and only the request the page builds from them is checked.
 * `window.location` is replaced because jsdom cannot navigate. The password is
 * an invented fixture.
 */

import { MemoryRouter, Route } from '@solidjs/router';
import { MetaProvider } from '@solidjs/meta';
import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { JSX } from 'solid-js';
import {
  PasswordSignInView,
  type PasswordSignInViewProps,
} from '@agent-harbor/webui-shared/components/sign-in/index';

import * as signInStories from '../../../stories/SignIn.stories';
import PasskeySignInRoute from '../passkey';
import PasswordSignInRoute from '../password';

const PASSWORD = 'an-invented-password-for-tests';

/** The parts of a story this file renders: its args, or its own render. */
interface StoryLike {
  args?: Partial<PasswordSignInViewProps>;
  render?: (args: PasswordSignInViewProps) => JSX.Element;
}

function jsonResponse(status: number, body: unknown, headers: Record<string, string> = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/json', ...headers },
  });
}

interface Recorded {
  url: string;
  init: RequestInit | undefined;
}

let requests: Recorded[] = [];

/**
 * A hub that answers the sign-in methods with `mode`, and the password (and
 * passkey) routes with `answer`. `answer` may return a promise that the test
 * holds open to observe the busy state.
 */
function stubHub(
  mode: 'password' | 'passkey' | 'password+passkey',
  answer: (url: string, init: RequestInit | undefined) => Response | Promise<Response>,
  offered: { password?: boolean; passkey?: boolean } = {},
) {
  requests = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : input.toString();
    requests.push({ url, init });
    if (url.endsWith('/api/v1/auth/webui/sign-in')) {
      return jsonResponse(200, {
        mode,
        password: offered.password ?? mode !== 'passkey',
        passkey: offered.passkey ?? mode !== 'password',
        enrol: false,
        required: true,
      });
    }
    return answer(url, init);
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

function bodyOf(route: string): Record<string, unknown>[] {
  return requests
    .filter(request => request.url === route)
    .map(request => JSON.parse(String(request.init?.body)) as Record<string, unknown>);
}

const originalLocation = window.location;
let replaceSpy: ReturnType<typeof vi.fn>;

function stubLocation(href = 'http://localhost:39030/auth/password') {
  replaceSpy = vi.fn();
  const url = new URL(href);
  Object.defineProperty(window, 'location', {
    configurable: true,
    value: {
      href,
      origin: url.origin,
      protocol: url.protocol,
      hostname: url.hostname,
      pathname: url.pathname,
      search: url.search,
      hash: url.hash,
      replace: replaceSpy,
      reload: vi.fn(),
    },
  });
}

function renderPage(page: 'password' | 'passkey') {
  const component = page === 'password' ? PasswordSignInRoute : PasskeySignInRoute;
  return render(() => (
    <MetaProvider>
      <MemoryRouter>
        <Route path="*" component={component} />
      </MemoryRouter>
    </MetaProvider>
  ));
}

async function passwordField(): Promise<HTMLInputElement> {
  return (await screen.findByLabelText('Password')) as HTMLInputElement;
}

async function submit(password = PASSWORD) {
  const field = await passwordField();
  await fireEvent.input(field, { target: { value: password } });
  await fireEvent.submit(field.form as HTMLFormElement);
}

/** The elements a Tab press visits, in order: no element here sets a positive tabindex. */
function tabbable(): HTMLElement[] {
  return Array.from(
    document.body.querySelectorAll<HTMLElement>(
      'a[href], button, input, select, textarea, [tabindex]:not([tabindex="-1"])',
    ),
  ).filter(element => !(element as HTMLButtonElement).disabled);
}

beforeEach(() => {
  stubLocation();
  localStorage.clear();
  sessionStorage.clear();
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  Object.defineProperty(window, 'location', { configurable: true, value: originalLocation });
});

describe('WSIGN-AREQ2 sign-in pages', () => {
  it('wsign_areq2_keep_signed_in_is_sent_only_when_checked', async () => {
    stubHub('password', () => new Response(null, { status: 204 }));
    renderPage('password');

    const keep = (await screen.findByRole('checkbox', {
      name: /Keep me signed in on this device/,
    })) as HTMLInputElement;
    expect(keep.checked).toBe(false);
    expect(screen.getByText('Not for shared computers')).toBeTruthy();

    // Unchecked: the body carries the password and nothing else.
    await submit();
    await vi.waitFor(() => expect(bodyOf('/api/v1/auth/password/session')).toHaveLength(1));
    expect(bodyOf('/api/v1/auth/password/session')[0]).toEqual({ password: PASSWORD });

    // Checked: the body says so.
    cleanup();
    stubHub('password', () => new Response(null, { status: 204 }));
    renderPage('password');
    await fireEvent.click(
      await screen.findByRole('checkbox', { name: /Keep me signed in on this device/ }),
    );
    await submit();
    await vi.waitFor(() => expect(bodyOf('/api/v1/auth/password/session')).toHaveLength(1));
    expect(bodyOf('/api/v1/auth/password/session')[0]).toEqual({
      password: PASSWORD,
      keepSignedIn: true,
    });

    // The page stores nothing about the choice.
    expect(localStorage.length).toBe(0);
    expect(sessionStorage.length).toBe(0);
    expect(document.cookie).toBe('');

    // Both factors: the choice made on the password step goes with the passkey
    // step too, so it is asked once.
    cleanup();
    const bytes = (text: string) => new TextEncoder().encode(text).buffer;
    vi.stubGlobal('navigator', {
      ...navigator,
      credentials: {
        get: vi.fn(async () => ({
          id: 'credential-id',
          rawId: bytes('credential-id'),
          type: 'public-key',
          response: {
            clientDataJSON: bytes('{}'),
            authenticatorData: bytes('auth'),
            signature: bytes('sig'),
          },
        })),
        create: vi.fn(),
      },
    });
    stubHub('password+passkey', url => {
      if (url === '/api/v1/auth/password/session') {
        return jsonResponse(200, { ticket: 'the-ticket', next: 'passkey' });
      }
      if (url === '/api/v1/auth/passkey/sign-in/options') {
        return jsonResponse(200, {
          challenge: 'AAAA',
          rpId: 'hub.home.arpa',
          timeout: 60000,
          userVerification: 'required',
          allowCredentials: [],
        });
      }
      return new Response(null, { status: 204 });
    });
    renderPage('password');
    await fireEvent.click(
      await screen.findByRole('checkbox', { name: /Keep me signed in on this device/ }),
    );
    await submit();
    await vi.waitFor(() => expect(bodyOf('/api/v1/auth/passkey/sign-in/session')).toHaveLength(1));
    expect(bodyOf('/api/v1/auth/password/session')[0]).toEqual({
      password: PASSWORD,
      keepSignedIn: true,
    });
    expect(bodyOf('/api/v1/auth/passkey/sign-in/session')[0]).toMatchObject({
      ticket: 'the-ticket',
      keepSignedIn: true,
    });
    await vi.waitFor(() => expect(replaceSpy).toHaveBeenCalledWith('/'));
  });

  it('wsign_areq2_keep_signed_in_on_the_passkey_page', async () => {
    stubHub('passkey', () => new Response(null, { status: 204 }));
    stubLocation('https://hub.home.arpa/auth/passkey');
    vi.stubGlobal('isSecureContext', true);
    renderPage('passkey');
    const keep = (await screen.findByRole('checkbox', {
      name: /Keep me signed in on this device/,
    })) as HTMLInputElement;
    expect(keep.checked).toBe(false);
  });

  it('wsign_areq2_keyboard_busy_and_messages', async () => {
    // Keyboard: focus starts in the field; Tab visits field, toggle, checkbox, button.
    let release: (response: Response) => void = () => undefined;
    const fetchMock = stubHub(
      'password',
      () =>
        new Promise<Response>(resolve => {
          release = resolve;
        }),
    );
    renderPage('password');
    const field = await passwordField();
    await vi.waitFor(() => expect(document.activeElement).toBe(field));
    const order = tabbable();
    const toggle = screen.getByRole('button', { name: 'Show password' });
    const keep = screen.getByRole('checkbox', { name: /Keep me signed in/ });
    const button = screen.getByRole('button', { name: 'Sign in' });
    expect(order.indexOf(field)).toBeLessThan(order.indexOf(toggle));
    expect(order.indexOf(toggle)).toBeLessThan(order.indexOf(keep));
    expect(order.indexOf(keep)).toBeLessThan(order.indexOf(button));

    // The toggle shows the password, and says so.
    await fireEvent.click(toggle);
    expect(field.type).toBe('text');
    expect(screen.getByRole('button', { name: 'Hide password' })).toBeTruthy();
    await fireEvent.click(screen.getByRole('button', { name: 'Hide password' }));
    expect(field.type).toBe('password');

    // Busy: the request is in flight; a second press sends nothing.
    await submit();
    await vi.waitFor(() =>
      expect(screen.getByRole('button', { name: /Signing in/ }).hasAttribute('disabled')).toBe(
        true,
      ),
    );
    await fireEvent.submit(field.form as HTMLFormElement);
    const posts = () =>
      fetchMock.mock.calls.filter(call => String(call[0]) === '/api/v1/auth/password/session');
    expect(posts()).toHaveLength(1);
    // The password is cleared from the form at submit.
    expect(field.value).toBe('');

    // A wrong password: the text password-sign-in has always produced.
    release(jsonResponse(401, { error: 'invalid_password', message: 'x' }));
    expect(await screen.findByRole('alert')).toBeTruthy();
    const alert = screen.getByRole('alert');
    expect(alert.textContent).toContain('The password was not recognized.');
    // The command the text quotes is set as code, and no backtick is shown.
    expect(alert.querySelector('code')?.textContent).toBe('ah server set-password');
    expect(alert.textContent).not.toContain('`');

    // No password set: the hub's own command, and the way from another computer.
    cleanup();
    stubHub('password', () =>
      jsonResponse(401, {
        error: 'password_not_set',
        message: 'no WebUI password is set on this hub',
        command: 'ah server set-password --db-path /var/lib/agent-harbor/daemon.sqlite',
        user: 'agent-harbor',
      }),
    );
    renderPage('password');
    await submit();
    expect(
      await screen.findByText(
        'ah server set-password --db-path /var/lib/agent-harbor/daemon.sqlite',
      ),
    ).toBeTruthy();
    expect(screen.getByText(/agent-harbor/, { selector: 'strong' })).toBeTruthy();
    expect(screen.getByText(/ah server set-password --server/)).toBeTruthy();
    expect(screen.getAllByRole('button', { name: 'Copy command' })).toHaveLength(2);
    // The notice comes first under the heading, with the form below it.
    const notice = screen.getByTestId('sign-in-not-set');
    expect(
      notice.compareDocumentPosition((await passwordField()).form as HTMLFormElement) &
        Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();

    // Throttled: the wait counts down once a second, the button stays disabled,
    // and at zero the message clears.
    cleanup();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    stubHub('password', () =>
      jsonResponse(429, { error: 'too_many_attempts' }, { 'Retry-After': '3' }),
    );
    renderPage('password');
    await submit();
    expect(await screen.findByText('Too many attempts. Try again in 3 s.')).toBeTruthy();
    // A lockout is not a forgotten password: the page says the password stands.
    expect(screen.getByText('Your password was not changed.')).toBeTruthy();
    // Under a minute the countdown alone says when: no end time.
    expect(screen.getByRole('alert').textContent).not.toContain('until');
    expect(screen.getByRole('button', { name: 'Sign in' }).hasAttribute('disabled')).toBe(true);
    await vi.advanceTimersByTimeAsync(1000);
    expect(screen.getByText('Too many attempts. Try again in 2 s.')).toBeTruthy();
    await vi.advanceTimersByTimeAsync(2000);
    await vi.waitFor(() => expect(screen.queryByText(/Too many attempts/)).toBeNull());
    expect(screen.getByRole('button', { name: 'Sign in' }).hasAttribute('disabled')).toBe(false);
    vi.useRealTimers();

    // Unreachable.
    cleanup();
    stubHub('password', () => {
      throw new TypeError('Failed to fetch');
    });
    renderPage('password');
    await submit();
    expect(await screen.findByText('The hub could not be reached. Try again.')).toBeTruthy();
  });

  it('wsign_areq2_throttle_of_a_minute_or_more_names_its_end_time', async () => {
    // A fixed clock, so the end time is known: 14:03:50 local plus 75 s.
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const now = new Date(2026, 10, 6, 14, 3, 50);
    vi.setSystemTime(now);
    const expectedEnd = new Intl.DateTimeFormat(undefined, {
      hour: '2-digit',
      minute: '2-digit',
    }).format(new Date(now.getTime() + 75_000));

    stubHub('password', () =>
      jsonResponse(429, { error: 'too_many_attempts' }, { 'Retry-After': '75' }),
    );
    renderPage('password');
    await submit();
    expect(
      await screen.findByText(`Too many attempts. Try again in 75 s, until ${expectedEnd}.`),
    ).toBeTruthy();
    expect(screen.getByText('Your password was not changed.')).toBeTruthy();
    // The end time is fixed when the wait starts: it stays as the seconds count down.
    await vi.advanceTimersByTimeAsync(1000);
    expect(
      screen.getByText(`Too many attempts. Try again in 74 s, until ${expectedEnd}.`),
    ).toBeTruthy();

    // The passkey page says the same.
    cleanup();
    stubLocation('https://hub.home.arpa/auth/passkey');
    vi.stubGlobal('isSecureContext', true);
    const bytes = (text: string) => new TextEncoder().encode(text).buffer;
    vi.stubGlobal('navigator', {
      ...navigator,
      credentials: {
        get: vi.fn(async () => ({
          id: 'credential-id',
          rawId: bytes('credential-id'),
          type: 'public-key',
          response: {
            clientDataJSON: bytes('{}'),
            authenticatorData: bytes('auth'),
            signature: bytes('sig'),
          },
        })),
        create: vi.fn(),
      },
    });
    stubHub('passkey', url =>
      url === '/api/v1/auth/passkey/sign-in/options'
        ? jsonResponse(200, {
            challenge: 'AAAA',
            rpId: 'hub.home.arpa',
            timeout: 60000,
            userVerification: 'required',
            allowCredentials: [],
          })
        : jsonResponse(429, { error: 'too_many_attempts' }, { 'Retry-After': '30' }),
    );
    renderPage('passkey');
    await fireEvent.click(await screen.findByRole('button', { name: 'Sign in with a passkey' }));
    expect(await screen.findByText(/Try again in 30 s\.$/)).toBeTruthy();
    expect(screen.getByText('Your password was not changed.')).toBeTruthy();
    vi.useRealTimers();
  });

  it('wsign_areq2_plain_http_warning_and_passkey_only_notice', async () => {
    stubLocation('http://hub.example:39030/auth/password');
    stubHub('passkey', () => new Response(null, { status: 204 }));
    renderPage('password');
    expect(await screen.findByText(/This page is not encrypted/)).toBeTruthy();
    expect(await screen.findByText(/This hub signs in with a passkey/)).toBeTruthy();
    expect(screen.getByRole('link', { name: 'Sign in with a passkey' }).getAttribute('href')).toBe(
      '/auth/passkey',
    );
  });
});

/** The page asked for the sign-in methods and has applied the answer. */
async function methodsSettled() {
  await vi.waitFor(() =>
    expect(requests.some(request => request.url.endsWith('/api/v1/auth/webui/sign-in'))).toBe(true),
  );
  for (let tick = 0; tick < 5; tick += 1) {
    await new Promise(resolve => setTimeout(resolve, 0));
  }
}

describe('WSIGN-AREQ2 the other method, both ways', () => {
  // WSIGN-AREQ2: "the alternative method as a secondary link under the form
  // ... only when the hub offers it". The passkey page links to the password;
  // the password page links to the passkey when the hub signs in with a
  // passkey alone too. Today's modes never offer both alone, so the hub's
  // answer is set directly here; the rule is what the page must follow.
  it('wsign_areq2_password_page_offers_a_passkey_when_the_hub_does', async () => {
    stubLocation();
    stubHub('password', () => new Response(null, { status: 204 }), {
      password: true,
      passkey: true,
    });
    renderPage('password');
    await passwordField();
    const link = await screen.findByRole('link', { name: 'Use a passkey instead' });
    expect(link.getAttribute('href')).toBe('/auth/passkey');
  });

  it('wsign_areq2_no_passkey_alternative_when_it_is_the_second_factor_or_not_offered', async () => {
    stubLocation();
    stubHub('password+passkey', () => new Response(null, { status: 204 }));
    const twoFactor = renderPage('password');
    await passwordField();
    await methodsSettled();
    expect(screen.queryByRole('link', { name: 'Use a passkey instead' })).toBeNull();
    twoFactor.unmount();

    stubHub('password', () => new Response(null, { status: 204 }));
    renderPage('password');
    await passwordField();
    await methodsSettled();
    expect(screen.queryByRole('link', { name: 'Use a passkey instead' })).toBeNull();
  });

  it('wsign_areq2_passkey_page_offers_the_password_when_the_hub_does', async () => {
    stubLocation('http://localhost:39030/auth/passkey');
    stubHub('password', () => new Response(null, { status: 204 }));
    renderPage('passkey');
    const link = await screen.findByRole('link', { name: 'Use a password instead' });
    expect(link.getAttribute('href')).toBe('/auth/password');
  });
});

describe('WSIGN-AREQ2 sign-in stories', () => {
  // Every state a story draws (wrong password, throttled, no password set,
  // unreachable, plain HTTP, passkey-only, both factors, the passkey page's
  // states): a command the text quotes in backticks is set as code, so no
  // message region ever shows a backtick.
  it('wsign_areq2_no_message_region_shows_a_backtick', () => {
    const { default: meta, ...stories } = signInStories;
    const entries = Object.entries(stories) as [string, StoryLike][];
    expect(entries.length).toBeGreaterThanOrEqual(12);
    let regions = 0;
    for (const [name, story] of entries) {
      const args = { ...meta.args, ...story.args } as PasswordSignInViewProps;
      const { unmount } = render(() =>
        story.render ? story.render(args) : <PasswordSignInView {...args} />,
      );
      for (const region of document.querySelectorAll('[role="alert"], [role="status"]')) {
        regions += 1;
        expect(region.textContent, `${name}: ${region.textContent}`).not.toContain('`');
      }
      unmount();
    }
    // The stories do draw messages: the check is not vacuous.
    expect(regions).toBeGreaterThanOrEqual(10);
  });
});
