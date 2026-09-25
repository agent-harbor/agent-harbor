# ah-webui-mock-server

Mock REST and SSE server for Agent Harbor GUI and CLI integration tests.

## Overview

Provides a lightweight mock implementation of the Agent Harbor HTTP service for testing WebUI and CLI consumers without requiring a running agent daemon or backend sandboxing infrastructure.

## Scripts

- `npm run build`: Compile TypeScript sources to `dist/`.
- `npm start`: Launch mock server on default port.
- `npm run dev`: Run TypeScript compiler in watch mode.
