// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A minimal ZIP reader for GitHub Actions artifact downloads. A run's artifact is
// delivered as a zip archive; the `.ah/metrics/*.jsonl` files live inside it. This
// reads the local file headers and inflates DEFLATE (method 8) or copies STORED
// (method 0) entries — enough for a real Actions artifact whose entries carry
// their sizes in the header (no data descriptor). Returns `{ path: Buffer }`.

import { inflateRawSync } from 'node:zlib';

const LOCAL_FILE_SIG = 0x04034b50;

export function unzip(buffer) {
  const buf = Buffer.isBuffer(buffer) ? buffer : Buffer.from(buffer);
  const files = {};
  let i = 0;
  while (i + 30 <= buf.length) {
    const sig = buf.readUInt32LE(i);
    if (sig !== LOCAL_FILE_SIG) break; // reached the central directory
    const method = buf.readUInt16LE(i + 8);
    const compSize = buf.readUInt32LE(i + 18);
    const nameLen = buf.readUInt16LE(i + 26);
    const extraLen = buf.readUInt16LE(i + 28);
    const nameStart = i + 30;
    const name = buf.slice(nameStart, nameStart + nameLen).toString('utf8');
    const dataStart = nameStart + nameLen + extraLen;
    const data = buf.slice(dataStart, dataStart + compSize);
    if (!name.endsWith('/')) {
      files[name] = method === 0 ? data : inflateRawSync(data);
    }
    i = dataStart + compSize;
  }
  return files;
}
