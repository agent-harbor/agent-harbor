// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * `<T msg={…} />`: a message rendered in the current locale
 * (specs/Localization.md § Message API, "the `<T>` component"). The same as
 * `{format(msg)}` in JSX; it re-renders when the locale changes, since format
 * reads the locale signal.
 */

import type { JSX } from 'solid-js';

import { format } from './index';
import type { Msg } from './localizer';

export function T(props: { msg: Msg }): JSX.Element {
  return <>{format(props.msg)}</>;
}
