---
title: Automated Credential Management & Refresh
status: Draft
last_updated: 2026-11-25
---

# Automated Credential Management & Refresh

## Overview

Agent Harbor stores and synchronizes agent credentials through its zero-knowledge vault
([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md)) and local
credential registry ([Credentials-Management.md](Credentials-Management.md)), and pairs them with a
lifecycle subsystem that tracks credential health and expiry across executors, warms remote
sessions by syncing **soft credentials**, and — to the degree the developer authorizes — automates
credential renewal using optional **hard credentials** or interactive escalation.

This document is the root specification for the credential-automation suite and holds its
authoritative requirements (`CRED-AREQ1`–`CRED-AREQ14`), routing to the detail specifications:

- [Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md): minting and capturing soft
  credentials, the registry ⇄ vault bridge, blind-relay synchronization, and the least-privilege
  email magic-link channel.
- [Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md):
  Add-account consent UX, capability descriptors, post-login factor enrollment, and local →
  remote transfer envelopes.
- [Browser-Session-Migration.md](Browser-Session-Migration.md): portable `SessionBundle` capture,
  DBSC detection, vault sealing, and target-profile injection.
- [Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md): nonce-correlated, single-use
  email magic-link and OTP consumption.
- [Credential-Threat-Model.md](Credential-Threat-Model.md): adversary model and required controls
  for soft and hard credentials.
- [CLI/credentials.md](CLI/credentials.md): command-line syntax and flags for `ah credentials`.

## Implementation Status

| Component                                                                | Status | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      |
| ------------------------------------------------------------------------ | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Credential-kind taxonomy, per-executor lineage, profile-safe detector    | ✓      | [`kind.rs`](../crates/ah-credentials/src/kind.rs), [`lineage.rs`](../crates/ah-credentials/src/lineage.rs), [`profile_safe.rs`](../crates/ah-credentials/src/profile_safe.rs)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Soft-credential minting (`claude`, `codex`, `gemini`) and vault bridge   | ✓      | [`mint.rs`](../crates/ah-cli/src/credentials/mint.rs), [`vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Open-server blind relay and `push` / `pull` / `sync` CLI                 | ✓      | [`vault_objects.rs`](../crates/ah-rest-server/src/handlers/vault_objects.rs), [`sync.rs`](../crates/ah-cli/src/credentials/sync.rs)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Portable `SessionBundle` capture, DBSC gate, and profile injection       | ⚠     | [`session.rs`](../crates/browser-credentials-migration/src/session.rs); success path verified in Chromium, verify-failure discard e2e pending (M7)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| Vault-backed 2FA factor store (`Totp`, `SoftTokenCredential`)            | ✓      | [`two_factor.rs`](../crates/ah-credentials/src/two_factor.rs), `ah credentials 2fa`                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Add-account consent UX and per-provider capability descriptors           | ✓      | [`enrollment.rs`](../crates/ah-credentials/src/enrollment.rs), `GET /api/v1/login-capabilities/{provider}` (M16)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| Post-login hard-credential enrollment drivers                            | ☐      | Planned (M17): CDP virtual-authenticator passkey registration, inline TOTP capture, email-channel mint                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     |
| Email magic-link correlation engine and least-privilege Gmail forwarding | ⚠     | Engine in [`email_link.rs`](../crates/ah-credentials/src/email_link.rs) (✓); inbound webhook bridge and Gmail filter automation planned (M23)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| Per-executor refresh urgency, local REST API, WebUI and TUI screens      | ⚠     | [`refresh.rs`](../crates/ah-credentials/src/refresh.rs), [`handlers/credentials.rs`](../crates/ah-rest-server/src/handlers/credentials.rs), `CredentialsManager.tsx`, `ah-tui`. The daemon lists the real registry read-only ([`registry_credentials_provider.rs`](../crates/ah-rest-server/src/registry_credentials_provider.rs), Account-Limits-Dashboard AL7); Refresh-now, Verify, 2FA, browser-session and reset over the real vault are M12's deferred file-vault-backed provider. Since AL7 the reads (`GET`, `HEAD`) of `/api/v1/credentials` are SDS5 data endpoints of the `account-limits` source ([Sensitive-Data-Sources.md](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)); its other methods keep the M12 owner model                |
| Interactive login escalation (`LocalDesktop`, wayvnc → noVNC)            | ⚠     | Substrate and per-request compositor in [`handlers/login.rs`](../crates/ah-rest-server/src/handlers/login.rs) (M18, M19); full non-hermetic e2e pending (M6)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               |
| Vault passphrase: no-echo prompts, `passphrase change`, service stores   | ⚠     | CRED-AREQ11 implemented: every secret prompt goes through [`ah-secret-prompt`](../crates/ah-secret-prompt/src/lib.rs) (VP1). CRED-AREQ12 implemented: `ah credentials passphrase change` ([`passphrase_change.rs`](../crates/ah-cli/src/credentials/passphrase_change.rs)), the staged change, journal and recovery in [`ah-vault`](../crates/ah-vault/src/passphrase_change.rs), the `.enc` re-encryption in [`ah-credentials`](../crates/ah-credentials/src/passphrase_change.rs) (VP2). CRED-AREQ13, [§ The Vault Passphrase on a Device](#the-vault-passphrase-on-a-device): planned in [`milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org`](../milestones/2026-11-25-Vault-Passphrase-Handling.milestones.org) (the proxy's passphrase is infra's, VP4) |
| Muse Code credentials: `add` / `import muse`, sealing, launch projection | ⚠     | CRED-AREQ14: [`muse_login.rs`](../crates/ah-credentials/src/muse_login.rs), [`credentials/muse.rs`](../crates/ah-cli/src/credentials/muse.rs), projection in [`agent/start.rs`](../crates/ah-cli/src/agent/start.rs) (SAC-M15 of [`milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`](../milestones/2026-12-04-Shared-Agent-Configuration.milestones.org)). The Meta-account login keeps one holder until the mint-revocation measurement of [§ Muse Code](#muse-code-an-api-key-and-a-meta-account-login); the operator's own import is outstanding                                                                                                                                                                                                        |

## Authoritative Requirements

Stated and confirmed by the developer on 2026-10-15, except where a requirement gives its own
date: CRED-AREQ11–CRED-AREQ13 record the operator's decisions of 2026-11-25, and CRED-AREQ14 the
operator's decision of 2026-12-11, quoted in each.

### CRED-AREQ1: Fleet-wide visibility of credentials, sessions, and factors

The developer can inspect every agent credential, browser session, and enrolled 2FA factor in one
place (WebUI and TUI), with per-executor health, expiry, last-refresh provenance, and actionable
urgency state, without any secret value ever being rendered or transmitted in plaintext.
Rationale: multi-executor fleets fail silently when token expiry or lineage invalidation is hidden
per host. Observed: WebUI and TUI credentials views render per-executor status matrices and pass
the never-render-secret invariant tests.

### CRED-AREQ2: Warm sessions via synced soft credentials

Soft credentials that are portable across machines — long-lived issued tokens
(`CredentialKind::LongLivedIssuedToken`), static API keys (`CredentialKind::StaticKey`), and
non-device-bound browser sessions (`CredentialKind::BrowserSession` packaged as a `Migratable`
`SessionBundle`) — sync through the zero-knowledge vault so that CLI agents and web/browser chat
sessions on remote executors start immediately using the already-authenticated session or token,
without running a fresh login ceremony at session start. Rationale: per-session login ceremonies
add startup latency and trigger provider anti-bot and new-device step-up challenges. Observed: a
soft credential minted or captured on executor A and synced to executor B launches an
authenticated session on B with zero login-flow round trips.

### CRED-AREQ3: First-class soft-credential-only posture with manual refresh

A developer who chooses never to entrust hard credentials (TOTP seeds, passkeys, email magic-link
channels) to Agent Harbor (`LoginAutonomy::HumanAlways`, `enroll: []`) can still mint or capture
soft credentials, sync them across their fleet (including explicit single-consumer handoff of
`CredentialKind::RotatingToken` credentials: handed over to the remote LLM proxy host by
`--include-rotating`, never sealed for every device, Remote-LLM-Proxy Q59), see proactive expiry
warnings, and manually refresh and re-sync them when they expire. Rationale: hard credentials
elevate vault compromise from bounded inference abuse to account takeover
([Credential-Threat-Model.md](Credential-Threat-Model.md)), so declining hard-credential storage
must remain a complete, ergonomic operating mode. Observed: an account connected with
`purpose: SessionOnly` / `autonomy: HumanAlways` captures and syncs its soft credential, tracks
expiry urgency, and completes manual re-authentication and re-sync without enrolling any 2FA
factor.

### CRED-AREQ4: Optional unattended renewal via enrolled hard credentials

When the developer explicitly grants unattended re-authentication for an account
(`LoginAutonomy::StoredFactors` or `PlusSms`), Agent Harbor uses the enrolled hard credential
(TOTP seed, AH-managed soft-passkey, or least-privilege email magic-link channel) to re-run the
provider login flow and mint or capture a fresh soft credential before or upon expiry without
human intervention. Rationale: unattended overnight and scheduled runs require automatic recovery
when soft sessions or tokens expire. Observed: against the hermetic mock provider (and gated live
providers), an expired credential with an enrolled factor recovers to healthy unattended.

### CRED-AREQ5: Login-flow coverage and navigation-chrome escalation

When a login or renewal requires human interaction (by policy under `HumanAlways`, for
device-bound sessions such as Google DBSC, or on an unhandled step-up challenge), Agent Harbor
raises a durable `LoginRequest`, surfaces a real browser with navigation chrome (`LocalDesktop` or
request-scoped `RemoteView` over wayvnc → noVNC, never a chromeless CDP screencast for login), and
resumes the parked caller once the developer completes sign-in. Rationale: OAuth provider
selection, password-recovery navigation, and origin verification require native or synthetic
browser navigation controls. Observed: `test_login_escalation_rejects_screencast_surface` and
request-scoped RemoteView provisioning.

### CRED-AREQ6: Multi-executor lineage and device-binding safety

Agent Harbor never silently invalidates a credential by concurrently applying a single-executor
rotating OAuth lineage (`CredentialKind::RotatingToken`) across multiple active executors, and
never migrates a device-bound browser session (`Migratability::DeviceBound`, e.g. DBSC). Rotating
tokens are executor-scoped: they are never sealed for every device of a vault, and move between
devices only as a handover to the single custodian, the remote LLM proxy host (Remote-LLM-Proxy
Q50, Q59); device-bound sessions are
structurally refused at export/migration and routed to on-target authentication. Rationale:
refresh-token rotation with reuse detection (RFC 9700) revokes the token family on concurrent
refresh, and DBSC cookies cannot authenticate on another device's TPM. Observed:
`test_device_bound_session_flagged_non_migratable` and vault-bridge single-holder gating for rotating
credentials.

### CRED-AREQ7: Provable correctness across hermetic CI, cached-soft/hard live CI, and interactive `ah ask` verification

Every automated login, factor enrollment, session migration, and sync flow is verified across three
layers: (1) deterministic hermetic mock-provider tests (`ah-cred-test-server`) persisted as default
CI hard gates; (2) secret-gated live CI (`AH_LIVE_CRED_TESTS=1`) split into a **cached
soft-credential & cross-host propagation gate** (Tier 2a, which syncs cached `SessionBundle`s and
CLI tokens between CI hosts/executors without exposing account-takeover hard credentials and
verifies them with `ah ask` / authenticated probes) and a **hard-credential unattended recovery
gate** (Tier 2b, wrapped in `ah_cred_test_server::quarantine`); and (3) interactive end-to-end
verification against real operator accounts captured into the local workstation vault, synced to a
self-hosted OSS server, and exercised via `ah ask` (both `--service` browser chat and
`--only-agents` CLI tokens). Rationale: cached soft credentials in CI test the real cross-host vault
sync and `SessionBundle` injection paths while minimizing hard-credential blast radius and provider
anti-bot rate limits, while interactive `ah ask` runs prove real-world usability across the
operator's fleet. Observed: hermetic test suites pass offline; gated live suite separates
`soft_secret_refs` from `hard_secret_refs` and self-skips without secrets; interactive `ah ask`
acceptance validates both local and synced remote credentials.

### CRED-AREQ8: Scope boundaries (non-goals)

Non-goal: this subsystem does not redefine core vault cryptography, device enrollment, or team key
wrapping ([Platform-Login-and-Credential-Sync.md](Platform-Login-and-Credential-Sync.md)), the
developer's own Agent Harbor platform login and 2FA, or kiosk confinement of credential-bearing
browsers ([Restricted-Sessions-and-Credential-Isolation.md](Restricted-Sessions-and-Credential-Isolation.md)).
Rationale: keeps third-party provider credential lifecycle orthogonal to platform authentication
and sandbox confinement. Observed: module and spec boundaries delegate those concerns to their
owning specifications.

### CRED-AREQ9: Multi-profile personal browser import and batch account automation

Agent Harbor discovers all personal browser profiles on the developer's workstation (resolving human
profile names, signed-in emails, active LLM provider sessions, and co-located web-mail sessions),
maps selected profiles 1:1 to distinct Credential Registry accounts and AH browser profiles (sealing
decrypted, portable `SessionBundle`s into the vault without clobbering a single `default` profile),
and supports batch automation across multiple profiles to mint CLI tokens (`claude setup-token`,
`codex login`) and configure sender-scoped email magic-link forwarding (via shipped deterministic
playbooks for major email providers and interactive agent-driven `ah browser` / `ah desktop`
automation for any other provider). Rationale: power users commonly manage many Claude Code and
Codex subscriptions by isolating each account in its own browser profile alongside its web-mail;
automating import, token minting, and forwarding setup eliminates repetitive per-account manual work.
Observed: multi-profile browser discovery enumerates named profiles with active provider and web-mail
sessions; batch import creates distinct accounts and vault-sealed `SessionBundle`s; automated
token-mint and email-forwarding playbooks complete against hermetic multi-profile and web-mail
fixtures.

### CRED-AREQ10: Test/automation isolation from the real on-device credential store

A process identifiable as a test run or automated harness — not an interactive human invocation —
MUST be refused, loudly and before any file is written, if resolving the credential-storage
directory would fall through to the OS-default on-device location (`~/.config/agent-harbor/credentials`
on Linux, `~/Library/Application Support/agent-harbor/credentials` on macOS, and the Windows
equivalent; see [Credentials-Management.md § Storage Structure](Credentials-Management.md#storage-structure)
for the exact paths this requirement must match), unless an explicit, narrow allowlist override is
set. The refusal applies to the one path this falls through with **nothing at all** redirecting
it — no `credentials.storage-path`, no `AH_HOME`, no resolved base configuration directory — because
that is the one shape every caller, isolated test or not, can unambiguously be distinguished by: a
caller that supplied any of those, even one whose supplied value happens to coincide with the
OS-default path, made a deliberate resolution decision this requirement does not second-guess.

"Identifiable as a test/automation harness" is read from the same environment markers the rest of
the codebase already uses for this class of guard (`ah_domain_types::test_harness::under_test_harness`,
landed for the ZFS host-dataset leak this requirement's failure is the credentials-store analogue of
— milestone HSL1, `specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Tests never reach a real
dataset"): cargo-nextest's own `NEXTEST` variable, set in every test process and inherited by any
`ah` subprocess it drives, or the explicit `AH_TEST_HARNESS` marker `scripts/run-test-suite.sh` and
non-Rust harnesses export. Dev mode (`AH_DEV_MODE=1`, which the test entry points select and a
developer may set by hand; the dev shell no longer sets it) is deliberately
**not** one of these markers — dev mode and "running under an automated harness" are orthogonal
facts (one names a build/runtime posture, the other names who is driving the process), and
conflating them would fire this guard on every interactive `ah` invocation a developer runs in dev mode.

The override is a dedicated environment variable that only takes effect when set to one exact
sentinel value — not merely present, and not a generic truthy spelling such as `"1"` or `"true"` —
so that no test's ambient environment can satisfy it by accident, mirroring the exact-value /
prefix check `ah_mux::tmux::resolve_tmux_socket`'s own `TMUX_TEST_SOCKET` guard already uses for the
same reason (a harness-leaked, truthy-looking variable must not silently disarm a safety check).

Rationale: an automated process (most likely a test harness or an `ah review`-style CI invocation)
that drove `ah` as a subprocess, or otherwise constructed its credentials configuration directly,
without redirecting `HOME`/`AH_HOME`/the credential-storage path away from the real default wrote
six placeholder, stub-sized accounts across two fleet devices' real, on-device credential stores —
several created within a fraction of a second of each other, none pushed to the shared vault, none
used by any real session, and none mentioned in either device's shell history or `ah` logs, which
is itself evidence of a non-interactive write rather than a forgotten manual command. This is the
credentials-store
counterpart of the convention this workspace's shared agent instructions already state for
third-party agent homes (never touch a real `~/.codex`, `~/.claude`, `~/.grok` or `~/.gemini`;
real-agent invocations get a temp `HOME` and a cleared environment) — except here it was Agent
Harbor's own credential store that leaked, not a third-party agent's.

The fix is **structural, not a convention a future test can forget to follow**, at two layers:

1. `ah_credentials::CredentialsConfig::storage_dir()` itself refuses its OS-default fallback under a
   detected test/automation context — the branch reached when nothing at all (no `storage_path`, no
   `AH_HOME`, no `base_config_dir`) was supplied. This covers every caller shaped like that,
   independent of which one reaches it: today, three non-CLI call sites that construct
   `CredentialsConfig::default()` directly (the daemon's background vault-sync startup, `ah session
cost`'s account-quota lookup, and `ah extensions options --resolve`'s vault open).
2. `ah-cli`'s `credentials_config_for` — the one function every real `ah credentials`/`ah accounts`
   invocation resolves its `CredentialsConfig` through — carries the same refusal at its own
   resolution point, because it always supplies a `base_config_dir` (derived from config-core's
   resolved user config path) and so never reaches `storage_dir()`'s guarded branch at all: it lands
   one priority level higher. The condition is the CLI-shaped equivalent of "nothing redirected it":
   no `credentials.storage-path`, no `AH_HOME`, and config-core's own resolution reason for the user
   config path is `PlatformDefault` (neither `AH_USER_CONFIG_LOCATION` nor the system config's
   `user-config-location` key chose it). This is the layer the real incident's trigger path — `ah
credentials add`/`ah credentials import` run as a subprocess — actually goes through.

Both refusals fail the call outright (an error) rather than silently substituting an isolated
directory, because a silent substitution would behave correctly for the one invocation that tripped
it while hiding the fact that nothing redirected it in the first place — masking exactly the defect
class this requirement exists to surface to whoever wrote the harness.

**Residual scope**: a handful of other `ah-cli`/`ah-rest-server` call sites resolve their own
`CredentialsConfig` independently of `credentials_config_for` — `ah login`'s `credentials_dir`
helper, `ah review`'s LLM-policy resolution, `ah agent start`'s policy resolution, the chat-history
bundle command, `ah health`'s credentials check, and the REST server's OS-switch handler among them
— and are not covered by either layer yet. Each constructs `CredentialsConfig` via its own
`ah_core::ah_base_config_dir()`/`config::base_config_dir()` call, the same shape
`credentials_config_for` has now had hardened; applying the same check at each of those call sites,
or centralizing it once inside `config::base_config_dir()` itself, is left for a follow-up (tracked
in the CSTI1 milestone's Outstanding Tasks) rather than attempted here, since none of them is the
confirmed incident vector.

Observed: a process bearing `NEXTEST=1` or `AH_TEST_HARNESS=1`, with nothing set to redirect the
credential-storage path, is refused before any file is written when it resolves the storage
directory **and** when it runs `ah credentials add`/`ah credentials import` as a real subprocess
against an ordinary-looking, unredirected `HOME` (reproduced empirically: the unpatched
`storage_dir()`-only guard let such an invocation proceed all the way to launching the provider login
flow and creating `$HOME/.config/agent-harbor/credentials/temp/`, exactly the incident's shape; the
`credentials_config_for`-level refusal above closes that); an interactive invocation in dev mode
(`AH_DEV_MODE=1`, no test-harness marker) is not refused; and the invocation is not refused once the
narrow override is set to its exact sentinel value, but remains refused when the override variable is
set to some other, accidentally-plausible value.

### CRED-AREQ11: A secret typed at a prompt never appears on the terminal

Stated by the operator on 2026-11-25, after the vault passphrase they typed at `ah credentials
mint` was shown in clear: "when agent harbor or the script that you called asked me for the vault
credentials, my password was echoed back in the terminal. This should be fixed."

When `ah` prompts on a terminal for a passphrase, password, key, token or any other secret (the
vault passphrase, a new passphrase and its confirmation, the passphrase of an encrypted account, a
service secret, an API key, a TOTP seed), the characters typed are not displayed, and the
terminal's echo is the same after the prompt as before it, whether the answer was entered, ended
with end-of-input or interrupted with Ctrl-C. The prompt text goes to stderr, and the answer is
never written to stdout or stderr. When stdin is not a terminal, the answer is read from it as
one line with its line terminator removed (a secret that is a document, such as a pasted
credential JSON, to end-of-input), so piped and scripted use keeps working. Rationale: a
passphrase shown in clear reaches anyone who sees the screen, its scrollback, a shared tmux pane or
a session recording. Observed: a PTY test types a secret at each
such prompt; the terminal output does not contain it, the command succeeds, and echo is on again
after the prompt, also after Ctrl-C; the same command with the secret piped on stdin succeeds.
Detail: [§ The Vault Passphrase on a Device](#the-vault-passphrase-on-a-device),
[CLI/credentials.md § Secret prompts](CLI/credentials.md#secret-prompts).

### CRED-AREQ12: The operator can change the vault passphrase of a device

Stated by the operator on 2026-11-25: "Is there a command for changing the vault credentials? I'd
like to change them to something I remember." No command did; the operator chose to have one
specified and built.

One command changes the passphrase that protects a device's copy of the vault, on the credential
store `ah` resolves (the default store, or the one `AH_HOME` names), from its current passphrase to
a new one the operator chooses. Afterwards the new passphrase opens everything on that store the
old one opened (the vault, and through it every sealed object; the passphrase-encrypted 2FA
factors; the passphrase-encrypted registry credentials), the old one opens none of it, and nothing
else changes: the vault's identity, its sealed objects, its other unlock methods, the server's
copy and the other devices are as they were. The new passphrase is never taken from a
command-line argument: on a terminal it is typed twice without echo, and for unattended use it is
read from a file or from stdin. The change takes effect entirely or not at all: a wrong current
passphrase, a mismatched confirmation, an empty new passphrase, or any failure or interruption
before the change completes leaves the store opening with the old passphrase only, as before. The
change is this device's alone: every other device of the vault, and any copy of this store's
wrapped vault key on another host, keeps its own passphrase until it is changed there, and keeps
working with it. Rationale: the operator should be able to replace a generated passphrase with
one they remember without re-enrolling the device or touching the vault's contents. Observed: on a
temporary store named by `AH_HOME`, after the change the new passphrase unlocks the vault and opens
a sealed object and an enrolled factor while the old one is refused, and `ed25519_public` and the
sealed objects are unchanged; a wrong current passphrase, a mismatched confirmation, an empty new
passphrase and a failure or a kill injected before the change completes each leave the store's
wrapped items byte for byte as they were and the old passphrase working. Detail:
[§ Changing the passphrase](#changing-the-passphrase),
[CLI/credentials.md § ah credentials passphrase change](CLI/credentials.md#ah-credentials-passphrase-change).

### CRED-AREQ13: A store run by a service account seals without a prompt

Stated by the operator on 2026-11-25, about the remote LLM proxy's credential store: "If they
are used automatically when consuming the accounts, I think they should be also used when storing
them." The operator chose that the proxy's deployment hands its store a passphrase of its own.

A credential store that belongs to a service account and not to the operator, such as the remote
LLM proxy's store (its own system user, its own `AH_HOME`), can be given its vault passphrase by
its deployment as a file, named by `AH_VAULT_PASSPHRASE_FILE`, so that `mint`, `add`, `import`,
`push` and `sync` run against that store unlock the vault and seal (and `push` uploads) without
asking anyone for a passphrase, on a terminal or not. That passphrase protects that store only; it
is not the operator's. The operator's own passphrase file at the default location
(`~/.local/share/agent-harbor/vault-passphrase`) is used only for the store at the default
location: it is never read when `AH_HOME` names the store. Rationale: the operator should not have
to type a passphrase to add an account to the proxy, and a passphrase kept for one store is never
offered to another. Observed: with `AH_HOME` naming a temporary store and
`AH_VAULT_PASSPHRASE_FILE` naming a file with its passphrase, `mint --from-stdin`, `add`, `import`
and `push` seal (and `push` uploads) with stdin not a terminal and no prompt on stderr; with
`AH_HOME` set, no other passphrase source and a default file under `HOME` that holds the store's
passphrase, the vault stays locked and `mint --from-stdin` reports that nothing was sealed. Detail:
[§ Stores run by a service account](#stores-run-by-a-service-account),
[Remote-LLM-Proxy-Held-Login-Custody.md § The proxy host's vault device](Remote-LLM-Proxy-Held-Login-Custody.md#the-proxy-hosts-vault-device).

### CRED-AREQ14: A Muse login imported once starts Muse on every host

Stated by the operator on 2026-12-11, when asked whether a Muse Code run could use their Muse
login: "Aren't my muse credentials already imported in the agent harbor vault? Someone should
work towards importing them properly, so I can start muse on every host". They were not: `ah
credentials` had no Muse provider
(`issues/2026-10-17-ah-credentials-has-no-provider-for-muse-code.org`).

A Muse Code credential that the operator imports or adds once, on one host, lets `ah muse` start
logged in on every fleet host. The credential is never printed, and it is stored nowhere but the
account registry, the vault and the launch home of the session. The operator's own Muse login is
an import source only: the import reads its file and changes nothing in it, and no launch reads,
copies or refreshes it. Muse holds one of two credentials
([§ Muse Code: an API key and a Meta-account login](#muse-code-an-api-key-and-a-meta-account-login)):

- a **Meta API key** is a static key: it is sealed for every device of the vault, so `ah muse`
  starts with it on every host that pulled the vault;
- a **Meta-account login** has a **single holder** until it is measured that a key mint on one
  host does not revoke the key another host minted. Until then it stays on the device that
  imported it. No handover moves it to another host that launches Muse: the existing handover
  moves a login only to the remote LLM proxy host, which does not serve Muse. When the
  measurement shows no revocation, the login becomes reusable: one row of the provider table
  (`RefreshTokenSemantics::of`) and the section below change, and the login is synced to every
  device like the key.

Rationale: the operator should not have to sign in to Muse on every host, and a login that two
hosts share must not log either of them out. Observed: a synthetic Muse `auth.json` in a
temporary `HOME` is imported, sealed and listed under Muse Accounts, and its file is unchanged; a
Meta API key read from stdin is sealed and pushed; a second device that pulled it projects it
into `ah muse`'s launch home, where the installed `muse` reports it logged in
(`muse usage --json`, offline); an imported Meta-account login is projected on its device and
reported logged in against a local stand-in for Meta's key mint, while a second device's pull does
not receive it. The login half of "every host" waits on the measurement above; until then it is
met with an API key.

## The Soft and Hard Credential Model

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ4, CRED-AREQ6, CRED-AREQ9.

Agent Harbor separates credentials into **two functional tiers** with distinct roles in session
startup, fleet synchronization, and security posture:

1. **Serving layer — Soft credentials (`LongLivedIssuedToken`, `StaticKey`, portable
   `BrowserSession` / `SessionBundle`, and `RotatingToken`).**
   Soft credentials are the artifacts produced _by_ a login that agents and browser sessions
   actually consume at runtime:
   - **Immediate warm start:** Syncing soft credentials to remote executors means CLI coding
     agents and web/browser chat sessions start immediately with an already-valid token or
     pre-authenticated browser profile (`SessionBundle`), avoiding cold-start login latency and
     repeated login ceremonies that trigger provider anti-bot heuristics.
   - **Sufficient on their own (`HumanAlways` posture):** Because soft credentials grant only
     session/inference access until expiry (whereas hard credentials can establish new logins and
     risk account takeover; see [Credential-Threat-Model.md](Credential-Threat-Model.md)),
     developers may operate exclusively with synced soft credentials — minting or capturing them
     locally, syncing them to their servers, and manually refreshing them when Agent Harbor flags
     impending expiry.
2. **Renewal layer — Hard credentials (TOTP seeds, AH-managed soft-passkeys, scoped email
   magic-link channels).**
   Hard credentials are **strictly optional** (`LoginAutonomy::StoredFactors`). They are never
   consumed directly by an inference request or chat turn; instead, when a soft credential expires
   or a token lineage breaks, the refresh orchestrator uses the enrolled hard credential in the
   background to drive a fresh provider login and mint or capture a replacement soft credential
   unattended.

## Credential Kinds and Multi-Executor Sync Strategy

Serves: CRED-AREQ2, CRED-AREQ3, CRED-AREQ6.

Whether a credential is synced across executors by default, synced on explicit handoff, or refused
depends on its `CredentialKind` and portability:

| Credential / Factor Kind                             | Tier | Examples                                                                                                                                           | Multi-executor & sync strategy                                                                                                                                                                                                                          |
| ---------------------------------------------------- | ---- | -------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **`StaticKey` & `LongLivedIssuedToken`**             | Soft | `XAI_API_KEY`, Claude `setup-token` (~1yr), `CURSOR_API_KEY`, PATs, Google OAuth logins (agy, Gemini CLI), Muse's Meta API key                     | **Shareable (synced by default)** — one vault object synced fleet-wide; warms every executor immediately with no per-executor lineage hazard.                                                                                                           |
| **Portable `BrowserSession` (`SessionBundle`)**      | Soft | Non-DBSC web sessions (ChatGPT, Claude web, Cursor, Grok)                                                                                          | **Shareable when `Migratable` (synced by default)** — cleartext cookies + `localStorage` + `IndexedDB` + `Fingerprint` sealed in the vault and injected on target executors ([Browser-Session-Migration.md](Browser-Session-Migration.md)).             |
| **Device-bound `BrowserSession` (`DeviceBound`)**    | Soft | Google / Gemini DBSC-bound sessions                                                                                                                | **Never synced (structurally refused)** — hardware-bound to the source TPM; `plan_migration` and export refuse transfer with a recorded `DroppedItem` and route the target executor to direct authentication.                                           |
| **`RotatingToken` (OAuth refresh-token lineage)**    | Soft | Consumer Codex `auth.json`, Claude Code `claudeAiOauth` login, `grok login`, Muse's Meta-account login (single holder until measured, CRED-AREQ14) | **Per-executor lineage; handover to the LLM proxy host only (`--include-rotating`)** — never used concurrently on two executors (RFC 9700 reuse detection) and never sealed for every device, whether minted, added or imported (Remote-LLM-Proxy Q59). |
| **Hard factors (`Totp`, `Passkey`, `EmailChannel`)** | Hard | TOTP seed, `SoftTokenCredential`, `InboundAddress` channel                                                                                         | **Shareable when enrolled (synced by default)** — sealed under `SecretTier::TwoFactor` / channel store so any authorized executor can re-authenticate unattended when a soft credential expires.                                                        |

**Subscription-backed long-lived issued tokens (`LongLivedIssuedToken`) are the preferred soft
credential wherever a provider offers one.** For a Claude subscription account
(Pro/Max/Team/Enterprise), Agent Harbor drives `claude setup-token` once to mint a ~1-year
`CLAUDE_CODE_OAUTH_TOKEN`, seals it as a shared `LongLivedIssuedToken`, and syncs it fleet-wide
(unsetting any conflicting `ANTHROPIC_API_KEY` at launch projection). Equivalent long-lived
subscription tokens — GitHub Copilot fine-grained PAT (`Copilot Requests`), Cursor
`CURSOR_API_KEY`, Warp/Kiro/Amp/ClinePass/Augment tokens, and Codex Business/Enterprise
`CODEX_ACCESS_TOKEN` (catalogued in [Agent-Subscription-Auth.md](Agent-Subscription-Auth.md)) —
follow the same fleet-shareable path.

**A refresh token alone does not make a login rotating.** Whether a provider's refresh grant
rotates the refresh token is a documented property of the provider, recorded in one table
(`RefreshTokenSemantics::of` in `crates/ah-credentials/src/kind.rs`) that classification and
`ah credentials push` both consult:

- **Google (agy/Antigravity, Gemini CLI) — reusable.** Google OAuth refresh tokens do not rotate:
  a refresh returns a new access token and no new `refresh_token`, and the refresh token stays
  valid until it is revoked, unused for six months, invalidated by a password change (Gmail
  scopes), pushed out by the per-client token limit, or issued as time-limited access (including
  apps in testing mode) ([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)).
  Several executors can therefore refresh with the same login, and operators observe agy logins
  staying valid for long periods across use. Such a login is a shareable soft credential, not a
  `RotatingToken`. The device binding Google applies (DBSC) binds _browser cookie sessions_, not
  OAuth tokens, so it does not stop the token from syncing; the first sign-in is still a headed
  login ([Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) D2).
- **Anthropic (Claude Code subscription OAuth) — rotating.** Claude Code's refresh at its OAuth
  token endpoint returns a new `refresh_token`, which Claude Code stores in place of the old one
  (it keeps the old one only when the response omits it), and a refresh invalidates every other
  holder of the previous token: an agent refreshing a copy of the developer's login logs the
  developer out ([Credentials-Management.md](Credentials-Management.md) §"Claude Code: an
  independent setup token, never the interactive OAuth credential"). The interactive
  `claudeAiOauth` login therefore stays a `RotatingToken`; the minted `setup-token` has no refresh
  token and is a `LongLivedIssuedToken`.
- **OpenAI (Codex ChatGPT login) — rotating** with reuse detection, proven from source; **xAI
  (`grok login`), goose, Cline and every other provider — rotating** (documented, or not ruled
  out) ([Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) D1). A provider
  absent from the table is treated as rotating.
- **Meta (Muse Code's Meta-account login) — single holder until measured** (CRED-AREQ14).
  Muse never presents the refresh token, so no refresh lineage diverges, but each holder mints a
  key of its own from the shared access token, and whether a mint revokes the other holders' keys
  is not measured. A Meta API key has no refresh token and is a static key. See
  [§ Muse Code: an API key and a Meta-account login](#muse-code-an-api-key-and-a-meta-account-login).

**For providers with rotating OAuth tokens (`RotatingToken`, e.g., consumer Codex, Claude Code's
interactive login or `grok login`):**

- If two executors run the same account concurrently, each executor maintains its own
  per-`(agent, account, executor)` lineage.
- A rotating login minted or added on a vault-enrolled device stays on that device: it is never
  sealed for every device (Remote-LLM-Proxy Q59; before Q59 `mint` and `add` sealed it and the
  next `push` gave every device a copy). An executor that needs the login signs in there (its
  own lineage), or the login is handed over to the remote LLM proxy host: `--include-rotating`
  on `ah credentials push` / `sync` hands it over and refuses it where there is no such host
  (Remote-LLM-Proxy Q50).
- ✓ **Held by a remote LLM proxy (single holder).** A Codex ChatGPT or `grok login` login can
  instead be taken into custody by the remote LLM proxy host (`ah credentials add` or `import` on
  the proxy's credential store, or `push` from a device and `pull` on that host): that host's
  credential store becomes the only holder, the proxy refreshes the login itself (serialized, with
  a write-ahead journal) and injects it for every device, and devices hold only a placeholder.
  Every other copy is retired, `push` never uploads a held login (its vault object becomes a
  secret-free tombstone), and the Agent Harbor server records the holder in the proxy's
  registration. For a held login the proxy host is the one executor of the lineage, so this
  satisfies CRED-AREQ6 across the fleet rather than per executor
  ([Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md)).

### Muse Code: an API key and a Meta-account login

Serves: CRED-AREQ14, CRED-AREQ6.

Measured against Muse Code 1.4.15 on 2026-12-11, in session-private homes with dummy values and
no network (`unshare -rn`), with local stand-ins for Meta's endpoints
([3rd-Party-Agents/Muse.md § Credentials](3rd-Party-Agents/Muse.md#credentials) has the
evidence). Muse's file credential backend (`TBH_CREDENTIAL_BACKEND=file`) keeps one document,
`${XDG_CONFIG_HOME:-$HOME/.config}/muse/auth.json`, mode `0600`:
`{"schema_version": 1, "providers": {"meta": <entry>}}`. The entry is one of two credentials:

| Credential         | Entry                                                                                                                                                   | Kind                                    | Sync                                                                                   |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------- | -------------------------------------------------------------------------------------- |
| Meta API key       | `{"api_key": …}` (`muse auth set --api-key-stdin`)                                                                                                      | `StaticKey`                             | Sealed for every device; reusable                                                      |
| Meta-account login | `{"mechanism": "oauth", "obtained_via": …, "access_token", "refresh_token", "expires_at", "api_key" (minted), "api_base_url", "user_*", "subs_active"}` | `RotatingToken` (single holder) for now | Stays on the device that imported it; never sealed for every device, never handed over |

How the login works, and why it has one holder for now:

- `muse login` is an OIDC device grant (`/oidc/device/authorization`, `/oidc/device/token`, base
  `TBH_AUTH_BASE_URL`), followed by a **key mint**: `POST <mint>/muse-code/key` with
  `Authorization: Bearer <access_token>` (base `TBH_MINT_BASE_URL`, default
  `https://api.meta.ai`). Muse stores the minted `api_key` and `api_base_url` in the entry and
  calls the models with that key.
- Muse 1.4.15 **never presents the refresh token**: with the access token's `expires_at` long
  past it goes straight to the mint with the old access token, and when the mint answers 401 it
  asks for a new login. Copying the login therefore creates no diverging refresh lineage on
  Muse's side.
- Each holder mints **its own key** from the shared access token. Whether a mint on host B
  revokes the key host A minted (one key per account), and how long the access token and a
  minted key live, are **not measured**: that needs a real login.
- Muse recognises a login only with both `mechanism: "oauth"` and `obtained_via`; a refresh
  token is optional. Agent Harbor classifies the entry by that shape, not by the refresh token:
  a login without one is still a login.

**The measurement that flips the login to reusable.** With the operator's login imported on host
A (`ah credentials import muse`), and `ah muse` started there once (it mints A's key), sign in
on host B with a second login of the same Meta account (`muse login` in a session-private home
with `TBH_CREDENTIAL_BACKEND=file`), which mints B's key; then on A run `muse usage --json` in
the launch home (or start `ah muse` and send one turn). If A still answers logged in (`reason`
not `credential_rejected`, no "your saved login is no longer valid"), a mint does not revoke
other holders' keys: Meta moves to the reusable arm of `RefreshTokenSemantics::of`, this
section's table row changes to "Sealed for every device; reusable", and the login is synced to
every device. If A is logged out, the login keeps one holder, and "every host" is reached with a
Meta API key, or with a login on each host.

**Projection.** `ah muse` and `ah agent start --agent muse` write the stored entry into the launch
home as Muse's own document, `<launch home>/.config/muse/auth.json`, mode `0600`, and launch Muse
with `TBH_CREDENTIAL_BACKEND=file` and `XDG_CONFIG_HOME=<launch home>/.config`; an inherited
`META_API_KEY`, which Muse prefers to any stored credential, is blanked (Muse treats an empty one
as unset) unless the launch itself configures a key. Both credentials use the file, so the key
never enters the environment Muse's tools inherit (Muse.md Q12). After a mint Muse rewrites the
file; the next projection re-imports the rewritten login into the account by the managed-home
freshness rules ([Credentials-Management.md](Credentials-Management.md) § AH-Managed Agent
Homes), so the minted key is kept. A launch never reads the operator's own Muse login.

**Import.** `ah credentials import muse` reads the file backend's `auth.json`, or the file
`--secret-file` names, refuses any `schema_version` but 1 and any entry of another shape, and
never writes the source. Muse's Keychain item (macOS default) and Secret Service item (Linux
without the file backend) are not read: their names are unknown (Muse.md Q5). The refusal names
the command that signs in once more into a file of its own and imports it
([Credentials-Management.md](Credentials-Management.md) § `ah credentials import`).
`ah credentials mint --provider muse` is refused with the same pointers.

## Per-Executor Lineage and the Profile Model

Serves: CRED-AREQ6.

> ☐ **Proposed** (2026-10-26,
> [Vault-Account-Credentials.md](Vault-Account-Credentials.md), VAR-AREQ2):
> each per-executor lineage becomes a **credential** recorded in the vault
> under its account, with its holder, so every device lists the account once
> with all its lineages. A device that needs a lineage of an account mints
> one by sign-in, the device-code flow, or an unattended login when the
> account's autonomy level allows it
> ([Q85](Vault-Account-Credentials-Operations.md#minting-a-credential-in-an-existing-account-q85));
> a lineage is never copied.

`Credentials-Management.md §"AH-Managed Agent Homes and Subscription Token Refresh"` maintains a
persistent per-`(agent)` home so the agent's own rotation carries forward on **one** machine. This
subsystem extends that home to **per-`(agent, account, executor)`** — each executor owns its own
lineage and never consumes another active executor's rotating token.

- **Why AH owns a profile dir at all.** To pre-accept the agent's onboarding screens and apply
  AH-relevant settings while keeping the developer's real HOME out of the write path. The cost is
  losing the agent's existing memory/config; a distinct **reuse-user-home** option trades isolation
  for that access (source-only imports from real HOME already exist).
- **Profile-safe detector.** A preflight that inspects a home (managed or reused) and verifies the
  agent's onboarding/consent state is satisfied (first-run screens, telemetry/trust-folder prompts,
  config shape), repairing it or failing with a clear error rather than a mysterious mid-session
  hang.
- **VMs / devcontainers.** A guest is a machine. **Durable executors** get their own
  login/enrollment. **Ephemeral guests** do not receive a live rotating token concurrently with the
  host — they either use a shareable soft credential, proxy provider egress back to a holder that
  owns the lineage, or re-run the login flow. `--use-persistent-memory` (default on) seeds a guest
  home with the lineage's credential + agent memory.
- **Team memory (admin-managed, out-of-repo).** The _memory/config_ analogue of the vault's team
  sharing: an admin curates a memory/config set (org skills, MCP config, house style) that
  propagates into AH local profiles across the fleet. Repo-stored memory (CLAUDE.md/AGENTS.md)
  stays the recommended default for team benefit; team memory covers what should not live in the
  repo but should still reach every executor.

## Unattended Authentication: Factors and the Autonomy Dial

Serves: CRED-AREQ3, CRED-AREQ4.

"How durable / how unattended" is a **policy the developer (or org) sets**, per account or
fleet-wide — a trade of convenience for granted trust:

| Autonomy level               | AH may satisfy unattended                                               | Durability                                       |
| ---------------------------- | ----------------------------------------------------------------------- | ------------------------------------------------ |
| Human-always (`HumanAlways`) | nothing — use synced soft credentials until expiry, then `LoginRequest` | soft credential TTL (manual refresh on expiry)   |
| Stored factors               | TOTP seed, WebAuthn soft-passkey                                        | high (unattended re-mint / re-login)             |
| + Email link                 | email OTP / magic-link (scoped forwarding)                              | very high (unattended passwordless / magic-link) |
| + SMS (AH-controlled number) | SMS OTP                                                                 | highest                                          |

The authenticator set (`ah-authenticator`) connects to the login driver as follows:

- `AuthenticatorRegistry` in the login driver: on a detected 2FA challenge, builds a
  `FactorChallenge`, routes it through the registry, and returns the response.
- **Vault-backed factor store** (`VaultTwoFactorStore`): stores TOTP seeds and soft-passkeys as
  vault objects under `SecretTier::TwoFactor`, synced so an account enrolled once refreshes
  unattended on any authorized executor; decryption audits are bound to `audit_events`.
- **Email-OTP / magic-link authenticator** (inbox-gated, brokered) —
  [Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md).
- **Human fallback**: when autonomy is `HumanAlways`, or when a challenge requires SMS/push/hardware
  passkey or an unenrolled factor, Agent Harbor raises a durable `LoginRequest`
  ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)).
- CLI factor management is specified in [CLI/credentials.md](CLI/credentials.md#ah-credentials-2fa);
  the WebUI and TUI expose factor metadata and removal without ever rendering a seed or code.

### Passkeys — Two Distinct Models

_Relaying_ a passkey from the Agent Harbor WebUI (origin `agent-harbor.com`) to satisfy a provider
login is **blocked** by WebAuthn origin binding — the assertion is scoped to the WebUI's origin,
not the provider's. **Agent Harbor acting as the authenticator at the provider's own origin works**,
and is the strongest escalation-eliminating path:

- **AH-managed login passkey (opt-in — preferred unattended-login mechanism where supported).**
  In a one-time, developer-approved setup, Agent Harbor generates a software passkey
  (`SoftTokenAssertionSigner` / `SoftTokenCredential`), the developer registers its **public key**
  on their provider account ("add a passkey"), and Agent Harbor seals the **private key** in the
  vault. Thereafter the login flow Agent Harbor drives — navigated to the _provider's_ origin —
  completes the WebAuthn ceremony itself by loading that credential into the driven browser via a
  **CDP virtual authenticator** (`WebAuthn.addVirtualAuthenticator` + `addCredential`). Login
  becomes **fully unattended, with no remote-desktop escalation, independent of what device the
  developer views the WebUI from**.
- **Constraints:** applies only where the provider accepts a **non-attested software passkey** as a
  login factor (attestation-enforcing relying parties reject it), and where the passkey is a
  passwordless sign-in or Agent Harbor also holds the first factor. Because it is a hard login
  credential, it is strictly opt-in, vault-sealed, and revocable from the provider's account
  security page. Google/DBSC accounts remain escalation-first.
- **Hardware passkeys / caBLE** remain human-only (origin binding + BLE proximity to the executor)
  and route to the escalation surfaces (`LocalDesktop` / `RemoteView` / local-device handoff).

## Refresh Urgency (Per-Executor, Reactive-First)

Serves: CRED-AREQ1, CRED-AREQ3, CRED-AREQ4.

Routine access-token refresh within an active OAuth session is the _agent's own job_; Agent Harbor
does not preempt it. `RefreshUrgency` means **"this executor's credential needs an AH-driven or
developer-driven action the agent cannot perform itself,"** driven, in priority order, by:

1. **Reactive invalidation** — `llm-api-proxy` observes `401`/`403` (including on refresh-token
   reuse detection).
2. **Soft-credential or identity-session expiry** — a synced `LongLivedIssuedToken`, portable
   `SessionBundle`, or refresh token approaching `expires_at` / `expiry_hint`. Under
   `StoredFactors`, this triggers proactive background re-minting; under `HumanAlways`, it
   surfaces an expiring-soon notice so the developer can manually refresh and re-sync before active
   sessions stall.
3. **Static-key rotation policy** (optional).

Urgency is computed per `(agent, account, executor)`; the WebUI and TUI render a **per-executor
status matrix** rather than a single global status.

## Hot-Swap, the Serving/Lineage Split, and Warm Alternates

Serves: CRED-AREQ2, CRED-AREQ6.

When an account hits its session or weekly budget, `llm-api-proxy` **hot-swaps** to an alternate
account mid-session. The swap mechanism is per-agent, selected by
`AgentSoftware::credential_switching_capability()` based on whether the agent re-reads its
credential file during a retry
([Credentials-Management.md §Runtime Credential Switching](Credentials-Management.md); per-agent
evidence in
[3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md](3rd-Party-Agents/Fault-Injection-and-Credential-Switching.md)):

- **Dynamic HOME-credential switch** — for agents that re-read their credential file before each
  retried request, Agent Harbor rewrites a **serving** credential in the agent's managed HOME and
  returns a retry-inducing synthetic fault, without touching the account's underlying lineage file.
  (No supported subscription agent currently qualifies; `apiKeyHelper` in Claude Code supplies only
  an Anthropic API key, not a subscription OAuth token.)
- **Proxy-side auth switching** — for agents that cache the credential for the lifetime of the
  process (Codex, Qwen, Gemini API-key, Grok, Cursor, Copilot). For closed-source agents this is
  fixed-version wire impersonation that is revalidated on version bumps or downgraded to
  fail-closed.
- **Fail-closed** — where neither mechanism is proven (e.g. Gemini OAuth subscription), Agent
  Harbor surfaces a typed halt rather than risk an invalid impersonation.

**No un-monitored spare:**

1. **Every alternate / hot-spare is a scheduler-managed credential** (per
   [Refresh Urgency](#refresh-urgency-per-executor-reactive-first)): proactively verified,
   refreshed, and re-minted on its own cadence, with `expires_at` and urgency tracked on the
   Credentials page so staleness is caught before a swap needs it.
2. **Prefer long-lived issued tokens (`LongLivedIssuedToken`) as spares** — long validity window,
   cheap to keep warm, and stateless to inject on the serving layer with no lineage rotation to
   strand.
3. **Fill strategy by credential kind**, in order: (a) a warm long-lived soft token spare;
   (b) mint-fresh on demand while buffering the request in the proxy; (c) route the session to an
   executor holding a live lineage for the alternate. Never inject an idle rotating-OAuth alternate
   blindly.
4. **Freshness-ranked selection** — the proxy consumes the scheduler's freshness ranking so the
   first alternate selected is known-good.

If Agent Harbor cannot keep a spare warm and monitored, it does not pre-mint one — it mints on
demand or routes instead.

## Login-Browser Engine & Anti-Detection

Serves: CRED-AREQ2, CRED-AREQ4, CRED-AREQ5.

**Policy** (decided 2026-11-16 by Zahary Karadjov; [Browser-Command.md
BRW-AREQ3](Browser-Automation/Browser-Command.md#brw-areq3-look-like-one-consistent-person-captchas-go-to-a-granted-solver-or-to-the-person-each-site-has-a-mode-statusapproved),
amended 2026-11-18): every browser Agent Harbor drives toward a provider, the login browser
included, is indistinguishable from a regular end-user browser, so a provider has no basis on
which to block it. It presents the browser engine it really runs, consistently, and removes every
automation tell a site can observe. It neither invents a fingerprint that engine does not have nor
rotates one. A provider that still tells the login browser apart from a regular end-user browser
is a defect to fix, not an accepted limit. The measures below are how the login browser meets the
policy; they are not a complete list of what it must hide.

This section, the refusal rule in [Per-Provider Login Adapters](#per-provider-login-adapters-m2),
"Automation posture (as implemented)" and the Product Path's **Posture** were amended on
2026-11-18 by Zahary Karadjov to state this policy (approved as written).

Browser automation separates **session use** (driving an already-authenticated session) from
**session acquisition** (interactive login uses a real, non-Electron browser because identity
providers block embedded frameworks; see [Browser-Automation/README.md](Browser-Automation/README.md)):

1. **Warm soft-session reuse first (`SessionBundle`):** Syncing a captured `SessionBundle`
   ([Browser-Session-Migration.md](Browser-Session-Migration.md)) into the target executor's
   browser profile lets web/chat sessions use an already-authenticated session with its stable
   `Fingerprint`, avoiding repeated login ceremonies that trigger anti-bot challenges.
2. **Stock-browser acquisition:** When a login ceremony is required, drive stock Chrome/Chromium
   with every automation tell a site can observe removed (among them `AutomationControlled`
   disabled, no `--enable-automation`, and a user agent and client hints that agree), a warmed
   persistent profile, a stable [Agent-Browser-Profiles v2](Agent-Browsers/Agent-Browser-Profiles.md)
   fingerprint, and human cadence via `ah-automation-pacing`.
3. **Minimal scriptable surface:** Prefer accessibility-tree inspection, synthetic input, and the
   AH-managed login passkey over heavy DOM scripting; keep login origins out of the MITM inference
   proxy so TLS/JA3-JA4 and HTTP/2 fingerprints stay native.
4. **Native browser chrome on escalation:** Human intervention displays a real browser window with
   native chrome (back/forward/address bar) in the full-desktop `RemoteView`, or WebUI synthetic
   navigation controls wired over CDP (`Page.navigate`, `Page.goBack`/`goForward`, `Page.reload`)
   for any residual chromeless surface.

### Per-Provider Login Adapters (M2)

Serves: CRED-AREQ2, CRED-AREQ4.

The login driver is one pipeline, `navigate -> login -> challenge hook -> capture`, run against a
`LoginTransport` (a real browser through the Playwright harness, or the in-process HTTP transport
the Rust tests use). A provider is a **page contract** (the `data-testid` hooks of each step page
and the form-field names) plus a **capture step**; the step engine (`ProviderLoginRunner`) walks
whatever page the browser is on and submits each form to the `action` the page names with the
page's hidden fields, as a browser does. Adding a provider adds a contract value and a capture
step, not flow code.

| Provider (agent)         | Login shape the adapter drives                                                                                                                                                                                                                              | What one login captures                                                 | Kind (M1)                                                                                                                                                         |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| OpenAI / ChatGPT (Codex) | OAuth authorization code with PKCE `S256`: identifier step, password step, optional second factor, consent, redirect to the CLI's loopback listener, code exchange                                                                                          | the `auth.json` login (`tokens.*`, `last_refresh`)                      | `RotatingToken`, per executor                                                                                                                                     |
| xAI (Grok Build)         | OpenID Connect discovery, then authorization code with PKCE: one combined credentials form, optional second factor, consent, code exchange                                                                                                                  | the `auth.json` entry keyed `<issuer>::<client-id>`                     | `RotatingToken`, per executor                                                                                                                                     |
| Google (Gemini CLI)      | **Escalation-first**: the adapter never types a Google credential. Signed out or refused as automated, it asks the operator to sign in in a real window, then runs the CLI's authorization code flow with the operator's session (account chooser, consent) | the CLI `oauth_creds.json` login, **and** the signed-in browser session | `LongLivedIssuedToken` (shared; Google's refresh token does not rotate) and `BrowserSession` (per executor; a device-bound cookie is recorded and never migrated) |
| GitHub (Copilot CLI)     | Credentials form, optional second factor, "sudo" password re-entry, then the fine-grained personal-access-token form with only `Copilot Requests`                                                                                                           | `COPILOT_GITHUB_TOKEN` and its stated expiry                            | `LongLivedIssuedToken`, shared                                                                                                                                    |
| Cursor                   | Credentials form, optional second factor, dashboard API-key creation; or the CLI native login (browser approval of a device, the CLI polling with a PKCE verifier)                                                                                          | `CURSOR_API_KEY`; or the access and refresh tokens                      | `LongLivedIssuedToken` shared (key); `RotatingToken` per executor (native login)                                                                                  |

Every adapter fails closed:

- **Second factors are never invented.** A second-factor page is handed to the challenge hook
  (`AuthenticatorChallengeHook` when factors are enrolled, `DeferredChallengeHook` otherwise);
  factor enrollment is [Hard-Credential-Enrollment-and-Transfer.md](Hard-Credential-Enrollment-and-Transfer.md)'s.
- **Consent is checked, not clicked through.** A consent page is approved only when it names the
  client the adapter started and lists no scope outside the adapter's allowed set. A Copilot token
  that lists any permission but `copilot_requests` is not stored.
- **OAuth is checked end to end.** The authorization request carries a fresh PKCE challenge and
  `state`; the redirect is accepted only for the registered redirect URI with that `state`; the
  token endpoint receives the verifier. Discovery endpoints must be on the origin the adapter was
  pointed at.
- **A vendor's refusal of an automated browser stops the run.** No signal is faked in the
  adapter. For Google it becomes an escalation to the real browser. The refusal is also a defect
  against the login posture ([policy](#login-browser-engine--anti-detection)): it is recorded as
  an issue and fixed in the posture, never accepted as the vendor's limit.
- **Scope is enforced before any write.** An executor-scoped capture without an executor id is a
  scope violation and nothing is written; a capture whose declared kind disagrees with the
  M1 classifier is not stored.
- **No headless Google login exists.** Where the operator is absent the adapter returns the typed
  `OperatorLoginRequired` error, which a caller turns into a durable login request
  ([Interactive-Login-Requests.md](Interactive-Login-Requests.md)); it is never retried silently.

Re-running the adapter against the live identity session is the recovery action for every
provider (`login_and_store_provider`, run again); a Google re-login with a live session needs no operator.

**Grok CLI identity (D1 caveat, resolved).** AH targets xAI's official Grok Build CLI (`grok`, the
`xai-org/grok-build` project; OAuth/OpenID Connect at `auth.x.ai`, `$GROK_HOME/auth.json`; see
[3rd-Party-Agents/Grok-Build.md](3rd-Party-Agents/Grok-Build.md)), not the API-key-only community
`@vibe-kit/grok-cli`. The adapter produces the `auth.json` shape recorded there, and the
captured login is a per-executor rotating lineage until live evidence shows otherwise.
`grok --version` and `grok login --help` on the operator's machine confirm the installed binary
(NEEDS-LIVE, M2-grok).

**Hermetic fixtures.** `ah-cred-test-server` serves one fixture per provider under
`/vendor/<provider>/...` with invented content and generic markup that carries only the locator
contract. The OAuth fixtures are strict relying parties (loopback redirect URIs, `S256` PKCE,
single-use codes, scope subsets, `state`), the GitHub fixture has per-session anti-forgery tokens
and sudo mode, and a toggle makes any fixture refuse automated browsers.

**Automation posture (as implemented).** The login browser is to be launched with
`--disable-blink-features=AutomationControlled`, without Playwright's `--enable-automation`, with
a user agent free of `HeadlessChrome` and `Electron/` tokens, and with every login origin in the
proxy bypass list so it never goes through the inspecting proxy. The definition is one file,
`crates/ah-credentials/data/login-browser-posture.json`, read by the Rust `LoginBrowserPosture`
and by the Playwright harness and by the Rust `CdpLoginTransport` that `ah credentials login` starts
(see "Product Path" below). It suppresses those signals and nothing else, so it does not yet
meet the [policy](#login-browser-engine--anti-detection): fingerprint stability, a warmed
profile, human cadence, the stock-Chrome fallback for session use, and client hints that agree
with the user agent (Product Path, **Posture**) are open work, each a defect against the policy
until it is done. A real vendor that refuses the posture is a defect of the same kind.

### Product Path: `ah credentials login` (M2)

Serves: CRED-AREQ2, CRED-AREQ4, CRED-AREQ5.

`ah credentials login --provider <codex|grok|gemini|copilot|cursor>` is the user-reachable path to
the adapters above. It runs the provider's adapter in a real Chromium that the `ah` binary starts
itself, and seals what the adapter captures. Only the operator's own accounts are logged in, on the
operator's workstation, with the operator present. The command syntax is
[CLI/credentials.md](CLI/credentials.md#ah-credentials-login); this section is its behaviour.

**Transport.** `CdpLoginTransport` ([`cdp_login.rs`](../crates/ah-credentials/src/cdp_login.rs))
implements `LoginTransport` over one Chromium tab. The browser launch, the DevTools client and the
trusted-click primitive are the CDP consent mint's ([`cdp_mint.rs`](../crates/ah-credentials/src/cdp_mint.rs),
M20) and are reused; the same `--browser-profile` / `--profile-dir` / `--headless` / `--browser-bin`
flags select the profile and executable.

- `navigate` is `Page.navigate`, then a wait for the new document (a marker set on the old `window`
  disappears with it), then a read of the final URL and the DOM as serialized by the browser. A JSON
  or plain-text document is returned as its raw text, like an HTTP body.
- `submit_form` finds the page's first form, requires that it posts to the address the adapter
  named, and fills it in as a person would: a click into a text field, trusted key events for the
  value (the length of what the field holds is checked afterwards), a click on a checkbox, a click
  on the submit control the adapter's field names (a consent page's `decision=allow`). Hidden fields
  (flow ids, anti-forgery tokens) are the page's own state and are left alone. A page without that
  form is an error: the fields are never sent anywhere else. The one exception is the OAuth token
  request (a request carrying `grant_type`, to an origin the run was scoped to): a CLI makes it, a
  browser does not, so it goes over plain HTTP.
- `session_cookies` is `Network.getCookies` scoped to the vendor URL(s), filtered again by RFC 6265
  domain-match: a cookie of a sibling or unrelated host is never read, so Gemini's captured browser
  session holds the vendor's cookies only. No call sets a cookie.
- The OAuth redirect lands on a **loopback listener** the command binds (Codex: `localhost:1455`,
  as the CLI does; Grok and Gemini: a free port), which answers with a short page and keeps
  nothing. The adapter reads the authorization code from the tab's URL and the existing `state`
  and redirect-URI checks apply unchanged.
- The transport records the _names_ of the fields it typed into (never the values). The result
  reports them (`typedFields`), which is how a run shows that a Google sign-in was left to the
  operator.

**Posture.** The browser is launched with `LoginBrowserPosture`: `--disable-blink-features=AutomationControlled`,
no `--enable-automation`, and the vendor host and `--login-host` hosts on the proxy bypass list.
What a vendor can read of the browser's identity is one regular browser's: the user agent string,
the user-agent client hints (`Sec-CH-UA*` headers and `navigator.userAgentData`), and what every
page and worker of the session reports agree with each other and with a regular build of the
engine that runs. When the reported user agent carries a token a regular browser does not
(`HeadlessChrome`, `Electron/`), the token is removed and the result is presented through
[`Emulation.setUserAgentOverride`](https://chromedevtools.github.io/devtools-protocol/tot/Emulation/#method-setUserAgentOverride)
together with matching `userAgentMetadata`, built from the browser's own metadata less the same
tokens; the launch stops if nothing real is left. When nothing needs removing, no override is
applied. Nothing else is spoofed: the browser presents the engine it is. `--headless` is accepted
only against a loopback vendor (a hermetic mock), the rule browser enrollment already follows: a
provider's pages run in a window the operator sees.

**Flow.**

1. Validate everything that needs no browser: the account name, the vendor base (`https`, or `http`
   on loopback only, since credentials are typed into its pages), the executor id, the vault
   passphrase, the password source, and that the account name is not already a registry account
   for the agent (both live under `keys/<account>/`). Gemini needs a profile.
2. Resolve the profile (a managed Agent Browser Profile is locked for the run; a directory in use
   by a browser is refused; with neither flag a throw-away profile is used and deleted) and start
   the browser with the posture.
3. Build the adapter for the provider and the challenge hook, and run
   `login_and_store_provider`: the sign-in steps run in the tab, every capture is scope-checked
   before any is written, and each is sealed as the vault object its kind decides (the table above;
   executor-scoped kinds under `--executor`, default `local`).
4. End the browser, release the profile, print the result.

**Operator-present semantics.**

- _Second factors._ A second-factor page goes to the challenge hook. If a TOTP factor is enrolled
  in the vault for `--account` the real `AuthenticatorChallengeHook` solves it (one decryption audit
  event); otherwise the fail-closed `DeferredChallengeHook` refuses. Nothing is invented. A run
  stopped by a refused factor exits with code 4 and stores nothing.
- _Google._ `--provider gemini` takes no password and types into no field. If the profile is not
  signed in, or Google refuses the automated browser, the command brings the sign-in page to the
  front of the visible window, writes a prompt to stderr naming what to do, and waits for the
  operator to press Enter. It then re-reads the page itself; a sign-in that did not take is
  `OperatorLoginRequired`. With standard input closed (nobody is at the terminal) it stops at once
  with exit code 3, and with standard input open but unanswered it stops the same way after
  `--operator-wait` seconds (default 600); it never continues on its own. It never types a Google credential, and never answers a Google challenge.
  A profile that is already signed in needs no prompt, and a later login in the same profile needs
  none either.
- _Accounts._ The account identifier is `--email`; for Gemini it is the Google account the browser
  must be signed in as, and a different account is refused, not captured. The password comes from
  `--password-file`, `--password-stdin` or `AH_LOGIN_PASSWORD`, never from a flag value.
- _Copilot_ is vault-object-only: the registry cannot hold Copilot accounts (product decision
  pending; `issues/2026-10-23-the-credential-registry-cannot-hold-copilot-accounts.org`), so the
  token is sealed through the vault-object allowlist and the command says that `ah credentials list`
  and `ah agent start --account` cannot select it.

**Exit codes.** `0` success. `1` any other failure: invalid arguments, a page outside the contract,
a vendor rejection or automation refusal, a storage error. `2` usage error (the argument parser).
`3` the operator has to act: the Google sign-in was not completed, or nobody was at the terminal.
`4` a second factor was required and none could be used. On every non-zero exit nothing was stored.

**Output.** Everything a human reads except the result goes to stderr. stdout carries the result:
a line per sealed object, or with `--json` one document:

```json
{
  "schema": "ah-credentials-login/v1",
  "status": "ok",
  "provider": "codex",
  "account": "work",
  "executor": "local",
  "stored": [
    {
      "agent": "codex",
      "kind": "rotating-token",
      "scope": "executor",
      "path": "<credentials dir>/keys/work/executors/local/codex.enc",
      "expiresAt": null
    }
  ],
  "registryAccount": false,
  "challengesAnswered": 0,
  "operatorEscalations": 0,
  "typedFields": ["email", "password"],
  "browser": { "headless": false, "profile": "managed" }
}
```

A failure with `--json` prints `{"schema", "status": "failed", "exitCode", "reason", "message",
"typedFields"}` (`typedFields` names the fields typed before it stopped, so a stop at the Google
sign-in shows nothing was typed; `reason` is `login-failed`, `operator-login-required` or `second-factor-refused`). Neither form
carries a token, cookie, password, passphrase, authorization code or URL.

**Not yet.** A login is sealed as a vault object, not a registry account, so `ah credentials list`
does not show it and `ah agent start --account` cannot select it; bridging the executor-scoped and
shared objects into the registry and into `push`/`sync` is follow-up work. The page contracts are
the hermetic fixtures', and so are the entry and endpoint paths each adapter joins onto
`--vendor-base` (`issues/2026-10-23-login-adapters-hard-code-the-fixture-endpoint-paths.org`); a real
vendor's pages are unsurveyed, so a live run is expected to stop fail-closed at the first page, which
is the survey result the milestone's NEEDS-LIVE notes ask for.

## Escalation Surfaces

Serves: CRED-AREQ5.

When automation cannot proceed (or the account uses `LoginAutonomy::HumanAlways`), Agent Harbor
surfaces the live login to the developer
([Credential-Automation-Discovery.md](Credential-Automation-Discovery.md) D4). **Interactive login
always uses a navigation-chrome surface, never a viewport-only CDP screencast:**

- **`LocalDesktop`** (real top-level browser window) when Agent Harbor runs on the developer's
  workstation;
- **`RemoteView`** (full-desktop **wayvnc → noVNC** inside a dedicated per-request headless Sway
  compositor) when Agent Harbor runs on a remote or headless host;
- **Local-device handoff + `SessionBundle` import** when a hardware passkey ceremony must run on
  the developer's local authenticator ([Browser-Session-Migration.md](Browser-Session-Migration.md)).

CDP screencast + input is reserved for **mid-run intervention** (e.g. a CAPTCHA on an
already-loaded page), never interactive login. The surface is owned by the durable `LoginRequest`
for its lifetime ([Interactive-Login-Requests.md](Interactive-Login-Requests.md),
[Login-Surface-Lifecycle.md](Login-Surface-Lifecycle.md)).

## Browser-Session-Backed Credentials and Multi-Profile Import

Serves: CRED-AREQ2, CRED-AREQ6, CRED-AREQ9.

Where a soft credential is a browser session, persistence and cross-executor warm startup use the
`SessionBundle` mechanism in [Browser-Session-Migration.md](Browser-Session-Migration.md), sealed
as the managed Agent Browser Profile's `acct/<profile>/browser-profile` vault object
(`ah-browser-profile-session/v1`) and synced across executors. Device-bound (`DeviceBound` /
DBSC) sessions are flagged non-migratable, refused by `plan_migration`, and routed to per-executor
authentication.

For operators who manage multiple LLM accounts across multiple personal browser profiles (`Default`,
`Profile 1`, `Profile 2`, … in Chrome, Brave, Edge, or Firefox):

- **1:1 Profile-to-Account Vault Import:** Agent Harbor discovers each personal profile's human
  display name, signed-in email, active AI provider sessions, and co-located web-mail sessions, and
  imports each selected `(browser_profile, provider)` pair into its own Credential Registry account,
  dedicated AH Agent Browser Profile, and vault-sealed `SessionBundle` (unlocking the browser's OS
  keystore master key once per browser installation).
- **Batch CLI Token Minting & Email Forwarding Setup:** Using each profile's already-authenticated
  provider and web-mail sessions, Agent Harbor can batch-mint CLI tokens (`claude setup-token`,
  `codex login`) via `ah browser` and batch-configure sender-scoped email magic-link forwarding via
  shipped deterministic playbooks (Gmail, Outlook/M365, Fastmail, Proton Mail) or interactive
  agent-driven `ah browser` / `ah desktop` automation
  ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md),
  [Email-Login-Link-Forwarding.md](Email-Login-Link-Forwarding.md)).

## Weekly-Limit Resets and Capacity Planning

Serves: CRED-AREQ1.

Codex/ChatGPT grant expiring **usage-limit reset** tokens. Deciding when to spend them and how that
feeds into routing is specified in
[Credentials-Management.md §"Weekly-Limit Resets and Capacity Planning"](Credentials-Management.md),
reusing this subsystem's provider automation (`reset.rs`), usage-telemetry loop, and autonomy dial.

## Credentials & Sessions Page (WebUI + TUI)

Serves: CRED-AREQ1, CRED-AREQ3, CRED-AREQ4.

The WebUI (`CredentialsManager.tsx`) and `ah-tui` (`credentials_view.rs`) expose three views over
secret-free view models:

- **Credentials** — grouped by agent, rendering the **per-executor status matrix**, urgency,
  expiry, last-refresh (+source), health (rate-limit %, plan tier), available resets + planner
  recommendation, and actions (`Refresh-now`, `Push to platform`, `Verify`, `Rotate`, `Share`,
  `Delete`, `Use-reset`).
- **2FA Factors** — per-account enrolled hard credentials (TOTP / passkey / email / human-only),
  enroll/remove actions, and the **autonomy-level** control (`HumanAlways` vs `StoredFactors`);
  never renders a seed or code.
- **Browser Sessions & Profiles** — per-session `Migratability` verdict (`Migratable`,
  `DeviceBound`, `Unknown`), linked personal `sourceBrowserProfile` provenance, and capture /
  import / sync / re-login actions.

## REST API (Local Vault-Holding Daemon)

Serves: CRED-AREQ1, CRED-AREQ4.

Because the vault is zero-knowledge, per-account health, expiry, and urgency are computed
client-side by the local `ah-rest-server` holding the unlocked vault (while remote relay servers
expose only the blind ciphertext endpoints `/api/v1/vault/objects*`):

- `GET /api/v1/credentials` (per-executor health/expiry/urgency; never plaintext)
- `POST /api/v1/credentials/:id/{verify,refresh}` (`refresh` takes `{mode, executor?}`)
- `DELETE /api/v1/credentials/:id`
- `GET/POST/DELETE /api/v1/credentials/:id/2fa`
- `GET/POST /api/v1/credentials/:id/browser-session`
- `POST /api/v1/credentials/:id/reset` (provider-gated)
- `GET /api/v1/login-capabilities/:provider` (per-provider soft/hard capability descriptor)

## The Vault Passphrase on a Device

Serves: CRED-AREQ11, CRED-AREQ12, CRED-AREQ13.

Each device of a vault protects its copy of the vault key (the UMK) with a passphrase of its own:
`vault/umk.json` holds the UMK wrapped under the Root Unlock Key that Argon2id derives from the
passphrase and the device's Secret Key (2SKD,
[Platform-Login-and-Credential-Sync.md § Unlock Paths](Platform-Login-and-Credential-Sync.md#unlock-paths)).
How a command obtains the passphrase is the VAULT UNLOCK ORDER of
[CLI/credentials.md § ah credentials unlock / lock](CLI/credentials.md#ah-credentials-unlock--lock).

### Secret prompts

Every prompt in `ah` that reads a secret goes through one shared prompt function. When stdin is a
terminal it turns the terminal's echo off for the read and restores the previous setting on every
exit path (an answer, end-of-input, an error, Ctrl-C), and it writes the prompt to stderr. When
stdin is not a terminal it reads one line and removes its line terminator, with no other change.
A secret that is a document rather than a line (the provider credential JSON of `mint --from-stdin`)
is read up to end-of-input instead, without echo on a terminal and whole from a pipe
([CLI/credentials.md § Secret prompts](CLI/credentials.md#secret-prompts)). An empty answer is the
caller's error, as before (for the vault passphrase, "no vault passphrase provided"). The prompts
that do not read a secret (a yes/no confirmation, an account name) keep their echo.

### Changing the passphrase

`ah credentials passphrase change` replaces the passphrase of the store's own wrappings. It does
not rotate the UMK or any other key: the sealed objects, the identity keys
(`ed25519_public`, `x25519_public`), the roster, the team state, the recovery configuration and the
other unlock methods (`os-keychain`, `tpm`, `passkey`, each wrapping the UMK under a key of its
own) are not touched, so nothing has to be re-sealed or re-uploaded.

**What is re-wrapped.** Everything on the store that the current passphrase protects:

| Item                                                                    | How the passphrase protects it                                                                                                                                                                                                                                      |
| ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `vault/umk.json`                                                        | The UMK wrapped under the Root Unlock Key (passphrase + Secret Key). Re-wrapped under a fresh Argon2id salt; the Secret Key and the cost parameters are kept.                                                                                                       |
| `vault/this-device.json`                                                | This device's X25519 and Ed25519 private keys, sealed under the same Root Unlock Key. Absent on a host that holds only a copy of a vault.                                                                                                                           |
| `keys/<account>/two-factor/<label>.enc`                                 | An enrolled 2FA factor (TOTP seed, soft-passkey private key, the IMAP-read app password), encrypted under the passphrase itself ([Credential-Minting-and-Sync.md § Sync Policy by Credential Tier](Credential-Minting-and-Sync.md#sync-policy-by-credential-tier)). |
| `keys/<account>/<agent>.enc` and the executor-scoped `.enc` credentials | Registry credentials encrypted at rest under a passphrase (`ah credentials encrypt`, captures of the login driver). Re-encrypted only when the current passphrase opens them; one encrypted under another passphrase is left as it is and reported.                 |

A posted, unanswered enrollment (`vault/pending-enrollment.json`, its keypair sealed under the
passphrase it was posted with) is not re-wrapped: the change refuses while one exists, because the
join it waits for writes the device's wrapping under that passphrase. The passphrase sources
outside the store (`AH_VAULT_PASSPHRASE`, the `AH_VAULT_PASSPHRASE_FILE` file, the systemd
credential `agent-harbor.vault-passphrase`, the default file) are never written by the command; it
names the one that supplied the current passphrase, since that source now holds a passphrase that
no longer opens the store.

**The change is all or nothing.** The items are several files (`umk.json` and
`this-device.json` are both wrapped under the Root Unlock Key, so neither can change without the
other), and no single rename replaces them together. The change therefore stages the new
wrappings beside the old ones and records its progress in a journal,
`vault/passphrase-change.json` (the paths of the items and a state, never a secret), written
atomically (write a temporary file, flush it, rename it over the journal). It holds an OS file
lock on `vault/passphrase-change.lock` from the first step to the last; the lock is released when
the process ends, so a crashed change leaves no stale lock.

1. Take the lock. Open `vault/umk.json` (and `vault/this-device.json`) with the current
   passphrase and read the new one. Every refusal happens here; nothing has been written.
2. Write the journal in state `prepared`.
3. Write every re-wrapped item beside its original as `<file>.passphrase-new` (mode 0600), and
   flush each.
4. For each item, rename the original to `<file>.passphrase-old`, then the staged file to the
   original's name, and flush the directories.
5. Rewrite the journal in state `committed`. This is the commit: from here the new passphrase
   opens every item.
6. Remove the `.passphrase-old` files, then the journal, and release the lock.

A failure before the commit is rolled back by the command itself before it exits; after the commit
only clean-up is left. An interruption (the process killed, the host losing power) is recovered by
the next `ah` process that reads the store: before it opens the vault (`ah_vault::Vault::open`),
the 2FA factor store or a passphrase-encrypted registry credential, it checks whether the journal
exists, and only if it does, takes the lock (waiting for a change that is still running) and looks
again:

- **`prepared`**: roll back. For each item whose `.passphrase-old` file exists, rename it back
  over the item; remove every `.passphrase-new` file; remove the journal. The store opens with the
  old passphrase only, as CRED-AREQ12 requires.
- **`committed`**: finish. Remove the remaining `.passphrase-old` and `.passphrase-new` files and
  the journal. The store opens with the new passphrase only; no wrapping under the old passphrase
  is left on the store.

Both recoveries are renames and removals only; they need no passphrase and are safe to repeat if
they are interrupted themselves.

A factor enrolled, or an account encrypted, by another `ah` process during the change is written
under whichever passphrase that process held, and a process that unlocked the store before the
change (a running daemon) still holds the old passphrase, which no longer opens
`this-device.json`, the factors or the encrypted credentials. The operator runs the change while
nothing else writes to the store, and restarts the daemon afterwards (with its passphrase source
replaced, if it reads one).

**Other devices and copies.** The UMK is the same on every device, but each device wraps it under
its own passphrase and Secret Key, so the change is local. A device that is not changed keeps
opening the vault with its old passphrase, keeps syncing, and opens every object sealed anywhere,
because none of them depends on a passphrase. A copy of this store's `vault/umk.json` on another
host (copied by hand, before `ah credentials device enroll` replaced it,
[Remote-LLM-Proxy-Held-Login-Custody.md § The proxy host's vault device](Remote-LLM-Proxy-Held-Login-Custody.md#the-proxy-hosts-vault-device))
is a separate file and keeps the old wrapping. The one thing a passphrase change can break
elsewhere is a passphrase source shared between devices: one passphrase file used by several
devices holds a single passphrase, so after one device is changed and the file is replaced, the
devices still on the old passphrase no longer open with the file (from `AH_VAULT_PASSPHRASE_FILE`
the unlock fails; the default file is skipped and the unlock falls through to the keystore and the
prompt). Each device is changed where it runs, and its sources are replaced with it.

### Stores run by a service account

A store that a service account runs, such as the remote LLM proxy's
([Remote-LLM-Proxy-Held-Login-Custody.md § The proxy host's vault device](Remote-LLM-Proxy-Held-Login-Custody.md#the-proxy-hosts-vault-device)),
is a vault device of its own with a passphrase of its own. Its deployment supplies that
passphrase as a file readable only by the service account, named by `AH_VAULT_PASSPHRASE_FILE` in
the environment of every `ah credentials` command run against the store (step 1 of the VAULT UNLOCK
ORDER), so those commands seal without a prompt. Nothing new is needed in `ah` for this:
`AH_VAULT_PASSPHRASE_FILE` is read by every vault unlock (`ah_vault::passphrase_from_environment`).

**The default file is not read when `AH_HOME` is set.** `~/.local/share/agent-harbor/vault-passphrase`
is the operator's passphrase for the store at the default location, and `AH_HOME` names another
store, which is a device of its own with its own passphrase (Self-Hosted-Fleet.md §3.6.1: a joining
device protects the vault "with a passphrase of this device's own"). Reading the file there would
offer one store's passphrase to another, and would let a test that isolates itself with `AH_HOME`
(the isolation CRED-AREQ10 relies on) unlock with a passphrase file from the real home directory.
A store named by `AH_HOME` gets its passphrase from `AH_VAULT_PASSPHRASE_FILE`, the systemd
credential or the prompt.

## Testing Strategy

Serves: CRED-AREQ7.

- **Tier 1 — Hermetic mock provider (persisted CI hard gate on every PR/commit).**
  `ah-cred-test-server` serves scriptable per-provider-class login pages (username/password, TOTP,
  WebAuthn, OAuth loopback, email magic-link), web-mail forwarding settings pages, token-mint
  endpoints, and reset simulation. Real Chromium and an in-process blind vault relay drive them
  end-to-end offline with no live secrets.
- **Tier 2a — Gated live CI with cached soft credentials & cross-host propagation (lightweight live
  CI gate).** Rather than requiring every live CI run to hold account-takeover hard credentials and
  execute cold-start logins from CI IPs, `test-accounts.toml` separates `soft_secret_refs` (cached
  `LongLivedIssuedToken` `claude-setup-token`, `StaticKey`, `RotatingToken` lineages, and portable
  `SessionBundle`s such as `claude-browser-session`, `chatgpt-browser-session`,
  `cursor-browser-session`, `grok-browser-session`) from `hard_secret_refs` (`*-password`, `*-totp-seed`,
  soft-passkeys, email channels). On a trusted runner with `AH_LIVE_SOFT_CRED_TESTS=1` (soft tier
  only) or `AH_LIVE_CRED_TESTS=1` (both tiers), Tier 2a seals the cached soft credentials on
  Host/Executor A, pushes them through the blind vault relay to Host/Executor B, materializes the
  credential registry and Agent Browser Profiles on Host B, and runs a lightweight `ah ask`
  verification (`ah ask --service <provider> --browser-profile <profile>` for browser sessions and
  `ah ask --only-agents --include <agent>` for CLI tokens) alongside authenticated probes. This
  limits hard-credential blast radius in CI while directly testing soft-credential usage and
  cross-host propagation.
  - **Tiered registry.** The tier of a secret ref is a property of its name
    (`registry::classify_secret_ref`): a hard ref listed under `soft_secret_refs`, or a ref of
    unknown shape, fails the registry parse. Rotating lineages (`*-consumer-lineage`) are soft but
    are used only with `AH_LIVE_SOFT_CRED_INCLUDE_ROTATING=1`, and never propagated: a rotating
    login is never sealed for every device (Remote-LLM-Proxy Q59), so the pipeline asserts that
    no object of the lineage reaches the relay and mints it on Host B, its single holder, with
    `ah credentials mint --from-stdin`. The live gate therefore needs a lineage dedicated to the
    CI runner: no workstation, proxy host or other runner may hold or refresh the same refresh
    token, and a lineage the runner refreshed must be re-captured into the secret store.
  - **The soft gate cannot reach hard refs.** `live_secret::soft_live_gate_from_env` probes only
    soft ref names, and its only read path, `SoftSecrets::read`, takes a `SoftSecretRef`, which is
    constructed solely from the registry's validated soft refs. The CI job decrypts only the names
    `ah-cred-test-server --print-secret-refs soft` lists, and a fail-closed guard shreds the
    directory and fails the job if a hard ref (or any unlisted file) appears in it
    (`.github/workflows/cred-live-nightly.yml`, job `soft`).
  - **One pipeline, live and hermetic.**
    [`e2e_live_soft_credentials_m15.rs`](../crates/ah-cli/tests/e2e_live_soft_credentials_m15.rs)
    drives the real `ah` binary (`credentials mint/add/push/pull`, `servers add`) against an
    in-process `ah-rest-server` relay. The live test
    (`e2e_live_cached_soft_credentials_propagate_and_serve_ah_ask`) self-skips without soft secrets.
    Its hermetic counterpart
    (`e2e_hermetic_cached_soft_credentials_propagate_without_login_ceremony`, every PR) runs the same
    pipeline over invented credentials that `ah-cred-test-server`'s `soft_probe` accepts, and asserts
    through its login-ceremony witness that no login page was reached and nothing was minted.
    Device-bound sessions are refused at the source and never reach the relay. The hermetic run
    verifies with the authenticated probes only, because `ah ask` targets the real chat services and
    provider APIs.
  - **Live probe configuration.** These variables live on the trusted runner, not in the repo:
    `AH_CRED_LIVE_<REF>_PROBE_URL` names a provider endpoint that answers 2xx to the credential (a
    redirect counts as a login ceremony and fails the run), and the optional
    `AH_CRED_LIVE_<REF>_PROBE_HEADER` names the header that carries a key. `<REF>` is the upper
    snake-cased secret ref, for example `CLAUDE_SETUP_TOKEN`. A propagated ref with neither a probe
    nor an `ah ask` check fails the run instead of passing unverified.
- **Tier 2b — Gated live CI with hard-credential unattended recovery (scheduled / on-expiry).**
  Dedicated provider accounts with `hard_secret_refs` decrypted only on a locked-down `cred-live`
  runner (`hard_live_gate_from_env`, `AH_LIVE_CRED_TESTS=1`) are recovered unattended through the
  **production** recovery path by
  [`e2e_live_hard_recovery_m15.rs`](../crates/ah-cli/tests/e2e_live_hard_recovery_m15.rs) (it drives
  the `ah` binary, so it lives in `ah-cli`), wrapped in `ah_cred_test_server::quarantine` (`Ok` /
  `Quarantined` / `HardFailure`):
  - **Routes.** `codex`, `grok`, `cursor`, `copilot`: `ah credentials login --provider …` (the M2
    adapters; the account password, hard ref `<id>-password`, reaches the child through its
    environment only, and the TOTP seed, hard ref `<id>-totp-seed`, is enrolled into the run's own
    vault and answered by the M3 authenticator hook). `claude` (passwordless): `ah credentials
email-forwarding login` through the account's login mailbox (hard ref `claude-email-channel`,
    that mailbox server's API credential; M23) followed by `ah credentials mint --browser-profile`
    (the M20 consent mint). `gemini` is escalation-first: Agent Harbor types no Google credential,
    so it is classified **operator-required**, reported loudly and never counted as a recovery. A
    provider with no route **hard-fails**; so does a present secret whose runner variable
    (`AH_CRED_LIVE_<ID>_BASE_URL`, `_EMAIL`, …) is unset.
  - **Verdict.** The run fails on any hard failure and when nothing recovered, so a quarantined or
    operator-required account is never a pass. The live run also requires one recovery in which the
    provider really asked a hard-factor question and the vault (or the email channel) answered it.
  - **Hard gate only.** Hard references are read through a source that can be built solely from a
    running Tier-2b decision and refuses any name that is not a hard reference; the Tier-2a soft
    gate has no path to it.
  - **Refreshing the cache.** Each adapter recovery starts from an invented stale cached credential
    sealed in the slot the login re-seals (back-dated). Success requires that re-reading the sealed
    object shows a different payload and a newer modification time. A recovery that "succeeds"
    without replacing the cache fails.
  - **Hermetic counterpart (never self-skips).** `e2e_hermetic_hard_recovery_*` runs the same
    pipeline against the `ah-cred-test-server` vendor fixtures with invented accounts and secrets and
    a real headless Chromium (Linux): a TOTP challenge is solved from the vault seed unattended
    (including a seed enrolled by the real `ah credentials enroll`, M17), the cached credential is
    refreshed, an absent or wrong seed fails closed (hard failure, nothing issued, stale cache
    untouched), and no hard secret reaches any command output or the test log. The Claude route is
    not exercised hermetically as one chain: its halves have their own suites (M23 email-login
    driver, M20 consent mint, M17 token mint).
  - **Real-provider page contracts.** The adapters are fixture-shaped (they join the fixtures'
    endpoint paths onto `--vendor-base`, see
    `issues/2026-10-23-login-adapters-hard-code-the-fixture-endpoint-paths.org`), so the first live
    run is expected to stop fail-closed at the first page of any provider whose endpoints are not yet
    mapped. That is a reported failure, not a pass.

  Both Tier 2a and Tier 2b self-skip cleanly when their respective secret refs are absent.

- **Tier 3 — Interactive end-to-end verification via `ah ask` (Workstation → Self-Hosted OSS
  Server).** Every milestone that touches credential capture, browser-profile import, token minting,
  or vault sync pairs its persisted CI hard gates with an interactive verification step using the
  operator's real accounts:
  1. Capture/import credentials from the operator's personal browser profiles into the local
     workstation vault (`ah credentials scan --browsers` → `ah credentials import --from-browser`).
  2. Verify local usability with interactive `ah ask` runs (`ah ask --service <provider>
--browser-profile <account>` for browser-chat sessions and `ah ask --only-agents --include
<agent>` for CLI tokens).
  3. Synchronize the local vault with the self-hosted OSS server (`ah credentials push --server
<server>` → `ah credentials pull --server <server>`).
  4. Verify remote usability by running interactive `ah ask` sessions against the synced accounts on
     the self-hosted OSS server / fleet executors.

## Planned Changes

- ✓ **Single-holder ownership of rotating logins through the remote LLM proxy** (Codex ChatGPT,
  `grok login`): custody through the existing `add`/`import`/`push`/`pull` on the proxy's
  credential store, proxy-side refresh with a write-ahead journal, retirement
  of every other copy, holder tombstones in the vault and `held_accounts` in the proxy
  registration. Specified in [Remote-LLM-Proxy-Held-Logins.md](Remote-LLM-Proxy-Held-Logins.md)
  (decisions Q17-Q27).
- ☐ **Second-channel check of account health** (decision Q95 of
  [Remote-LLM-Proxy-Account-Selection.md § The second channel](Remote-LLM-Proxy-Account-Selection.md#the-second-channel)):
  when a provider `401` makes an account suspect, the remote LLM proxy asks
  Credential-Automation to read the provider's account page with the
  account's synced browser session, never signing in anew, and to answer
  `confirmed`, `denied` or `unavailable`. The hook
  (`ah_credentials::account_health::SecondChannelCheck`) and its test double
  exist; no provider's page reader does yet, so the persistence rule alone
  marks accounts. The account-limits browser pages, which already recognise
  a signed-out page, are the intended first implementation.

Execution is tracked in
[`milestones/Credential-Automation.milestones.org`](../milestones/Credential-Automation.milestones.org):

- ☐ **M6 / M8 / M9 / M10**: Non-hermetic RemoteView e2e verification, personal-browser import
  hardening (App-Bound v20, Keychain, CDP launch-and-dump), persistent-memory guest seeding, and
  admin-managed team memory.
- ☐ **M17**: Post-login hard-credential enrollment drivers (CDP virtual-authenticator passkey,
  inline TOTP seed capture, email-channel mint, and post-login `setup-token` mint).
- 🚧 **M20 / M21**: Multi-profile personal browser discovery, 1:1 `SessionBundle` vault sealing,
  batch profile-driven CLI token minting (`claude setup-token`, `codex login`), and convergence of
  `mint` onto the `ah-vault` XChaCha20-Poly1305 stack
  ([Credential-Minting-and-Sync.md](Credential-Minting-and-Sync.md)).
- ☐ **M22**: Vault crypto convergence (retiring legacy `ah-credentials/crypto.rs` in favor of
  `ah-vault-crypto`) and OS keystore migration for the local Secret Key.
- ☐ **M23 / M24**: Email-channel inbound webhook bridge, `ForwardingSetupSession` auto-confirmation,
  two-tier automated forwarding setup (Tier-1 deterministic playbooks + Tier-2 interactive
  agent-driven `ah browser` / `ah desktop` setup), and `LoginRequest` expiry sweeper.

---

## Implementation

- [`crates/ah-credentials/src/kind.rs`](../crates/ah-credentials/src/kind.rs): `CredentialKind`
  taxonomy (`StaticKey`, `LongLivedIssuedToken`, `RotatingToken`, `BrowserSession`) and
  shareability classification.
- [`crates/ah-credentials/src/lineage.rs`](../crates/ah-credentials/src/lineage.rs) and
  [`crates/ah-credentials/src/profile_safe.rs`](../crates/ah-credentials/src/profile_safe.rs):
  per-`(agent, account, executor)` lineage isolation and preflight profile-safety detector.
- [`crates/ah-credentials/src/two_factor.rs`](../crates/ah-credentials/src/two_factor.rs) and
  [`crates/ah-credentials/src/enrollment.rs`](../crates/ah-credentials/src/enrollment.rs):
  `VaultTwoFactorStore`, `AutonomyLevel`, `LoginPurpose`, `EnrollFactor`, and per-provider
  capability descriptors.
- [`crates/ah-credentials/src/email_link.rs`](../crates/ah-credentials/src/email_link.rs):
  nonce-correlated, single-use email magic-link and OTP consumption engine.
- [`crates/ah-credentials/src/refresh.rs`](../crates/ah-credentials/src/refresh.rs) and
  [`crates/ah-credentials/src/reset.rs`](../crates/ah-credentials/src/reset.rs): per-executor
  `RefreshUrgency` scheduler and weekly-limit reset planner.
- [`crates/ah-cli/src/credentials/mint.rs`](../crates/ah-cli/src/credentials/mint.rs),
  [`crates/ah-cli/src/credentials/vault_bridge.rs`](../crates/ah-cli/src/credentials/vault_bridge.rs),
  and [`crates/ah-cli/src/credentials/sync.rs`](../crates/ah-cli/src/credentials/sync.rs):
  credential minting, registry ⇄ vault envelope bridge, and blind-relay push/pull/sync.
- [`crates/browser-credentials-migration/src/session.rs`](../crates/browser-credentials-migration/src/session.rs):
  portable `SessionBundle`, DBSC `detect_migratability` gate, and Playwright `storageState`
  conversion.
- [`crates/ah-rest-server/src/handlers/credentials.rs`](../crates/ah-rest-server/src/handlers/credentials.rs),
  [`crates/ah-rest-server/src/handlers/vault_objects.rs`](../crates/ah-rest-server/src/handlers/vault_objects.rs),
  and [`crates/ah-rest-server/src/handlers/login.rs`](../crates/ah-rest-server/src/handlers/login.rs):
  local daemon credential endpoints, open-server blind vault relay, and request-scoped login
  surface lifecycle.
- [`webui/shared/src/viewmodel/credentials-vm.ts`](../webui/shared/src/viewmodel/credentials-vm.ts) and
  [`crates/ah-tui/src/view/credentials_view.rs`](../crates/ah-tui/src/view/credentials_view.rs):
  secret-free WebUI and TUI credentials, factors, and per-executor status matrix views.

## Key Integration Tests

- [`crates/browser-credentials-migration/tests/session_migration.rs`](../crates/browser-credentials-migration/tests/session_migration.rs):
  verifies end-to-end `SessionBundle` capture, vault sealing, cross-executor injection, and DBSC
  `DeviceBound` refusal (`e2e_session_migrates_across_executors_and_authenticates`,
  `test_device_bound_session_flagged_non_migratable`).
- [`crates/browser-credentials-migration/tests/e2e_live_fullstack_m15.rs`](../crates/browser-credentials-migration/tests/e2e_live_fullstack_m15.rs):
  secret-gated live session-migration harness (Tier 2a) with retry and three-valued quarantine; the
  Tier-2b hard-credential recovery harness is
  [`crates/ah-cli/tests/e2e_live_hard_recovery_m15.rs`](../crates/ah-cli/tests/e2e_live_hard_recovery_m15.rs).
- [`crates/ah-cli/tests/vault_sync_e2e.rs`](../crates/ah-cli/tests/vault_sync_e2e.rs) and
  [`crates/ah-cli/tests/credentials_commands.rs`](../crates/ah-cli/tests/credentials_commands.rs):
  verify vault sync, registry bridging, and CLI credential management workflows.
- [`crates/ah-rest-server/tests/credentials_api.rs`](../crates/ah-rest-server/tests/credentials_api.rs):
  verifies the local REST API for per-executor status, 2FA factor management, browser sessions, and
  reset actions while enforcing the never-return-secret invariant.
- [`crates/ah-tui/tests/snapshot_credentials_screen.rs`](../crates/ah-tui/tests/snapshot_credentials_screen.rs)
  and [`webui/app/src/viewmodel/__tests__/credentials-webui-vm.test.ts`](../webui/app/src/viewmodel/__tests__/credentials-webui-vm.test.ts):
  verify the TUI and WebUI per-executor status matrices and secret-scrubbing invariants.
