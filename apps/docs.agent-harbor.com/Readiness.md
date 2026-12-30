# Feature Readiness for Trunk-Based Development

> **Context**: Closed alpha / early access release
> **Methodology**: Test coverage as proxy for feature maturity
> **Generated**: 2026-04-01

---

## Maturity Bucket Definitions

| Bucket               | Test Coverage | Criteria                                                                   | Once critical properties are covered |
| -------------------- | ------------- | -------------------------------------------------------------------------- | ------------------------------------ |
| **Production Ready** | Very High     | 700KB+ tests OR 1000+ test annotations, live integration tests, unit + e2e | Ship to all users                    |
| **Beta Ready**       | High          | 500+ lines/annotations, comprehensive unit coverage                        | Ship with monitoring                 |
| **Alpha Quality**    | Medium        | Some tests present, inline tests or partial coverage                       | Ship to early adopters               |
| **Experimental**     | Low           | Minimal/no dedicated tests                                                 | Feature flag required                |

---

## Feature Categorization

### Production Ready

| Feature                    | Test Evidence                                                        | Location                                                     |
| -------------------------- | -------------------------------------------------------------------- | ------------------------------------------------------------ |
| **ChatGPT Adapter**        | 128KB unit tests + 44KB live tests                                   | `electron-app/src/main/browser-automation/adapters/chatgpt/` |
| **Claude Adapter**         | 44KB unit tests + 52KB live tests                                    | `electron-app/src/main/browser-automation/adapters/claude/`  |
| **Gemini Adapter**         | 40KB unit tests + 52KB live tests                                    | `electron-app/src/main/browser-automation/adapters/gemini/`  |
| **Grok Adapter**           | 60KB unit tests + 52KB live tests                                    | `electron-app/src/main/browser-automation/adapters/grok/`    |
| **Adapter Base Framework** | Selector (16KB), types (20KB), errors (12KB), live-test-utils (20KB) | `electron-app/src/main/browser-automation/adapters/`         |
| **Automation RPC Server**  | 1,485 lines - JSON-RPC, multi-adapter, streaming                     | `electron-app/src/main/__tests__/automation-rpc.test.ts`     |
| **WebUI**                  | 87 test files across viewmodel/state/components, 38K+ lines          | `webui/app/src/`                                             |
| **ah-tui (Terminal UI)**   | 88 test files, 1,568 test annotations, fuzz tests, scenario tests    | `crates/ah-tui/`                                             |
| **ah-agents**              | 742 tests (673 inline + 69 integration), 45K LOC                     | `crates/ah-agents/`                                          |

**Total**: ~704KB adapter tests + 6,500+ lines Electron core tests + 2,300+ Rust tests in core crates

---

### Beta Ready

| Feature                         | Test Evidence                                                           | Location                                                      |
| ------------------------------- | ----------------------------------------------------------------------- | ------------------------------------------------------------- |
| **ah-core**                     | 453 tests (370 inline + 83 integration), 34.5K LOC                      | `crates/ah-core/`                                             |
| **ah-rest-server**              | 342 tests (155 inline + 187 integration), 24.6K LOC                     | `crates/ah-rest-server/`                                      |
| **ah-mux (Multiplexer)**        | 267 tests (258 inline + 9 integration), 19.3K LOC                       | `crates/ah-mux/`                                              |
| **ah-hang-diag**                | 594 inline tests - hang diagnostics and detection                       | `crates/ah-hang-diag/`                                        |
| **ah-vm-provision**             | 159 tests (106 inline + 53 integration), 6.7K LOC                       | `crates/ah-vm-provision/`                                     |
| **LLM API Proxy**               | 148 tests across 11 test files                                          | `crates/llm-api-proxy/`                                       |
| **ah-recorder**                 | 139 tests (124 inline + 15 integration), 10.8K LOC                      | `crates/ah-recorder/`                                         |
| **AgentHarborFS Core**          | 130 inline tests, 15.7K LOC, stress tests present                       | `crates/agentharborfs-core/`                                  |
| **ACP Bridge**                  | 108 tests (78 inline + 30 integration), deeply integrated across crates | `crates/ah-acp-bridge/`                                       |
| **ah-cli**                      | 41 test files, 493+ inline tests                                        | `crates/ah-cli/`                                              |
| **ah-local-db**                 | 90 tests (78 inline + 12 integration), 7.9K LOC                         | `crates/ah-local-db/`                                         |
| **WebUI Subprocess Management** | 932 lines - restart logic, crash detection, stability thresholds        | `electron-app/src/main/__tests__/ah-webui-subprocess.test.ts` |
| **Configuration System**        | 544 lines - persistence, defaults, shortcuts                            | `electron-app/src/main/__tests__/config.test.ts`              |
| **Notifications**               | 1,031 lines - crash alerts, queuing                                     | `electron-app/src/main/__tests__/notifications.test.ts`       |
| **Keyboard Shortcuts**          | 990 lines - global registration, enable/disable                         | `electron-app/src/main/__tests__/shortcuts.test.ts`           |
| **System Tray**                 | 915 lines - menu, status updates                                        | `electron-app/src/main/__tests__/tray.test.ts`                |
| **Protocol Handler**            | 589 lines - deep linking, URL parsing                                   | `electron-app/src/main/__tests__/protocol-handler.test.ts`    |
| **SSE/Streaming**               | Integration tests present                                               | `webui/app/src/state/__tests__/`                              |
| **Draft Autosave**              | Comprehensive tests                                                     | `webui/app/src/state/__tests__/draft-autosave.test.ts`        |
| **Sandbox Core**                | 58 tests (26 inline + 32 integration), feature-gated modules            | `crates/sandbox-core/`                                        |
| **Sandbox Protocol**            | 111 inline tests                                                        | `crates/sandbox-proto/`                                       |

---

### Alpha Quality

| Feature                       | Test Evidence                                   | Recommendation                              |
| ----------------------------- | ----------------------------------------------- | ------------------------------------------- |
| **DeepSeek Adapter**          | 48KB live tests, no mocked unit tests           | Ship with alpha warning                     |
| **Kimi Adapter**              | 48KB live tests, no mocked unit tests           | Ship with alpha warning                     |
| **ChatZAI Adapter**           | 44KB live tests, no mocked unit tests           | Ship with alpha warning                     |
| **Electron E2E Flows**        | 5 Playwright spec files + 6 Rust e2e test dirs  | Acceptable for alpha                        |
| **ah-container-runtime**      | 80 inline tests                                 | Monitor stability                           |
| **ah-output-guard**           | 97 inline tests                                 | Monitor in production                       |
| **ah-proc-contain**           | 91 inline tests - process containment           | Critical path - extra monitoring            |
| **ah-proc-inspect**           | 74 inline tests - process inspection            | Monitor in production                       |
| **ah-remote-build**           | 60 tests (28 inline + 32 integration)           | Monitor stability                           |
| **Command Trace**             | 59 inline tests (server) + 9 e2e test files     | Verify e2e coverage depth                   |
| **Long-Horizon Loop Driver**  | 60 inline tests (loop-driver-poc)               | Experimental architecture - monitor closely |
| **ah-repo**                   | 49 tests (18 inline + 31 integration), 3.9K LOC | Verify coverage depth                       |
| **ah-connectivity**           | 39 tests (16 inline + 23 integration), 1.7K LOC | Verify integration test reliability         |
| **Sandbox Isolation Modules** | cgroups, seccomp, net, devices, fs - mixed      | Critical path - per-module monitoring       |
| **ah-tui-multiplexer**        | Limited dedicated tests                         | Monitor in production                       |
| **mock-agent**                | 74 tests (24 inline + 50 integration)           | Test infrastructure - acceptable            |

---

### Experimental (Feature Flag Required)

| Feature                         | Test Evidence                              | Suggested Flag           |
| ------------------------------- | ------------------------------------------ | ------------------------ |
| **Cloud Provider Integrations** | No dedicated tests visible                 | `ENABLE_CLOUD_PROVIDERS` |
| **Admin/Multi-tenant Portal**   | Only e2e tests, no unit tests              | `ENABLE_ADMIN_PORTAL`    |
| **Fleet Control**               | `ah-fleetctl` - 15 integration tests only  | `ENABLE_FLEET_CTL`       |
| **Credentials Migration**       | e2e tests skip when playwright unavailable | Careful rollout          |
| **Agent Anti-Halting**          | Large spec (93KB), test status unclear     | Feature-gate until audit |
| **Multi-Repository Support**    | Spec exists, coverage unknown              | `ENABLE_MULTI_REPO`      |
| **OpenCode Integration**        | Feature-gated agent backend                | `opencode` Cargo feature |
| **Docs Site**                   | Next.js app, no tests observed             | N/A - non-critical path  |

---

## Summary Metrics

```
┌─────────────────────┬─────────────┬─────────────────────────┐
│ Maturity Level      │ Features    │ % of Codebase (est.)    │
├─────────────────────┼─────────────┼─────────────────────────┤
│ Production Ready    │ 9           │ ~45% (core automation)  │
│ Beta Ready          │ 21          │ ~35% (infra/electron)   │
│ Alpha Quality       │ 16          │ ~12% (adapters/tooling) │
│ Experimental        │ 8           │ ~8% (cloud/remote)      │
└─────────────────────┴─────────────┴─────────────────────────┘
```

---

## Recommendations

### Immediate Actions

1. **Default-on features**: Production Ready and Beta Ready features are the candidates to check first. A bucket measures test volume, not quality: one of these ships without a flag only when named integration tests of its real execution path cover its critical properties
2. **Default-off features**: Alpha + Experimental should be behind feature flags
3. **ah-cli promotion**: Watch for Production Ready promotion - 493+ tests and growing

### Coverage Gaps to Address

1. Add mocked unit tests for DeepSeek/Kimi/ChatZAI adapters to promote them to Beta
2. Add integration test directory for `agentharborfs-core` (currently 130 inline tests, no `tests/` dir)
3. Expand Electron GUI e2e tests (currently only 5 Playwright spec files)
4. Add coverage reporting to CI to track maturity over time
5. Consolidate ACP test coverage across bridge, agents, and rest-server crates
6. Audit remaining ~30+ crates not individually covered in this report
7. Add test coverage for the docs site (`apps/docs.agent-harbor.com`)

### High-Risk Areas

- **Sandbox/isolation crates**: Critical for security; sandbox-core (58 tests) and sandbox-proto (111 tests) are solid but per-module crates (cgroups, seccomp, net, devices, fs) need deeper investment
- **AgentHarborFS**: Core infrastructure with 130 inline tests; add integration test directory and ensure stress tests pass consistently
- **Credentials handling**: Security-sensitive, verify coverage thoroughly
- **agentharborfs-fuse-host**: Only 9 tests for 5.4K LOC - critical FUSE layer needs more coverage

---

## Limitations of This Analysis

This analysis is **not exhaustive**. Known limitations:

1. **Test quality vs quantity**: Line counts and test counts don't capture test quality, edge case coverage, or assertion density
2. **Integration test depth**: Some integration tests may cover multiple features not individually attributed
3. **Dynamic discovery**: New features or tests added after this analysis won't be reflected
4. **Coverage metrics**: No actual code coverage percentages were available - this uses test file presence and `#[test]` annotation counts as a proxy
5. **117 Rust crates**: Not all crates were individually audited for test coverage

### Crates Not Fully Audited

The following areas warrant deeper investigation:

- `ah-workflows` - workflow execution (20 inline tests only, no integration tests)
- `ah-logging` - logging system (16 tests for 1.3K LOC)
- `ah-ssh-bridge` - SSH bridging (19 tests for 902 LOC)
- `ah-command-trace-shim` - command tracing shim (7 tests, no integration dir)
- `agentharborfs-fuse-host` - FUSE host layer (9 tests for 5.4K LOC - high risk)
- `ah-rest-client` - REST client (19 tests for 868 LOC)

### Recommended Follow-up

1. Run `cargo test --workspace -- --list` to get exact test counts per crate
2. Integrate code coverage tools (tarpaulin, llvm-cov) into CI
3. Create a script to auto-generate this report from coverage data
4. Prioritize `agentharborfs-fuse-host` test investment given low test density on critical path
