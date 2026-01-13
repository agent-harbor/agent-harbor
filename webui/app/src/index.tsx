/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Enable solid-devtools in development
import 'solid-devtools';

import { render } from 'solid-js/web';
import App from './app';

const root = document.getElementById('app');
if (!root) {
  throw new Error('Root element #app not found');
}

render(() => <App />, root);
