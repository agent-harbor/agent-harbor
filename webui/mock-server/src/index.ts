/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Mock WebUI Server for Agent Harbor GUI Integration Tests
 *
 * This server provides a minimal HTTP server that serves:
 * - Static files from the WebUI CSR build (if available)
 * - A fallback mock HTML page for basic testing
 * - /api/health endpoint for readiness checks
 * - the account limits dashboard reads, with a request log (account-limits.ts)
 * - the feedback kit's three files at /api/v1/ (feedback-kit.ts)
 *
 * Environment variables:
 * - PORT: Server port (default: 3001)
 * - QUIET_MODE: Suppress console output when set to "true"
 * - WEBUI_DIST_DIR: Path to CSR build directory (default: ../app/dist/client)
 */

import * as http from 'node:http';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';
import { handleAccountLimitsRoute } from './account-limits.js';
import { handleFeedbackKitRoute } from './feedback-kit.js';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

const PORT = parseInt(process.env.PORT || '3001', 10);
const QUIET_MODE = process.env.QUIET_MODE === 'true';
const WEBUI_DIST_DIR =
  process.env.WEBUI_DIST_DIR || path.resolve(__dirname, '../../app/dist/client');

// MIME type mapping for static files
const MIME_TYPES: Record<string, string> = {
  '.html': 'text/html',
  '.js': 'application/javascript',
  '.mjs': 'application/javascript',
  '.css': 'text/css',
  '.json': 'application/json',
  '.png': 'image/png',
  '.jpg': 'image/jpeg',
  '.jpeg': 'image/jpeg',
  '.gif': 'image/gif',
  '.svg': 'image/svg+xml',
  '.ico': 'image/x-icon',
  '.woff': 'font/woff',
  '.woff2': 'font/woff2',
  '.ttf': 'font/ttf',
  '.otf': 'font/otf',
};

/**
 * Mock HTML page served when no CSR build is available.
 * This provides enough structure for basic Electron integration tests.
 */
const MOCK_HTML = `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <title>Agent Harbor</title>
  <style>
    body {
      font-family: system-ui, -apple-system, sans-serif;
      margin: 0;
      padding: 40px;
      background: #1a1a2e;
      color: #eee;
    }
    h1 { color: #4ecdc4; }
    .status { color: #95d5b2; }
  </style>
</head>
<body>
  <div id="app">
    <h1>Agent Harbor</h1>
    <p class="status">Mock WebUI Server Running</p>
    <p>This is a mock page for integration testing.</p>
  </div>
  <script>
    // Expose config for preload API tests
    window.agentHarborConfig = {
      isElectron: typeof window.electronAPI !== 'undefined',
      apiBaseUrl: window.location.origin,
      version: '0.0.0-mock'
    };
  </script>
</body>
</html>`;

function log(message: string): void {
  if (!QUIET_MODE) {
    console.log(`[mock-server] ${message}`);
  }
}

function getMimeType(filePath: string): string {
  const ext = path.extname(filePath).toLowerCase();
  return MIME_TYPES[ext] || 'application/octet-stream';
}

/**
 * Check if the CSR build directory exists and has an index.html
 */
function hasCSRBuild(): boolean {
  try {
    const indexPath = path.join(WEBUI_DIST_DIR, 'index.html');
    return fs.existsSync(indexPath);
  } catch {
    return false;
  }
}

/**
 * Serve a static file from the CSR build directory
 */
function serveStaticFile(res: http.ServerResponse, urlPath: string): boolean {
  // Normalize path and prevent directory traversal
  const safePath = path.normalize(urlPath).replace(/^(\.\.[/\\])+/, '');
  let filePath = path.join(WEBUI_DIST_DIR, safePath);

  // Default to index.html for directory requests or SPA routing
  if (!path.extname(filePath)) {
    filePath = path.join(WEBUI_DIST_DIR, 'index.html');
  }

  try {
    if (fs.existsSync(filePath) && fs.statSync(filePath).isFile()) {
      const content = fs.readFileSync(filePath);
      const mimeType = getMimeType(filePath);
      res.writeHead(200, { 'Content-Type': mimeType });
      res.end(content);
      return true;
    }
  } catch (error) {
    log(`Error serving ${filePath}: ${error}`);
  }

  return false;
}

const server = http.createServer((req, res) => {
  const url = new URL(req.url || '/', `http://${req.headers.host || 'localhost'}`);
  const pathname = url.pathname;

  log(`${req.method} ${pathname}`);

  // Health check endpoint
  if (pathname === '/health' || pathname === '/api/health') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ status: 'ok', timestamp: Date.now() }));
    return;
  }

  // Account limits dashboard reads (AL21 Electron test) and their request log.
  if (handleAccountLimitsRoute(req, res, pathname)) {
    return;
  }

  // The feedback kit: its stylesheet, the custom-form helper and its reference.
  if (handleFeedbackKitRoute(req, res, pathname)) {
    return;
  }

  // API endpoints return mock data with proper structure
  if (pathname.startsWith('/api/')) {
    // Onboarding API endpoints (M30)
    if (pathname === '/api/onboard/status') {
      // Check if a config file exists in AH_HOME (for test simulation)
      let onboardingCompleted = false;
      let currentConfig = null;

      if (process.env.AH_HOME) {
        const configPath = path.join(process.env.AH_HOME, '.config', 'agent-harbor', 'config.toml');
        log(`Checking for config at: ${configPath}`);
        try {
          if (fs.existsSync(configPath)) {
            const configContent = fs.readFileSync(configPath, 'utf-8');
            log(`Found config file, checking onboarding status`);
            // Simple parsing - check for [onboarding] completed = true
            if (
              configContent.includes('[onboarding]') &&
              configContent.includes('completed = true')
            ) {
              onboardingCompleted = true;
              log('Onboarding marked as completed in config');
            }
            // Check for agents in config
            const agentsMatch = configContent.match(/agents\s*=\s*\[([^\]]+)\]/);
            if (agentsMatch) {
              const agents = agentsMatch[1].split(',').map(a => a.trim().replace(/"/g, ''));
              currentConfig = {
                agents,
                multiplexer: undefined,
              };
              log(`Found agents in config: ${agents.join(', ')}`);
            }
          } else {
            log('Config file does not exist');
          }
        } catch (err) {
          log(`Error reading config: ${err}`);
          // Ignore errors, treat as no config
        }
      } else {
        log('AH_HOME not set');
      }

      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          onboarding_completed: onboardingCompleted,
          platform: process.platform,
          daemon: {
            installed: false,
            running: false,
            plist_path: '/Library/LaunchDaemons/com.agentharbor.daemon.plist',
            socket_path: '/var/run/agent-harbor/ah-fs-snapshots-daemon',
          },
          cli_symlink: {
            exists: false,
            path: '/usr/local/bin/ah',
            target: null,
          },
          fskit_extension: {
            activated: false,
            bundle_id: 'com.agent-harbor.fskit',
          },
          multiplexers: [
            { name: 'tmux', path: '/usr/local/bin/tmux', version: '3.3a' },
            { name: 'zellij', path: '/usr/local/bin/zellij', version: '0.39.0' },
          ],
          agents: [
            {
              name: 'codex',
              installed: true,
              authenticated: false,
              config_path: null,
            },
            {
              name: 'claude-code',
              installed: true,
              authenticated: true,
              config_path: '~/.config/claude-code/config.json',
            },
          ],
          current_config: currentConfig,
        }),
      );
      return;
    }

    if (pathname === '/api/onboard/multiplexers') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          multiplexers: [
            { id: 'tmux', display_name: 'tmux', version: '3.3a', available: true },
            { id: 'zellij', display_name: 'Zellij', version: '0.39.0', available: true },
            { id: 'screen', display_name: 'GNU Screen', version: null, available: false },
          ],
        }),
      );
      return;
    }

    if (pathname === '/api/onboard/agents') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          agents: [
            {
              id: 'codex',
              display_name: 'Codex',
              version: '0.1.0',
              available: true,
              authenticated: false,
            },
            {
              id: 'claude-code',
              display_name: 'Claude Code',
              version: '1.2.3',
              available: true,
              authenticated: true,
            },
            {
              id: 'copilot',
              display_name: 'Copilot',
              version: null,
              available: false,
              authenticated: false,
            },
          ],
        }),
      );
      return;
    }

    if (pathname === '/api/onboard/select-tools' && req.method === 'POST') {
      let _body = '';
      req.on('data', chunk => {
        _body += chunk.toString();
      });
      req.on('end', () => {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ success: true, config_path: '/tmp/test-config.toml' }));
      });
      return;
    }

    if (pathname === '/api/onboard/enable-fskit' && req.method === 'POST') {
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ success: true, newly_enabled: true, activated: true }));
      return;
    }

    if (pathname === '/api/onboard/system-setup' && req.method === 'POST') {
      let _body = '';
      req.on('data', chunk => {
        _body += chunk.toString();
      });
      req.on('end', () => {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            daemon_installed: true,
            cli_symlink_created: true,
            errors: [],
          }),
        );
      });
      return;
    }

    if (pathname === '/api/onboard/import-credentials' && req.method === 'POST') {
      let _body = '';
      req.on('data', chunk => {
        _body += chunk.toString();
      });
      req.on('end', () => {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ success: true, imported_from: 'mock' }));
      });
      return;
    }

    if (pathname === '/api/onboard/complete' && req.method === 'POST') {
      let body = '';
      req.on('data', chunk => {
        body += chunk.toString();
      });
      req.on('end', () => {
        let sessionImport: { enabled: boolean; agents: string[] } = {
          enabled: true,
          agents: [],
        };
        if (body.trim()) {
          try {
            const parsed = JSON.parse(body) as {
              session_import?: { enabled?: boolean; agents?: string[] };
            };
            if (parsed.session_import) {
              sessionImport = {
                enabled: parsed.session_import.enabled !== false,
                agents: Array.isArray(parsed.session_import.agents)
                  ? parsed.session_import.agents
                  : [],
              };
            }
          } catch {
            // Keep default "Import all" if body isn't JSON
          }
        }
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(
          JSON.stringify({
            success: true,
            onboarding_completed_at: new Date().toISOString(),
            session_import: {
              enabled: sessionImport.enabled,
              triggered: sessionImport.enabled,
              in_progress: false,
              imported: 0,
              skipped: 0,
              failed: 0,
              agents: sessionImport.agents,
            },
          }),
        );
      });
      return;
    }

    // Existing API endpoints
    res.writeHead(200, { 'Content-Type': 'application/json' });

    // Return properly structured mock data for known endpoints
    if (pathname === '/api/v1/sessions') {
      res.end(
        JSON.stringify({
          items: [],
          pagination: {
            page: 1,
            per_page: 20,
            total: 0,
            total_pages: 0,
          },
        }),
      );
    } else if (pathname === '/api/v1/drafts') {
      res.end(JSON.stringify({ items: [] }));
    } else if (pathname === '/api/v1/tasks') {
      // Matches TaskListResponse shape in js-libs/rest-client/src/types.ts.
      // Dashboard reads `data.tasks.length` — an untyped `{mock:true}` fallback
      // makes that throw and short-circuits the whole Electron WebUI mount.
      res.end(JSON.stringify({ tasks: [], total: 0 }));
    } else if (pathname === '/api/v1/agents') {
      // The dashboard uses this catalog to populate the draft model selector.
      // Keep the integration server aligned with the production capability
      // endpoint instead of returning the untyped default mock object.
      res.end(
        JSON.stringify({
          items: [
            { type: 'codex', versions: ['latest'] },
            { type: 'claude-code', versions: ['latest'] },
          ],
        }),
      );
    } else {
      // Default mock response for other endpoints
      res.end(JSON.stringify({ mock: true, endpoint: pathname }));
    }
    return;
  }

  // Try to serve from CSR build if available
  if (hasCSRBuild()) {
    if (serveStaticFile(res, pathname)) {
      return;
    }
  }

  // Fall back to mock HTML for root and HTML requests
  if (pathname === '/' || pathname.endsWith('.html')) {
    res.writeHead(200, { 'Content-Type': 'text/html' });
    res.end(MOCK_HTML);
    return;
  }

  // 404 for everything else
  res.writeHead(404, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify({ error: 'Not Found', path: pathname }));
});

server.listen(PORT, () => {
  const actualPort = (server.address() as { port: number }).port;

  // Machine-parseable port announcement — always printed (even in quiet mode)
  // so that test harnesses can discover the dynamically assigned port.
  // See docs/contributors/how-to-solve-test-concurrency-issues.md
  console.log(`[mock-server] listening on port ${actualPort}`);

  log(`Server listening on http://localhost:${actualPort}`);
  log(`CSR build available: ${hasCSRBuild()}`);
  if (hasCSRBuild()) {
    log(`Serving static files from: ${WEBUI_DIST_DIR}`);
  } else {
    log('Using mock HTML fallback');
  }
});

// Graceful shutdown
process.on('SIGTERM', () => {
  log('Received SIGTERM, shutting down...');
  server.close(() => {
    log('Server closed');
    process.exit(0);
  });
});

process.on('SIGINT', () => {
  log('Received SIGINT, shutting down...');
  server.close(() => {
    log('Server closed');
    process.exit(0);
  });
});
