/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Early validation of the Nix-provided Chromium browser.
// On NixOS, the Nix Chromium is the ONLY working option (Playwright's bundled
// binaries won't work due to dynamic linker differences). On macOS, the Nix
// Chromium may crash with SIGBUS if the revision is mismatched.
// We validate early and fail with a clear message rather than letting every
// test fail with cryptic "Page crashed" errors.
(function validateBrowserSetup() {
  const exe = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  if (!exe) return; // No Nix Chromium configured, Playwright will use its own

  try {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const { execSync } = require('child_process');
    execSync(
      `"${exe}" --headless --disable-gpu --no-sandbox --screenshot=/dev/null "data:text/html,<h1>ok</h1>"`,
      { timeout: 15000, stdio: 'pipe' },
    );
  } catch (e: any) {
    const signal = e.signal || '';
    const isSigbus =
      signal === 'SIGBUS' || (e.stderr && e.stderr.toString().includes('BUS_ADRALN'));
    if (isSigbus) {
      console.error(`
╔══════════════════════════════════════════════════════════════════════╗
║  ❌ Nix Chromium SIGBUS crash detected                             ║
╠══════════════════════════════════════════════════════════════════════╣
║                                                                      ║
║  The Nix-provided Chromium at:                                       ║
║  ${exe.slice(0, 66)}
║                                                                      ║
║  crashes with SIGBUS (Bus Error) on this platform.                   ║
║  This is typically caused by a Chromium revision mismatch.           ║
║                                                                      ║
║  To fix:                                                             ║
║  1. Run: nix flake update                                           ║
║  2. Run: just sync-playwright-install                                ║
║  3. Ensure @playwright/test version matches nix playwright-driver    ║
║                                                                      ║
║  Current Nix Playwright version: ${process.env.PLAYWRIGHT_NIX_VERSION || 'unknown'}
║  Browser revision: chromium-${process.env.PLAYWRIGHT_CHROMIUM_REVISION || 'unknown'}
║                                                                      ║
║  For details: docs/research/Using-Playwright-with-Nix.md            ║
╚══════════════════════════════════════════════════════════════════════╝
`);
      process.exit(1);
    }
    // Non-SIGBUS failure — might be a transient issue, let Playwright try
    console.warn(`⚠️  Nix Chromium smoke test failed (${signal || 'unknown'}), proceeding anyway`);
  }
})();

import { defineConfig, devices } from '@playwright/test';

/**
 * @see https://playwright.dev/docs/test-configuration
 */

// Shared Chromium args for CI and Wayland environments
const chromiumArgs = [
  // macOS 26 Tahoe: Chromium crashes with EXC_BAD_ACCESS in ImageIO when
  // processing Google Fonts loaded via CSS @import. Disabling remote fonts
  // prevents the crash. E2E tests don't need custom fonts for correctness.
  ...(process.platform === 'darwin' ? ['--disable-remote-fonts'] : []),
  // Disable sandbox for CI environments (required for Nix chromium in containerized runners)
  ...(process.env.CI
    ? [
        '--no-sandbox',
        '--disable-setuid-sandbox',
        '--disable-gpu',
        '--disable-dev-shm-usage',
        // Chrome 143+ zygote process fails in NixOS CI - disable it
        '--no-zygote',
        '--disable-features=VizDisplayCompositor',
      ]
    : []),
  // Wayland support
  ...(process.env.WAYLAND_DISPLAY ? ['--ozone-platform=wayland'] : []),
];

// On macOS 26+ (Tahoe), Chromium crashes with SIGBUS on complex pages.
// start-servers.sh sets PLAYWRIGHT_USE_FIREFOX=1 when this is detected.
const useFirefox = process.env.PLAYWRIGHT_USE_FIREFOX === '1';
if (useFirefox) {
  console.log('ℹ️  Config: using Firefox (Chromium crashes on this platform)');
}

// Device configuration: Desktop Chrome by default, Desktop Firefox on macOS
const desktopDevice = useFirefox ? devices['Desktop Firefox'] : devices['Desktop Chrome'];
const desktopBrowserName = useFirefox ? ('firefox' as const) : ('chromium' as const);

// Browser launch options
const nixBrowserLaunchOptions = useFirefox
  ? {
      launchOptions: {
        executablePath: process.env.PLAYWRIGHT_FIREFOX_EXECUTABLE,
      },
    }
  : process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
    ? {
        launchOptions: {
          executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,
          args: chromiumArgs,
        },
      }
    : {};

// Worker count. Without a RunQuota lease this is the suite's own choice (one
// worker in CI, two elsewhere). The `webui-test*` recipes run the suite under
// `runquota run` (the Justfile's `rq-webui` bridge), which sets
// RUNQUOTA_RUN_WIDTH to the granted width; the config caps the workers by it.
// The bridge's Playwright adapter cannot pass `--workers` itself here:
// start-servers.sh runs `yarn test`, whose script is
// `node ../../node_modules/playwright/cli.js test` (package.json), and the
// bridge only sees the outer command, which no adapter recognises.
const defaultWorkers = process.env.CI ? 1 : 2;
const runQuotaWidth = Number.parseInt(process.env.RUNQUOTA_RUN_WIDTH ?? '', 10);
const workers =
  Number.isInteger(runQuotaWidth) && runQuotaWidth > 0
    ? Math.min(defaultWorkers, runQuotaWidth)
    : defaultWorkers;

export default defineConfig({
  testDir: '.',
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 2 : 0,
  workers,
  reporter: [['./reporters/minimal-reporter'], ['junit', { outputFile: 'results.xml' }]],
  use: {
    // A developer's own locale never changes a test's result (specs/Localization.md § Tests).
    locale: 'en-US',
    baseURL: process.env.BASE_URL || 'http://localhost:3002',
    trace: 'on',
    headless: process.env.PLAYWRIGHT_HEADLESS !== 'false',
    screenshot: 'only-on-failure',
    video: 'off',
    launchOptions: {
      args: chromiumArgs,
    },
  },

  projects: [
    {
      name: 'api-tests',
      testMatch: '**/api-contract.spec.ts',
      use: {
        // These contract tests hit the mock REST API directly. The harness
        // (start-servers.sh) allocates the mock on a dynamic port and exports
        // MOCK_API_BASE_URL; fall back to the legacy 3001 for manual runs.
        baseURL:
          process.env.API_BASE_URL || process.env.MOCK_API_BASE_URL || 'http://localhost:3001',
      },
    },
    {
      name: 'build-tooling-tests',
      testMatch: '**/build-tooling.spec.ts',
      use: {
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
      },
    },
    {
      name: 'infrastructure-tests',
      testMatch: '**/example.spec.ts',
      use: {
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
      },
    },
    {
      name: 'browser-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      testMatch: [
        '**/layout-navigation.spec.ts',
        // FM16 (RS-AREQ9..13): the changes sidebar's AREQs tab and scopes on /changes (mock ChangesApi).
        '**/review-sidebar-areqs.spec.ts',
        '**/accessibility.spec.ts',
        '**/localstorage-persistence.spec.ts',
        '**/draft-debug.spec.ts',
        '**/simple-test.spec.ts',
        '**/tomselect-debug.spec.ts',
        '**/fixed-height-cards.spec.ts',
        '**/mock-api-example.spec.ts',
        '**/model-selection-task-payload.spec.ts',
        // Status-Row-And-Cost-Meter M12d (WPAR-AREQ4): the launch dialog's Account
        // row per agent and the web account picker, driven against the real SSR
        // task entry card with the picker endpoint doubled via the mock control API
        // and the launch body read back from the mock's request log.
        '**/status-row-parity-launch-account.spec.ts',
        // Status-Row-And-Cost-Meter M12a (WPAR-AREQ1, WPAR-AREQ2): the cost, spending-rate and
        // context chips and popups of the task details page, over the mock's real usage-summary
        // routes with usage records pushed into a seeded session.
        '**/status-row-parity-cost-context.spec.ts',
        // Status-Row-And-Cost-Meter M12a (WPAR-AREQ1, WUI-AREQ1): the compact cost chip on
        // a dashboard task card, with usage pushed into one of two seeded sessions and the card's
        // watch-stream requests counted.
        '**/status-row-parity-card-chip.spec.ts',
        // Status-Row-And-Cost-Meter M12b (WPAR-AREQ2): the context popup's breakdown rows, with the
        // endpoint's answers and refusals served by the mock control API and the asks counted.
        '**/status-row-parity-context-breakdown.spec.ts',
        // Status-Row-And-Cost-Meter M12c (WPAR-AREQ3, WPAR-AREQ4): the runway chip, the account
        // popup, Switch Account and the account picker with its confirm step, with the account
        // routes served by the mock control API and the switch bodies read from the mock's log.
        '**/status-row-parity-account-switch.spec.ts',
        // M12c against a real hub: run only by the Rust launcher, which sets
        // REAL_HUB_LOGIN_CODE (the spec skips otherwise).
        '**/status-row-parity-account-switch.real-hub.spec.ts',
        // New Task form: no validation messages until an edit or a launch attempt.
        '**/draft-validation-after-interaction.spec.ts',
        '**/complete-rest-m1-task-details.spec.ts',
        '**/history-sidebar-filters.spec.ts',
        // HSS4 (specs/Hub-Synced-Session-Search.md): the top bar's search box on the
        // dashboard and task details, with GET /api/v1/search/sessions stubbed.
        '**/session-search-box.spec.ts',
        // WebUI-PRD § Home (WHOME-AREQ1..WHOME-AREQ4, FM18): the conversation page,
        // its tree, the full-screen dashboard and the Send to dialog.
        '**/home-conversation.spec.ts',
        '**/complete-rest-m5-conversation-export-downloads.spec.ts',
        '**/complete-rest-m9-task-details-snapshot-diff.spec.ts',
        // Session-Analytics M4: Task Details health chips (halts prevented +
        // changes recorded · disk) and the Snapshot Browser recorded-changes
        // reclamation surface, driven against the real SSR /tasks/:id route
        // with the session + fs-snapshots + reclaim endpoints doubled via
        // MockServerClient + `page.route`.
        '**/session-analytics-m4-health-chips.spec.ts',
        '**/session-analytics-m4-snapshot-reclaim.spec.ts',
        // Agent-Question-Automation M6: the inline AGENT QUESTION activity card
        // (blocked amber/red treatment, per-kind controls; submit → answer
        // endpoint → Session::deliver) and inbox-on-stop routing (a session
        // stopped on an unanswered blocking question surfaces in the
        // Input-Required inbox blocked bucket, answerable from there). Both
        // specs are ENV-GATED on AH_E2E_WEBUI_LIVE=1 (they need the SSR app +
        // mock control API). The WebUI E2E CI job explicitly sets the flag.
        '**/agent-question-m6-inline-card.spec.ts',
        '**/agent-question-m6-inbox-on-stop.spec.ts',
        // Inbox Prioritization M5: the server's order, Prev / Next, chips.
        '**/inbox-prioritization.spec.ts',
        // Spend Circuit-Breakers M5: the budget approval card of a session
        // paused by budget, in the bell's list and on its page, over the
        // mock's real inbox, spend ledger and approve-budget handler.
        '**/spend-m5-budget-approval.spec.ts',
        '**/session-analytics-m5-navigation.spec.ts',
        '**/session-analytics-m5-context-heatmap.spec.ts',
        // Platform-Analytics PM2: commercial (platform-only) Analytics views —
        // per-user tokens, equivalent cost per subscription, per-user activity
        // and concurrent sessions — rendered on the commercial platform in the
        // global Analytics view, driven against the real SSR /analytics route
        // with capabilities + the analytics/platform-analytics endpoints doubled
        // via `page.route`.
        '**/platform-analytics-pm2-commercial-views.spec.ts',
        // Platform-Analytics PM3: per-user prompt feed — scoping the global
        // Analytics view to a selected user renders that user's authored
        // messages (prompts, follow-ups, feedback responses) prominently with
        // agent activity as secondary context, each linking into its session
        // timeline + Task Details. Driven against the real SSR /analytics route
        // with capabilities + the analytics/platform-analytics/prompt-feed
        // endpoints doubled via `page.route`.
        '**/platform-analytics-pm3-prompt-feed.spec.ts',
        // Plugin-Framework X7a: the SolidStart Analytics screen mounts the
        // mini-LiveView plugin panel container behind `experimental.plugins` and
        // renders the repo-stats plugin panel with live streamed content + a
        // data-ah-action round-trip; absent + unchanged when the flag is off.
        '**/plugin-panel-live.spec.ts',
        // PMON-M2: the live promotion monitor panel spans the plugin grid's row
        // (span "row") at 1280 px while another plugin's panel keeps one column.
        '**/plugin-promotion-monitor.spec.ts',
        // Plugin-Framework X7b: the dashboard renders plugin inbox-item cards
        // (source-attributed, distinct from agent task cards, action round-trip)
        // behind `experimental.plugins`, and the Analytics screen renders a
        // commercial activity-feed card only on the commercial tier; both absent
        // + unchanged when the flag is off / on OSS.
        '**/plugin-inbox-activity.spec.ts',
        '**/complete-rest-m10-session-forking.spec.ts',
        '**/complete-rest-m11-binary-file-preview.spec.ts',
        '**/session-viewer-m6-click-to-open.spec.ts',
        '**/session-viewer-m8-terminal.spec.ts',
        // Clickable identifiers: the WebUI surfaces of a session a real agent
        // ran under the recorder. Driven by
        // tests/e2e-tests/acp-client-runs-scenario/tests/clickable_identifiers_matrix.rs,
        // which records the session and names it in AH_CLK_RECORDED_SESSION.
        // Collected only then: without a recording the spec has nothing to
        // show, and naming it without one fails with "No tests found" rather
        // than reporting a skip.
        ...(process.env.AH_CLK_RECORDED_SESSION
          ? ['**/clickable-identifiers-recorded-session.spec.ts']
          : []),
        // Fleet-Connect M12: a browser attachment and a CLI attachment to ONE
        // live session. Lives beside the M8 terminal spec because it needs the
        // same real mock server and the same WS bridge; what it adds is the
        // second attachment, which is the only way the "CLI and browser cannot
        // diverge" claim is testable at all.
        '**/fleet-connect-m12-browser-and-cli-attach.spec.ts',
        '**/complete-rest-m12-time-travel-and-branch.spec.ts',
        '**/complete-rest-m13-open-ide-modes.spec.ts',
        '**/complete-rest-m66-task-details-starting-points.spec.ts',
        '**/complete-rest-m66-task-details-ah-browser.spec.ts',
        // NSP5: the task page's contraction record (removed repositories and
        // why), on the M66 task-details fixture.
        '**/nsp5-task-details-contraction.spec.ts',
        '**/complete-rest-m17-custom-form-feedback.spec.ts',
        '**/share-task.spec.ts',
        '**/spec-suggestions.spec.ts',
        '**/scheduled-tasks-dashboard.spec.ts',
        // M17: WebUI /auth/device verification view, driven with a WebAuthn
        // virtual authenticator (CDP) + a stateful device-grant mock.
        '**/device-verification.spec.ts',
        // M2: Authentication UI flows (sign-up→verify→sign-in, password reset,
        // OAuth), driven against the real SSR auth routes with stateful in-test
        // auth-endpoint doubles installed via `page.route`.
        '**/auth-signup-signin.spec.ts',
        '**/auth-password-reset.spec.ts',
        '**/auth-oauth-signin.spec.ts',
        // M15: Hosted front-door + identity browser behaviors (logged-out app
        // route → marketing; .dev/www aliases 308 → canonical with no session
        // cookie; logged-in canonical renders the app; marketing login CTA returns
        // to the requested app path; required-2FA login completes the second-factor
        // challenge before the app session). Driven with stateful front-door +
        // identity doubles installed via `page.route`; the host-based server
        // routing is independently proven by
        // crates/ah-rest-server/tests/hosted_readiness.rs.
        '**/hosted-front-door.spec.ts',
        // M3: Onboarding flow (sign-up → create org → free plan → dashboard) and
        // platform-shell nav injection, driven against the real SSR routes with
        // stateful in-test M1/M3 endpoint doubles installed via `page.route`.
        '**/onboarding-flow.spec.ts',
        '**/platform-nav-items.spec.ts',
        // M5: Team Management UI (invite member, change role, remove member,
        // seat-limit warning), driven against the real SSR /portal/team route
        // with stateful CSRF-checked in-test M4 team/invitation doubles
        // installed via `page.route`.
        '**/team-management.spec.ts',
        // M7: Subscription & Plan UI (view current plan, upgrade Free→Team via
        // Stripe Checkout, add payment method via Stripe Elements SetupIntent),
        // driven against the real SSR /portal/subscription route with stateful
        // CSRF-checked in-test ah-billing doubles + a Stripe.js double installed
        // at the `~/lib/stripe` boundary via `page.addInitScript`.
        '**/subscription-management.spec.ts',
        // M8: Billing & Invoices UI (view invoice history with date filter,
        // download invoice PDF, current-period cost summary matching seats +
        // executor hours), driven against the real SSR /portal/billing route
        // with stateful CSRF-checked in-test ah-billing doubles installed via
        // `page.route` (including an application/pdf invoice-PDF endpoint).
        '**/billing-invoices.spec.ts',
        // M9: Enhanced Usage Dashboard UI (seat + executor charts render with
        // data, per-machine-class / per-project / per-member breakdowns, CSV
        // export), driven against the real SSR /portal/usage route with stateful
        // CSRF-checked in-test platform usage doubles installed via `page.route`
        // (including a text/csv usage-export endpoint).
        '**/usage-dashboard.spec.ts',
        // M11: Managed Executor UI (provision via modal → executor appears,
        // stop/start flip status, running cost = uptime × per-second rate),
        // driven against the real SSR /portal/executors route with stateful
        // CSRF-checked in-test managed-executor doubles installed via `page.route`
        // (machine-class catalog + executor CRUD/start/stop/terminate).
        '**/executor-rental.spec.ts',
        // M13: Organization Settings UI (update name + default settings; delete
        // organization via type-to-confirm that starts a deletion SAGA/JOB and
        // shows the cutover/retained/failures/completion status — NOT an instant
        // delete), driven against the real SSR /portal/settings route with
        // stateful CSRF-checked in-test org-settings + deletion-job doubles
        // installed via `page.route`.
        '**/org-settings.spec.ts',
        // CFG5 (Configuration-System Reform): the org/people/grants editor —
        // editing roles/people/grants in the commercial WebUI writes the org
        // configuration fragment and pins `org.*` at the org/team layer (bumping
        // the fragment version), driven against the real SSR /portal/org-config
        // route with a stateful CSRF-checked org-fragment double installed via
        // `page.route`. Mirrors the CFG5 backend handlers in
        // platform/crates/ah-platform-api/src/org_config_handlers.rs.
        '**/org-config-editor.spec.ts',
        // Public-Telemetry-Badges M5: Settings → Public Badge — save the badge
        // configuration, see the dark/light previews load from the WebUI's own
        // origin, copy the README snippet and hide an organization, driven
        // against the real SSR /settings route with a stateful settings + SVG
        // double installed via `page.route`.
        '**/telemetry-badge-settings.spec.ts',
        // Specs that carry `@accessibility`-tagged tests. Each spec's
        // beforeEach seeds the required mock data via MockServerClient
        // so the relevant card mounts; the underlying component
        // changes that the failing accessibility tests previously
        // surfaced (store-init race in SessionContext, ARIA exposure
        // on the TomSelectComponent wrapper) have since landed, so
        // these files are wired in here.
        '**/draft-save-status.spec.ts',
        '**/toast-visual.spec.ts',
        '**/tom-select-components.spec.ts',
      ],
    },
    {
      // VUC-D1.6: the staged agent-call labs page against its own servers (the call
      // server and the fake talker, started by the spec); needs the labs bundle
      // (VITE_AH_LABS=1 just webui-build-csr), not the mock REST servers.
      name: 'call-demo-labs',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        ...nixBrowserLaunchOptions,
      },
      testMatch: ['**/call-demo-labs.spec.ts'],
    },
    {
      name: 'admin-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      // Admin-plane specs, including the M12 admin panel suite:
      //   - e2e_admin_customer_list      (customer table + search/plan filter)
      //   - e2e_admin_revenue_dashboard  (MRR + seat/executor revenue split)
      //   - e2e_admin_fleet_overview     (cross-tenant executor fleet table)
      //   - admin_artifact_separation    (the build/config half of
      //     `admin_plane_is_separate_artifact_and_rejects_tenant_creds`; the
      //     credential-rejection + two-person-approval half is the Rust test
      //     platform/crates/ah-platform-api/tests/admin_plane_boundary.rs)
      // All four live under tests/admin/ and are matched by the glob below.
      testMatch: ['**/admin/**/*.spec.ts'],
    },
    {
      name: 'task-details-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      // The task details page redesign (specs/WebUI-Task-Details-Page.md): the
      // header overlap check against the served Storybook (`STORYBOOK_URL`) and,
      // as they land, the instant Next, terminal-and-sidebars and sidebar-list
      // checks against an isolated hub.
      testMatch: ['**/task-details/**/*.spec.ts'],
    },
    {
      name: 'portal-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      // Tenant self-service portal specs (M31): API-key self-service, the usage
      // + quota view, and the tenant-isolation checks. They drive the real SSR
      // /portal routes against the real portal router in `ah-admin-api`, which
      // start-servers.sh boots alongside the mock REST API. Without this
      // project entry the files under tests/portal/ matched no project at all
      // and silently never ran.
      testMatch: ['**/portal/**/*.spec.ts'],
    },
    {
      name: 'sign-in-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      // WSIGN-AREQ2 (specs/WebUI-PRD.md): the visual baseline of the sign-in
      // pages, per theme and at a phone width, against the served Storybook
      // (`STORYBOOK_URL`), as the task-details overlap check does.
      testMatch: ['**/tests/sign-in/**/*.spec.ts'],
    },
    {
      name: 'visual-regression-tests',
      fullyParallel: false,
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      testMatch: '**/visual-regression.spec.ts',
    },
    {
      name: 'performance-tests',
      use: {
        browserName: desktopBrowserName,
        ...desktopDevice,
        baseURL: process.env.BASE_URL || 'http://localhost:3002',
        ...nixBrowserLaunchOptions,
      },
      testMatch: '**/performance-tests.spec.ts',
    },
  ],
});
