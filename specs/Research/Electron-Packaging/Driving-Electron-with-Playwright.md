Here’s a concrete, end-to-end way to use **Playwright to automate an Electron app** that’s available in a **Nix flake devShell**.

I’ll assume:

- You already have a flake that gives you a devShell.
- Inside `nix develop`, your Electron app will either:
  - be runnable via a binary on `$PATH` (e.g. `my-electron-app`), or
  - have a known Nix store path (e.g. `${pkgs.my-electron-app}/bin/my-electron-app`).

---

## 1. How Playwright talks to Electron (mental model)

Playwright has an **experimental `electron` namespace** exposed as `_electron`. You don’t drive Chromium directly; you drive the Electron runtime itself. ([Playwright][1])

Basic pattern:

```ts
import { _electron as electron, ElectronApplication, Page } from 'playwright';

(async () => {
  // 1. Start Electron (either with your main.js or packaged binary)
  const electronApp: ElectronApplication = await electron.launch({
    args: ['main.js'], // or [], if you only use executablePath
    executablePath: '/path/to/your/electron-binary',
  });

  // 2. Get a window (each window is a normal Playwright Page)
  const window: Page = await electronApp.firstWindow();

  // 3. Use usual Playwright APIs
  await window.getByText('Login').click();

  // 4. Close when done
  await electronApp.close();
})();
```

- `ElectronApplication` lets you:
  - access all windows (`electronApp.windows()`),
  - listen to `window` events,
  - run code in the **main process** (`electronApp.evaluate()`), and
  - control windows as regular Playwright `Page` instances. ([Playwright][2])

Electron’s own docs now explicitly recommend Playwright for E2E testing and show this `_electron.launch({ args: ['main.js'] })` pattern. ([Electron][3])

---

## 2. Extend your flake devShell with Playwright

You want your devShell to provide:

- Node.js (for tests),
- Playwright’s _browsers_ (to keep it happy even if you don’t use them),
- env vars so Playwright doesn’t try to self-install stuff,
- a known path to your Electron app binary.

On NixOS, the usual trick is `playwright-driver.browsers` + a few env vars. ([nixos.wiki][4])

### Example `flake.nix` snippet (devShell only)

Adapt to your existing flake; the important bits are under `devShells`:

```nix
{
  description = "Dev shell with Electron app + Playwright";

  inputs.nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";

  outputs = { self, nixpkgs, ... }:
  let
    system = "x86_64-linux";
    pkgs   = nixpkgs.legacyPackages.${system};
  in {
    devShells.${system}.default = pkgs.mkShell {
      # Tools available inside `nix develop`
      packages = with pkgs; [
        nodejs_22
        playwright-driver.browsers  # Nix-provided Playwright browsers
        my-electron-app             # your packaged Electron app
      ];

      shellHook = ''
        # Let Playwright know where its browsers live (even if you rarely use them)
        export PLAYWRIGHT_BROWSERS_PATH=${pkgs.playwright-driver.browsers}
        export PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=1

        # (Optional) don’t auto-download browsers on npm install
        export PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1

        # Give tests a stable path to the Electron executable
        export MY_ELECTRON_APP="${pkgs.my-electron-app}/bin/my-electron-app"
      '';
    };
  };
}
```

This pattern (using `playwright-driver.browsers` + `PLAYWRIGHT_BROWSERS_PATH` and `PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS`) is exactly what the NixOS wiki and community examples recommend for Playwright. ([nixos.wiki][4])

Now:

```bash
nix develop
# you’re in the shell with node, your app, and Playwright’s browsers wired
```

---

## 3. Set up a Playwright test project (Node/TypeScript or JS)

You can follow the normal “Playwright + @playwright/test” setup; it works fine with Electron. ([til.simonwillison.net][5])

Inside the devShell:

```bash
npm init -y

# Install the test runner (this brings in playwright-core under the hood)
npm install -D @playwright/test

# (optional) TypeScript ergonomics
npm install -D typescript ts-node @types/node
npx tsc --init
```

Your `package.json` might end up like:

```json
{
  "name": "electron-playwright-tests",
  "private": true,
  "scripts": {
    "test": "playwright test"
  },
  "devDependencies": {
    "@playwright/test": "^1.48.0",
    "typescript": "^5.6.0",
    "ts-node": "^10.9.2"
  }
}
```

> You do **not** need the separate `playwright` npm package; `@playwright/test` is enough and is what the official “Electron + Playwright” examples use. ([til.simonwillison.net][5])

---

## 4. Configure Playwright for Electron tests

Create `playwright.config.ts`:

```ts
import { defineConfig } from '@playwright/test';

export default defineConfig({
  testDir: './tests',
  timeout: 60_000,
  use: {
    // You won’t use the browser projects, so keep this minimal
    screenshot: 'only-on-failure',
    trace: 'on-first-retry',
  },
  // We’ll drive Electron explicitly from tests instead of declaring browsers here.
});
```

You can later add projects if you also want “traditional” browser tests.

---

## 5. Launching your Electron app from a test

Create `tests/electron-smoke.spec.ts`:

```ts
import { test, expect } from '@playwright/test';
import { _electron as electron, ElectronApplication, Page } from 'playwright';

let electronApp: ElectronApplication;
let mainWindow: Page;

test.beforeAll(async () => {
  const executablePath = process.env.MY_ELECTRON_APP; // set in devShell

  if (!executablePath) {
    throw new Error('MY_ELECTRON_APP is not set');
  }

  electronApp = await electron.launch({
    executablePath,
    // Add args if your app expects them; many packaged apps work with no args
    args: [],
    // Optional: record videos for debugging
    // recordVideo: { dir: 'test-results/videos' },
  });

  // Wait for the first window
  mainWindow = await electronApp.firstWindow();
});

test.afterAll(async () => {
  await electronApp.close();
});

test('shows the main window and correct title', async () => {
  await mainWindow.waitForLoadState('domcontentloaded');

  const title = await mainWindow.title();
  await expect(title).toContain('My Electron App');
});

test('can click a button and see a result', async () => {
  await mainWindow.getByRole('button', { name: 'Login' }).click();
  await expect(mainWindow.getByText('Welcome, Zahary')).toBeVisible();
});
```

Key things:

- We use `_electron.launch({ executablePath })` because your app is **packaged and installed** via Nix, not run from `main.js` in dev mode. This is exactly how people test packaged apps like Microsoft Teams, VS Code, etc. ([GitHub][6])
- If you’re running in **dev mode** instead (e.g. `electron .`), use `args: ['.']` or `args: ['path/to/main.js']` and omit `executablePath`. ([Playwright][1])

Example dev-mode launch:

```ts
electronApp = await electron.launch({
  args: ['.'], // your Electron main script is resolved via package.json main
});
```

---

## 6. Working with multiple windows & main process

Once you have `electronApp`, you can do a lot more than just `firstWindow()`:

### a) Multiple windows

```ts
const allWindows = electronApp.windows(); // returns Page[]
const child = await electronApp.waitForEvent('window'); // waits for the next window

await child.bringToFront();
await child.getByText('Settings').click();
```

The API is documented as `ElectronApplication` in Playwright’s docs. ([Playwright][2])

### b) Calling into the **main process**

You can run code in the Electron main process via `electronApp.evaluate`:

```ts
// Get app version from main process
const appVersion = await electronApp.evaluate(({ app }) => app.getVersion());
console.log('Electron app version:', appVersion);

// Toggle some in-memory state in main process for testing
await electronApp.evaluate(({ ipcMain }) => {
  ipcMain.emit('enable-test-mode');
});
```

Playwright passes the **Electron module** into the callback, so you can use `app`, `BrowserWindow`, `ipcMain`, etc. ([Playwright][2])

### c) Debugging selectors in Electron

- Run `npx playwright test --debug` to get the inspector.
- Or just use `mainWindow.pause()` inside a test and interactively inspect. ([Playwright][7])

---

## 7. Running tests inside the Nix devShell

From your project root:

```bash
nix develop  # enter the shell with all deps

# First install dependencies (PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD is set in shell)
npm install

# Run tests
npx playwright test
# or: npm test
```

Thanks to:

- `PLAYWRIGHT_BROWSERS_PATH` and `playwright-driver.browsers` you don’t hit the “host system is missing dependencies” wall. ([nixos.wiki][4])
- `PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS=1` you skip the host validation that doesn’t play well with Nix. ([giacomodebidda.com][8])
- `MY_ELECTRON_APP` you always point at the correct Nix store path for your app.

---

## 8. Common pitfalls (especially on Nix)

1. **`firstWindow()` never returns**
   - Usually means your app never created a BrowserWindow (maybe it’s waiting on some env or CLI arg).
   - Try launching your app _normally_ inside `nix develop` and ensure it starts fine with the same env/args.
   - If your app uses `loadURL` later, you may want to wait for `window.waitForLoadState()` or specific selectors. ([GitHub][9])

2. **Playwright still tries to download browsers**
   - Make sure `PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1` is set **before** `npm install`. ([GitHub][10])
   - You don’t need to run `npx playwright install` at all when using Nix-managed browsers.

3. **Electron needs display / GPU**
   - On a headless CI Nix environment, run under Xvfb or similar, e.g.:

     ```bash
     xvfb-run -s "-screen 0 1920x1080x24" npx playwright test
     ```

4. **Different Electron builds per devShell**
   - Since Nix builds are immutable, your tests will always hit exactly the version of your app that the flake points to — which is good for reproducibility, but remember to bump the package in the flake when you upgrade the app.

---

## 9. Quick “checklist” you can reuse

1. **Flake devShell**
   - [ ] `nodejs` in `packages`.
   - [ ] `playwright-driver.browsers` in `packages`.
   - [ ] `PLAYWRIGHT_BROWSERS_PATH` and `PLAYWRIGHT_SKIP_VALIDATE_HOST_REQUIREMENTS` exported.
   - [ ] `MY_ELECTRON_APP` pointing to `${pkgs.my-electron-app}/bin/my-electron-app`.

2. **Node project**
   - [ ] `npm install -D @playwright/test` (+ TypeScript bits if desired).
   - [ ] `playwright.config.ts` with `testDir: './tests'`.

3. **Electron test**
   - [ ] Import `_electron` from `playwright`.
   - [ ] Call `electron.launch({ executablePath: process.env.MY_ELECTRON_APP })`.
   - [ ] Use `await electronApp.firstWindow()` to get a `Page`.
   - [ ] Interact with your app using normal Playwright APIs.

If you want, next step I can help you:

- adapt this to _your exact_ flake (you can paste your `flake.nix`), or
- sketch a more advanced fixture pattern (so each test gets its own clean Electron instance).

[1]: https://playwright.dev/docs/api/class-electron?utm_source=chatgpt.com 'Electron | Playwright'
[2]: https://playwright.dev/docs/api/class-electronapplication?utm_source=chatgpt.com 'ElectronApplication | Playwright'
[3]: https://www.electronjs.org/docs/latest/tutorial/automated-testing?utm_source=chatgpt.com 'Automated Testing - Electron'
[4]: https://nixos.wiki/wiki/Playwright?utm_source=chatgpt.com 'Playwright - NixOS Wiki'
[5]: https://til.simonwillison.net/electron/testing-electron-playwright?utm_source=chatgpt.com 'Testing Electron apps with Playwright and GitHub Actions'
[6]: https://github.com/microsoft/playwright/issues/20575?utm_source=chatgpt.com '[BUG] Electron App not able to find the firstWindow of Teams.'
[7]: https://playwright.dev/docs/api/class-testoptions?utm_source=chatgpt.com 'TestOptions | Playwright'
[8]: https://www.giacomodebidda.com/articles/playwright-on-nixos/?utm_source=chatgpt.com 'Playwright on NixOS - giacomodebidda.com'
[9]: https://github.com/microsoft/playwright/issues/13575?utm_source=chatgpt.com '[BUG] electronApp.firstWindow never returns any windows'
[10]: https://github.com/microsoft/playwright/issues/10489?utm_source=chatgpt.com "PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD doesn't seem to be working as ... - GitHub"
