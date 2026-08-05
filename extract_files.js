/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

const fs = require('fs');
const path = require('path');

const asarPath = '/Applications/Antigravity.app/Contents/Resources/app.asar';
const fd = fs.openSync(asarPath, 'r');

const filesToExtract = [
  { name: 'dist/paths.js', offset: 1811359, size: 2376 },
  { name: 'dist/languageServer.js', offset: 1760605, size: 16568 },
  { name: 'dist/main.js', offset: 1783624, size: 14194 },
];

for (const f of filesToExtract) {
  const buf = Buffer.alloc(f.size);
  fs.readSync(fd, buf, 0, f.size, 16 + 183053 + f.offset);
  const destPath = path.join('/Users/zahary/ah/dev/agent-harbor', path.basename(f.name));
  fs.writeFileSync(destPath, buf);
  console.log('Extracted', f.name, 'to', destPath);
}
