/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import http, { type IncomingHttpHeaders } from 'node:http';
import type { Socket } from 'node:net';
import { URL } from 'node:url';

export interface RecordedTaskPost {
  path: string;
  body: unknown;
}

export interface RecordingProxy {
  baseUrl: string;
  taskPosts: RecordedTaskPost[];
  close(): Promise<void>;
}

export async function startRecordingProxy(targetBaseUrl: string): Promise<RecordingProxy> {
  const target = new URL(targetBaseUrl);
  const taskPosts: RecordedTaskPost[] = [];
  const sockets = new Set<Socket>();
  const server = http.createServer((request, response) => {
    const chunks: Buffer[] = [];
    request.on('data', chunk => {
      chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk));
    });
    request.on('end', () => {
      const bodyBuffer = Buffer.concat(chunks);
      if (request.method === 'POST' && request.url === '/api/v1/tasks') {
        taskPosts.push({
          path: request.url,
          body: JSON.parse(bodyBuffer.toString('utf8')),
        });
      }
    });

    const upstreamHeaders = stripHopByHopHeaders(request.headers);
    upstreamHeaders.host = target.host;
    const upstream = http.request(
      {
        protocol: target.protocol,
        hostname: target.hostname,
        port: target.port,
        method: request.method,
        path: request.url,
        headers: upstreamHeaders,
      },
      upstreamResponse => {
        response.writeHead(
          upstreamResponse.statusCode ?? 502,
          stripHopByHopHeaders(upstreamResponse.headers),
        );
        upstreamResponse.pipe(response);
      },
    );
    upstream.on('error', error => {
      response.writeHead(502, { 'content-type': 'text/plain; charset=utf-8' });
      response.end(`recording proxy upstream error: ${String(error)}`);
    });
    request.pipe(upstream);
  });

  await new Promise<void>((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      server.off('error', reject);
      resolve();
    });
  });
  server.on('connection', socket => {
    sockets.add(socket);
    socket.on('close', () => {
      sockets.delete(socket);
    });
  });

  const address = server.address();
  if (!address || typeof address === 'string') {
    await closeServer(server, sockets);
    throw new Error('recording proxy did not bind to a TCP port');
  }

  return {
    baseUrl: `http://127.0.0.1:${address.port}`,
    taskPosts,
    close: () => closeServer(server, sockets),
  };
}

function stripHopByHopHeaders(headers: IncomingHttpHeaders): IncomingHttpHeaders {
  const next = { ...headers };
  delete next.connection;
  delete next['keep-alive'];
  delete next['proxy-authenticate'];
  delete next['proxy-authorization'];
  delete next.te;
  delete next.trailer;
  delete next['transfer-encoding'];
  delete next.upgrade;
  return next;
}

function closeServer(server: http.Server, sockets: Set<Socket>): Promise<void> {
  for (const socket of sockets) {
    socket.destroy();
  }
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
