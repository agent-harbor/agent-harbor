# CI Baseline — PR #449 (commit 16b45c00e)

Recorded after adding `timeout-minutes: 10` to all jobs and the fileset
centralization commits. This is the starting point before wiring
`analyze-changes` outputs into each workflow.

## Passes ✅

| Job                            | Duration | Notes                         |
| ------------------------------ | -------- | ----------------------------- |
| Accessibility Tests (WCAG AA)  | 5s       | webui-tests.yml               |
| All Electron Tests Complete    | 6s       | electron-tests.yml (gate job) |
| Build devshell \| x86_64-linux | 1m14s    | nix-ci.yml                    |
| Build package \| x86_64-linux  | 37s      | nix-ci.yml                    |
| Comment all deployment links   | 6s       | deploy-sites.yml              |
| Report skipped tests           | 10s      | ci.yml                        |
| test-matrix                    | 3s       | ci.yml                        |

## Failures ❌

| Job                                       | Duration | Root cause                                                     |
| ----------------------------------------- | -------- | -------------------------------------------------------------- |
| Analyze changed file-sets                 | 20s      | **Our bug**: `python3` not on PATH without `devshell: default` |
| Build Electron Windows packages           | 10m9s    | **Our timeout**: Windows build needs >10min                    |
| Rust tests \| windows-x64 (1/3)           | 10m11s   | **Our timeout**: Windows tests need >10min                     |
| Rust tests \| windows-x64 (2/3)           | 10m19s   | **Our timeout**: Windows tests need >10min                     |
| Rust tests \| windows-x64 (3/3)           | 10m20s   | **Our timeout**: Windows tests need >10min                     |
| All Tests Complete                        | 5s       | webui-tests.yml gate (upstream e2e/perf/scenario failed)       |
| Build Linux packages                      | 1m28s    | Pre-existing: deb build failure                                |
| commitlint                                | 18s      | Pre-existing: `yarn install` failure on runner                 |
| Deploy Docs/WebUI/Storybook/Website       | 21-22s   | Pre-existing: Cloudflare Pages (no token on PR branch?)        |
| E2E Tests (Playwright)                    | 23s      | Pre-existing: runner/Chromium issue                            |
| Integration Tests (Playwright + Electron) | 22s      | Pre-existing: runner issue                                     |
| lint                                      | 18s      | Pre-existing: runner/prek issue                                |
| Performance Tests                         | 22s      | Pre-existing: runner/Chromium issue                            |
| PTY Tests                                 | 18s      | Pre-existing: runner issue                                     |
| Rust tests                                | 4s       | Gate job (upstream shards failed)                              |
| Rust tests \| aarch64-darwin (1/1)        | 2m27s    | Pre-existing: macOS runner failure                             |
| Rust tests \| x86_64-linux (1/3)          | 2m30s    | Pre-existing: test failures                                    |
| Rust tests \| x86_64-linux (2/3)          | 1m21s    | Pre-existing: test failures                                    |
| Rust tests \| x86_64-linux (3/3)          | 56s      | Pre-existing: test failures                                    |
| Scenario Tests                            | 21s      | Pre-existing: runner issue                                     |
| Unit Tests (electron)                     | 20s      | Pre-existing: runner issue                                     |
| Unit Tests (webui)                        | 34s      | Pre-existing: runner issue                                     |
| Wayland GUI Tests (Sway)                  | 27s      | Pre-existing: runner issue                                     |
| webui                                     | 17s      | Pre-existing: runner issue                                     |
| X11 GUI Tests (Xvfb)                      | 20s      | Pre-existing: runner issue                                     |

## Skipping ⏭️

| Job                                           | Reason                               |
| --------------------------------------------- | ------------------------------------ |
| Cloud automation mock                         | `if: ${{ false }}` — disabled        |
| Verify .deb / .rpm / .apk / .pkg / install.sh | Build Linux packages failed upstream |

## Pending (macOS runners slow to start)

- Build devshell \| aarch64-darwin
- Build package \| aarch64-darwin

## Action items before gating on analyze-changes

1. Fix `analyze-changes`: add `devshell: default` to setup-nix ✅ (in next commit)
2. Fix Windows job timeouts: `test-rust-windows` → 30min, `build-electron-windows` → 30min
