/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { app, BrowserWindow } from 'electron';

export interface AutomationShellOptions {
  show?: boolean;
  width?: number;
  height?: number;
}

/**
 * Creates and manages the hidden automation shell window that hosts a webview
 * where Playwright drives the target provider pages. The window stays hidden
 * unless explicitly shown (e.g., when user interaction is required for login).
 */
export class AutomationShell {
  private window: BrowserWindow | null = null;
  private htmlDataUrl: string | null = null;

  async ensureWindow(opts: AutomationShellOptions = {}): Promise<BrowserWindow> {
    if (this.window && !this.window.isDestroyed()) {
      if (opts.show) this.show();
      return this.window;
    }

    await app.whenReady();

    this.window = new BrowserWindow({
      width: opts.width ?? 1280,
      height: opts.height ?? 900,
      show: !!opts.show,
      backgroundColor: '#0b1224',
      title: 'Agent Harbor Automation',
      webPreferences: {
        contextIsolation: false,
        nodeIntegration: false,
        sandbox: false,
        webviewTag: true,
        // No preload. This window named `../renderer/preload.mjs`, which from
        // the bundled `dist-electron/index.js` lies outside the app, so it
        // never loaded; the shell page already works without `electronAPI`
        // (its Hide button checks for it). The shared preload could not work
        // here anyway: it uses `contextBridge`, which needs context isolation.
      },
    });

    this.window.on('closed', () => {
      this.window = null;
    });

    await this.window.loadURL(this.buildHtml());
    return this.window;
  }

  async loadTarget(url: string): Promise<void> {
    const win = await this.ensureWindow();
    await win.webContents.executeJavaScript(
      `window.loadAutomationTarget && window.loadAutomationTarget(${JSON.stringify(url)});`,
    );
  }

  show(): void {
    if (this.window && !this.window.isDestroyed()) {
      this.window.show();
      this.window.focus();
    }
  }

  hide(): void {
    if (this.window && !this.window.isDestroyed()) {
      this.window.hide();
    }
  }

  id(): number | null {
    return this.window?.id ?? null;
  }

  url(): string | null {
    return this.window?.webContents.getURL() ?? null;
  }

  private buildHtml(): string {
    if (this.htmlDataUrl) return this.htmlDataUrl;

    const html = `<!doctype html>
<html lang="en">
<head>
  <meta charset="UTF-8" />
  <title>Agent Harbor Automation</title>
  <style>
    :root { color-scheme: dark; }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      background: #0b1224;
      color: #e2e8f0;
      font-family: "Inter", system-ui, -apple-system, sans-serif;
      display: flex;
      flex-direction: column;
      height: 100vh;
    }
    #banner {
      display: flex;
      align-items: center;
      gap: 12px;
      padding: 12px 16px;
      background: linear-gradient(135deg, #0ea5e9, #6366f1);
      color: white;
      font-weight: 600;
      letter-spacing: 0.01em;
      box-shadow: 0 2px 12px rgba(0,0,0,0.25);
      z-index: 2;
    }
    #banner small { opacity: 0.85; font-weight: 500; }
    #automation-webview {
      border: 0;
      flex: 1 1 auto;
      width: 100%;
      background: #0b1224;
    }
    #cta {
      background: rgba(255,255,255,0.16);
      color: white;
      border: 1px solid rgba(255,255,255,0.3);
      border-radius: 6px;
      padding: 6px 10px;
      cursor: pointer;
    }
  </style>
</head>
<body>
  <div id="banner">
    <span>Agent Harbor automation</span>
    <small id="target-host">automation target</small>
    <span style="flex:1"></span>
    <button id="cta" type="button">Hide</button>
  </div>
  <webview id="automation-webview" partition="persist:agent-harbor-automation" allowpopups style="display:none;"></webview>
  <iframe
    id="automation-frame"
    name="automation-frame"
    style="border:0; flex:1 1 auto; width:100%; height:100%;"
  ></iframe>
  <script>
    const webview = document.getElementById('automation-webview');
    const iframe = document.getElementById('automation-frame');
    const hostLabel = document.getElementById('target-host');
    window.loadAutomationTarget = (url) => {
      try { hostLabel.textContent = new URL(url).host; } catch { hostLabel.textContent = 'automation target'; }
      webview.src = url;
      iframe.src = url;
    };
    document.getElementById('cta').onclick = () => {
      if (window.electronAPI && window.electronAPI.automationHide) {
        window.electronAPI.automationHide();
      }
    };
  </script>
</body>
</html>`;

    this.htmlDataUrl = 'data:text/html;charset=utf-8,' + encodeURIComponent(html);
    return this.htmlDataUrl;
  }
}

export const automationShell = new AutomationShell();
