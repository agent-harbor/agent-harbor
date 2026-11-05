/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * One turn of the browser voice-dialogue backend (the latency bench's browser
 * driver). The options and exit status are documented in
 * src/main/browser-automation/voice/turn-cli.ts.
 *
 *   node_modules/.bin/tsx electron-app/scripts/browser-voice-turn.ts --service local-test ...
 */

import { main } from '../src/main/browser-automation/voice/turn-cli.js';

main(process.argv.slice(2)).then(code => process.exit(code));
