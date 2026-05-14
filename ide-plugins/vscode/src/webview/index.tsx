/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { render } from 'solid-js/web';

function App() {
  return <main data-testid="agent-harbor-webview-root" />;
}

render(() => <App />, document.getElementById('root')!);
