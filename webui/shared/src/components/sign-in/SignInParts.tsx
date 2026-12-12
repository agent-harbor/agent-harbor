/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The pieces every sign-in page of the WebUI is built from
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ2): the message region, the password field
 * with its show/hide toggle, the "Keep me signed in" checkbox, the primary
 * button, and the block that shows the command which sets a hub's password.
 *
 * They are pure Views on the app's tokens (`bg-surface-*`, `border-bdr`,
 * `brand`, `status-*`), so the hub's pages and the platform's `LoginPage` look
 * alike. The fields follow the dashboard draft card's input style. Nothing here
 * animates except the focus ring and the busy label, and nothing stores what
 * the user typed or chose.
 */

import type { JSX } from 'solid-js';
import { createSignal, createUniqueId, For, Match, onCleanup, Show, Switch } from 'solid-js';

import { format, t } from '../../l10n';
import { MESSAGE_SLOT, aroundSlot } from '../common/message-slot.js';

/** "Back to dashboard": the way out of a sign-in page whose request is decided. */
export const backToDashboardLabel = (): string => format(t`Back to dashboard`);

/** How a message reads: its colour and its icon. Never colour alone. */
export type SignInTone = 'error' | 'warning' | 'info' | 'success';

/** One line in the message region. */
export interface SignInNotice {
  tone: SignInTone;
  text: string;
  /** A second, quieter line under the text (a throttled attempt: the password is unchanged). */
  detail?: string;
  /** The message refuses what was typed (a wrong password): the field shows the error edge. */
  field?: boolean;
}

const TONE_CLASS: Record<SignInTone, string> = {
  error: 'border-status-error/40 bg-status-error/10',
  warning: 'border-status-warning/40 bg-status-warning/10',
  info: 'border-brand/40 bg-brand/10',
  success: 'border-status-success/40 bg-status-success/10',
};

const ICON_CLASS: Record<SignInTone, string> = {
  error: 'text-status-error',
  warning: 'text-status-warning',
  info: 'text-brand',
  success: 'text-status-success',
};

/** The icon of a tone: a triangle for a problem, a check for a success, an "i" otherwise. */
function ToneIcon(props: { tone: SignInTone }): JSX.Element {
  return (
    <svg
      class={`mt-0.5 h-4 w-4 shrink-0 ${ICON_CLASS[props.tone]}`}
      viewBox="0 0 20 20"
      fill="currentColor"
      aria-hidden="true"
    >
      <Switch
        fallback={
          <path
            fill-rule="evenodd"
            d="M18 10a8 8 0 11-16 0 8 8 0 0116 0zm-7-4a1 1 0 11-2 0 1 1 0 012 0zM9 9a1 1 0 000 2v3a1 1 0 001 1h1a1 1 0 100-2v-3a1 1 0 00-1-1H9z"
            clip-rule="evenodd"
          />
        }
      >
        <Match when={props.tone === 'error' || props.tone === 'warning'}>
          <path
            fill-rule="evenodd"
            d="M8.485 2.495c.673-1.167 2.357-1.167 3.03 0l6.28 10.875c.673 1.167-.17 2.625-1.516 2.625H3.72c-1.347 0-2.189-1.458-1.515-2.625L8.485 2.495zM10 6a.75.75 0 01.75.75v3.5a.75.75 0 01-1.5 0v-3.5A.75.75 0 0110 6zm0 9a1 1 0 100-2 1 1 0 000 2z"
            clip-rule="evenodd"
          />
        </Match>
        <Match when={props.tone === 'success'}>
          <path
            fill-rule="evenodd"
            d="M10 18a8 8 0 100-16 8 8 0 000 16zm3.857-9.809a.75.75 0 00-1.214-.882l-3.483 4.79-1.88-1.88a.75.75 0 10-1.06 1.061l2.5 2.5a.75.75 0 001.137-.089l4-5.5z"
            clip-rule="evenodd"
          />
        </Match>
      </Switch>
    </svg>
  );
}

export interface SignInMessageProps {
  tone: SignInTone;
  /**
   * `alert` for what the user must act on (a refusal, the plain-HTTP warning),
   * announced at once; `status` for a notice.
   */
  role?: 'alert' | 'status';
  /** The element id, for a field or a button that the message explains. */
  id?: string;
  /**
   * The message's headline. With it, the children are the quieter line under
   * it (what to do next): the one layout of every message that has a remedy.
   */
  title?: string | undefined;
  children?: JSX.Element;
  testId?: string;
}

/** A message in the sign-in card: colour, icon and text together. */
export function SignInMessage(props: SignInMessageProps): JSX.Element {
  return (
    <div
      id={props.id}
      role={props.role ?? 'alert'}
      data-testid={props.testId}
      data-tone={props.tone}
      class={`flex gap-2 rounded-lg border px-3 py-2 text-sm leading-5 text-text-primary ${TONE_CLASS[props.tone]}`}
    >
      <ToneIcon tone={props.tone} />
      <Show when={props.title} fallback={<div class="min-w-0 flex-1">{props.children}</div>}>
        {title => (
          <div class="min-w-0 flex-1">
            <p class="font-medium break-words text-text-heading">{title()}</p>
            <Show when={props.children}>
              <div class="mt-0.5 text-text-secondary">{props.children}</div>
            </Show>
          </div>
        )}
      </Show>
    </div>
  );
}

/** A link in the sign-in card: the other sign-in method, the next step after a message. */
export const SIGN_IN_LINK_CLASS =
  'font-medium text-brand underline-offset-2 hover:underline focus-ring';

/** The shared text field (`.input`), at the sign-in card's 40 px height. */
export const SIGN_IN_INPUT_CLASS = 'input h-10 w-full rounded-lg px-3 text-sm';

export interface PasswordFieldProps {
  /** The field's `id`, which its label names. */
  id: string;
  label: string;
  value: string;
  disabled?: boolean;
  /** `current-password` for a sign-in. */
  autocomplete?: string;
  onInput: (value: string) => void;
  /** Receives the input, so the page can put focus in it. */
  ref?: (element: HTMLInputElement) => void;
  /** The last attempt refused this value (a wrong password): the field shows the error edge. */
  invalid?: boolean;
  /** The id of the message that explains `invalid`. */
  describedBy?: string;
}

/**
 * A password input with a visible label and a show/hide toggle. The toggle is a
 * button with an accessible name that says what it will do.
 */
export function PasswordField(props: PasswordFieldProps): JSX.Element {
  const [shown, setShown] = createSignal(false);
  return (
    <div class="flex flex-col gap-1.5">
      <label class="text-sm font-medium text-text-heading" for={props.id}>
        {props.label}
      </label>
      <div class="relative">
        <input
          ref={element => props.ref?.(element)}
          id={props.id}
          name="password"
          type={shown() ? 'text' : 'password'}
          autocomplete={props.autocomplete ?? 'current-password'}
          autocapitalize="none"
          spellcheck={false}
          required
          disabled={props.disabled}
          aria-invalid={props.invalid ? 'true' : undefined}
          aria-describedby={props.invalid ? props.describedBy : undefined}
          value={props.value}
          onInput={event => props.onInput(event.currentTarget.value)}
          class={`${SIGN_IN_INPUT_CLASS} pe-11`}
        />
        <button
          type="button"
          class="absolute inset-y-0 end-0 flex w-10 items-center justify-center rounded-e-lg text-text-muted hover:text-text-heading focus-ring"
          aria-label={shown() ? format(t`Hide password`) : format(t`Show password`)}
          aria-controls={props.id}
          onClick={() => setShown(value => !value)}
        >
          <svg
            class="h-4 w-4"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            stroke-width="1.8"
            stroke-linecap="round"
            stroke-linejoin="round"
            aria-hidden="true"
          >
            <path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z" />
            <circle cx="12" cy="12" r="3" />
            <Show when={shown()}>
              <path d="M3 3l18 18" />
            </Show>
          </svg>
        </button>
      </div>
    </div>
  );
}

export interface KeepSignedInCheckboxProps {
  checked: boolean;
  disabled?: boolean;
  onChange: (checked: boolean) => void;
}

/**
 * "Keep me signed in on this device" (WSIGN-AREQ2, WSIGN-AREQ4). The page
 * owns the value and starts it unchecked on every visit; this View stores
 * nothing. The hint is its description, not part of its name.
 */
export function KeepSignedInCheckbox(props: KeepSignedInCheckboxProps): JSX.Element {
  const id = `keep-signed-in-${createUniqueId()}`;
  const hint = `${id}-hint`;
  return (
    <div class="flex items-start gap-2.5">
      {/* The app's one checkbox (app.css: native checkboxes are drawn on the
          tokens). */}
      <input
        id={id}
        type="checkbox"
        name="keepSignedIn"
        checked={props.checked}
        disabled={props.disabled}
        aria-describedby={hint}
        onChange={event => props.onChange(event.currentTarget.checked)}
        class="mt-0.5"
      />
      <div class="text-sm leading-5">
        <label for={id} class="cursor-pointer text-text-primary">
          {format(t`Keep me signed in on this device`)}
        </label>
        <p id={hint} class="text-xs text-text-secondary">
          {format(t`Not for shared computers`)}
        </p>
      </div>
    </div>
  );
}

export interface SignInButtonProps {
  label: string;
  /** The label while the request is in flight. */
  busyLabel?: string;
  busy?: boolean;
  /** Disabled for another reason (a throttle wait). */
  disabled?: boolean;
  type?: 'submit' | 'button';
  onClick?: () => void;
  /** The id of the text that says why the button is disabled. */
  describedBy?: string;
}

/** A button's label while its request is in flight, when the caller gives none: "Sign in…". */
function busyLabel(label: string): string {
  return format(t({ comment: 'label: the button label, such as Sign in' })`${label}…`);
}

/**
 * The card's one primary button: the shared `.btn-primary`, full width and
 * 40 px. While busy it says so and cannot be pressed again.
 */
export function SignInButton(props: SignInButtonProps): JSX.Element {
  return (
    <button
      type={props.type ?? 'submit'}
      disabled={props.busy || props.disabled}
      aria-busy={props.busy ? 'true' : undefined}
      aria-describedby={props.describedBy}
      onClick={() => props.onClick?.()}
      class="btn btn-primary h-10 w-full rounded-lg px-4 text-sm"
    >
      {props.busy ? (props.busyLabel ?? busyLabel(props.label)) : props.label}
    </button>
  );
}

/**
 * The one code style of the sign-in pages: every command, and every inline `ah`
 * in a sentence, is set in the same face and size (JetBrains Mono, 12 px) on
 * the same inset surface.
 */
const CODE_FACE = 'font-mono text-xs leading-5 text-text-primary';
/** Inline code inside a sentence. */
export const INLINE_CODE_CLASS = `${CODE_FACE} whitespace-nowrap rounded border border-bdr bg-surface-inset px-1 py-px`;
/** A command on its own line. */
const CODE_BLOCK_CLASS = 'rounded-md border border-bdr bg-surface-inset';

/**
 * `text` with each backticked part set as inline code and the backticks
 * themselves dropped: "run `ah server set-password` on the hub" shows the
 * command in the code style. The words are the caller's, unchanged; an
 * unpaired backtick is shown as written.
 */
export function InlineCodeText(props: { text: string }): JSX.Element {
  const parts = () => {
    const pieces = props.text.split('`');
    // An even number of pieces means an unpaired backtick: show the text as is.
    return pieces.length % 2 === 0 ? [props.text] : pieces;
  };
  return (
    <For each={parts()}>
      {(part, index) =>
        index() % 2 === 1 ? (
          <code class={INLINE_CODE_CLASS} dir="ltr">
            {part}
          </code>
        ) : (
          <>{part}</>
        )
      }
    </For>
  );
}

/** How long the copy button says "Copied" before it reads "Copy command" again. */
const COPIED_FOR_MS = 2000;

/** A command on its own line, never broken (it scrolls sideways), with a copy button. */
function CommandBlock(props: { command: string }): JSX.Element {
  const [copied, setCopied] = createSignal(false);
  let timer: ReturnType<typeof setTimeout> | undefined;
  onCleanup(() => clearTimeout(timer));
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(props.command);
      setCopied(true);
      clearTimeout(timer);
      timer = setTimeout(() => setCopied(false), COPIED_FOR_MS);
    } catch {
      // No clipboard (an insecure origin, a denied permission): the command
      // stays on screen to select by hand.
    }
  };
  return (
    <div class={`mt-1.5 flex items-stretch overflow-hidden ${CODE_BLOCK_CLASS}`}>
      <code
        class={`min-w-0 flex-1 overflow-x-auto px-2.5 py-2 whitespace-pre ${CODE_FACE}`}
        dir="ltr"
      >
        {props.command}
      </code>
      <button
        type="button"
        onClick={() => void copy()}
        aria-label={copied() ? format(t`Copied`) : format(t`Copy command`)}
        class="flex w-9 shrink-0 items-center justify-center border-s border-bdr text-text-muted hover:text-text-heading focus-ring"
      >
        <svg
          class="h-4 w-4"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          stroke-width="1.8"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <Show
            when={copied()}
            fallback={
              <>
                <rect x="9" y="9" width="11" height="11" rx="2" />
                <path d="M5 15V5a2 2 0 012-2h10" />
              </>
            }
          >
            <path d="M5 12l5 5 9-10" />
          </Show>
        </svg>
      </button>
    </div>
  );
}

export interface SetPasswordCommandProps {
  /** The exact command the hub sent (`password_not_set`, SETPW-AREQ3). */
  command: string;
  /** The account the hub runs as; empty when the hub did not say. */
  user: string;
}

/** The command that sets a hub's password from another computer. */
export const SET_PASSWORD_OVER_SERVER = 'ah server set-password --server <name>';

/**
 * The "no password set" notice (WSIGN-AREQ2): the exact command for this hub,
 * and the way to set it from another computer, both in the one code style.
 */
export function SetPasswordCommand(props: SetPasswordCommandProps): JSX.Element {
  return (
    <SignInMessage
      tone="info"
      role="status"
      testId="sign-in-not-set"
      title={format(t`No password is set on this hub yet.`)}
    >
      <p>
        <Show when={props.user} fallback={format(t`On the hub's computer, run:`)}>
          {name => {
            const parts = () => {
              const user = MESSAGE_SLOT;
              return aroundSlot(
                format(
                  t({
                    comment: 'user: the account the hub runs as, shown in bold',
                  })`On the hub's computer, as ${user}, run:`,
                ),
              );
            };
            return (
              <>
                {parts()[0]}
                <strong class="font-semibold whitespace-nowrap text-text-primary" dir="auto">
                  {name()}
                </strong>
                {parts()[1]}
              </>
            );
          }}
        </Show>
      </p>
      <CommandBlock command={props.command} />
      <p class="mt-2">
        <InlineCodeText text={format(t`Or, from a computer whose \`ah\` reaches this hub:`)} />
      </p>
      <CommandBlock command={SET_PASSWORD_OVER_SERVER} />
    </SignInMessage>
  );
}
