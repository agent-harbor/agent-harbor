/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

const fs = require('fs');

const asarPath = '/Applications/Antigravity.app/Contents/Resources/app.asar';
const fd = fs.openSync(asarPath, 'r');

const sizeBuf = Buffer.alloc(16);
fs.readSync(fd, sizeBuf, 0, 16, 0);

const headerSize = sizeBuf.readUInt32LE(12);
console.log('Header size:', headerSize);

const headerBuf = Buffer.alloc(headerSize);
fs.readSync(fd, headerBuf, 0, headerSize, 16);

const headerJson = headerBuf.toString('utf8');
const header = JSON.parse(headerJson);

function listFiles(files, prefix = '') {
  for (const [name, info] of Object.entries(files)) {
    if (info.files) {
      listFiles(info.files, prefix + name + '/');
    } else {
      console.log(prefix + name, info.size, info.offset);
    }
  }
}

listFiles(header.files);
