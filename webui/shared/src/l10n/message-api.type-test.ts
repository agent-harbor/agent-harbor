// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The TypeScript message API's types (specs/Localization.md § Message API):
// both forms of t produce a Msg, tn takes its options, and a plain string is
// not a Msg. Checked by tsc (`@ts-expect-error` fails when a line compiles);
// never run.

import { type Msg, t, tn } from './index';

const user = 'Ana';
const count = 2;
const plain: Msg = t`Save draft`;
const withOptions: Msg = t({ ctx: 'verb', comment: 'A button', vars: { user } })`Open`;
const plural: Msg = tn('{$count} file', '{$count} files', { count }, { ctx: 'files' });
// @ts-expect-error a plain string is not a message.
const notAMessage: Msg = 'Save draft';
// @ts-expect-error tn's options take no `id`.
tn('{$count} file', '{$count} files', { count }, { id: 'x' });

export { notAMessage, plain, plural, withOptions };
