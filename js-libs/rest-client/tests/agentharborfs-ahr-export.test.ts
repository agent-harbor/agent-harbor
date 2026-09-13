/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { describe, expect, it } from 'vitest';
import { ApiClient } from '../src/client.js';

interface TestServerContext {
  baseUrl: string;
  accepts: Array<string | undefined>;
  requests: string[];
}

async function withAgentHarborFsAhrServer(run: (context: TestServerContext) => Promise<void>) {
  const ahr = Buffer.from([0x41, 0x48, 0x52]);
  const accepts: Array<string | undefined> = [];
  const requests: string[] = [];
  const server = createServer((request, response) => {
    handleAhrRequest(request, response, ahr, accepts, requests);
  });

  await listen(server);
  try {
    const address = server.address() as AddressInfo;
    await run({
      baseUrl: `http://127.0.0.1:${address.port}/api/v1`,
      accepts,
      requests,
    });
  } finally {
    await close(server);
  }
}

function handleAhrRequest(
  request: IncomingMessage,
  response: ServerResponse,
  ahr: Buffer,
  accepts: Array<string | undefined>,
  requests: string[],
) {
  const url = request.url ?? '';
  requests.push(url);
  accepts.push(request.headers.accept);
  if (request.headers.accept !== 'application/vnd.ah.ahr') {
    response.writeHead(406);
    response.end('unexpected accept header');
    return;
  }

  if (url === '/api/v1/agentharborfs/branches/branch-1/ahr?includeSnapshot=full') {
    response.writeHead(200, {
      'Content-Type': 'application/vnd.ah.ahr',
      'Content-Length': ahr.byteLength.toString(),
      ETag: 'manifest-branch',
      'X-AH-AgentHarborFS-Source-Kind': 'branch',
      'X-AH-AgentHarborFS-Source-Id': 'branch-1',
      'X-AH-AgentHarborFS-Snapshot-Id': 'snapshot-1',
      'X-AH-AgentHarborFS-Manifest-Hash': 'manifest-branch',
      'X-AH-AgentHarborFS-Include-Snapshot': 'full',
      'X-AH-AgentHarborFS-Carried-Blobs': '7',
      'X-AH-AgentHarborFS-Carried-Bytes': '4096',
    });
    response.end(ahr);
    return;
  }

  if (url === '/api/v1/agentharborfs/snapshots/snapshot-1/ahr?includeSnapshot=full&token=tok') {
    response.writeHead(200, {
      'Content-Type': 'application/vnd.ah.ahr',
      'X-AH-AgentHarborFS-Source-Kind': 'snapshot',
      'X-AH-AgentHarborFS-Source-Id': 'snapshot-1',
      'X-AH-AgentHarborFS-Snapshot-Id': 'snapshot-1',
      'X-AH-AgentHarborFS-Manifest-Hash': 'manifest-snapshot',
      'X-AH-AgentHarborFS-Include-Snapshot': 'full',
    });
    response.end(ahr);
    return;
  }

  response.writeHead(500);
  response.end(`unexpected REST client request: ${url}`);
}

function listen(server: Server): Promise<void> {
  return new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve());
  });
}

function close(server: Server): Promise<void> {
  return new Promise((resolve, reject) => {
    server.close(error => {
      if (error) {
        reject(error);
        return;
      }
      resolve();
    });
  });
}

describe('AgentHarborFS AHR export downloads', () => {
  it('downloads branch and snapshot AHR payloads with export metadata headers', async () => {
    await withAgentHarborFsAhrServer(async ({ accepts, baseUrl, requests }) => {
      const ahr = new Uint8Array([0x41, 0x48, 0x52]);
      const client = new ApiClient({ baseUrl });

      const branchDocument = await client.downloadAgentHarborFsBranchAhr('branch-1', {
        includeSnapshot: 'full',
      });
      expect(new Uint8Array(await branchDocument.blob.arrayBuffer())).toEqual(ahr);
      expect(branchDocument.contentType).toBe('application/vnd.ah.ahr');
      expect(branchDocument.contentLength).toBe(3);
      expect(branchDocument.sourceKind).toBe('branch');
      expect(branchDocument.sourceId).toBe('branch-1');
      expect(branchDocument.snapshotId).toBe('snapshot-1');
      expect(branchDocument.manifestHash).toBe('manifest-branch');
      expect(branchDocument.includeSnapshot).toBe('full');
      expect(branchDocument.carriedBlobs).toBe(7);
      expect(branchDocument.carriedBytes).toBe(4096);

      const snapshotDocument = await client.downloadAgentHarborFsSnapshotAhr('snapshot-1', {
        includeSnapshot: 'full',
        token: 'tok',
      });
      expect(snapshotDocument.sourceKind).toBe('snapshot');
      expect(snapshotDocument.manifestHash).toBe('manifest-snapshot');
      expect(accepts).toEqual(['application/vnd.ah.ahr', 'application/vnd.ah.ahr']);
      expect(requests).toEqual([
        '/api/v1/agentharborfs/branches/branch-1/ahr?includeSnapshot=full',
        '/api/v1/agentharborfs/snapshots/snapshot-1/ahr?includeSnapshot=full&token=tok',
      ]);
    });
  });
});
