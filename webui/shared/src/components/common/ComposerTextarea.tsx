/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The textarea of every WebUI composer (a prompt, a reply, a comment): it
 * wraps and grows upwards (Design-System.md `ds-composer-grow`, through
 * `lib/composer-autosize`). One line when empty, whole lines as the text
 * wraps, a cap of 40% of the viewport and then a scroll inside, back to one
 * line when a send clears it. It never scrolls sideways, and the sent text
 * has only the newlines the user typed.
 *
 * Controlled: `value` is the text; every other prop is the textarea's own.
 */

import { createEffect, on, onCleanup, onMount, splitProps, type JSX } from 'solid-js';

import { attachComposerAutosize, fitComposer } from '../../lib/composer-autosize.js';

export interface ComposerTextareaProps
  extends Omit<JSX.TextareaHTMLAttributes<HTMLTextAreaElement>, 'value' | 'ref' | 'rows'> {
  value: string;
  ref?: HTMLTextAreaElement | ((element: HTMLTextAreaElement) => void);
  /**
   * In a scrolling host, keep the box's bottom edge where it is while the
   * user types (the host scrolls; default true). The home page's inline
   * draft card grows downwards instead, its controls under the text.
   */
  keepBottom?: boolean | undefined;
}

/** What every composer's textarea is: it wraps, never sideways, and its height is the rule's. */
export const COMPOSER_TEXTAREA_BASE =
  'resize-none overflow-x-hidden overflow-y-hidden [overflow-wrap:anywhere]';

export function ComposerTextarea(props: ComposerTextareaProps): JSX.Element {
  const [local, rest] = splitProps(props, ['value', 'ref', 'class', 'keepBottom']);
  let element: HTMLTextAreaElement | undefined;
  const options = {
    get keepBottom() {
      return local.keepBottom !== false;
    },
  };

  onMount(() => {
    if (element) onCleanup(attachComposerAutosize(element, options));
  });
  // A value the host sets (a send clears it, a draft loads) fits the box too.
  createEffect(
    on(
      () => local.value,
      () => {
        if (element) fitComposer(element, options);
      },
      { defer: true },
    ),
  );

  return (
    <textarea
      {...rest}
      ref={el => {
        element = el;
        (local.ref as ((el: HTMLTextAreaElement) => void) | undefined)?.(el);
      }}
      value={local.value}
      rows={1}
      class={`${COMPOSER_TEXTAREA_BASE} ${local.class ?? ''}`}
      data-composer=""
    />
  );
}
