# Threat audit tm-ah-vm: VM-backed sessions and executors (2026-12-10)

<!-- cspell:ignore neutralised -->

Session `tm-ah-vm`, code reading only. Nothing was built, run or probed. This covers dev VMs,
cloud VMs, VM computer use, and the executor control channel. Four readers took part: two swept the
code, and two confirmed the candidates; a third confirmer took the medium items.

## Tips

- agent-harbor `agents` read at **b7b7b366bb** (`b7b7b366bb17027af4ab266ee2831323710e42f4`,
  2026-12-11 04:37 +0200). The brief named 56b0a9b1b7, but `agents` had already
  moved on when the clone was made.
- Re-checked before filing against `agents` at **c12c4f6060**
  (`c12c4f60607c3442b86b3fd38f3efdac13b38bfe`). None of the cited files changed,
  and no new issue was added in between.

## Surfaces read

Sparse checkout at b7b7b366bb. Other crates were read through `git show`.

- **Local VM backends and lifecycle:**
  - `crates/ah-vm`: backends `qemu_kvm`, tart, lima, hyperv, docker; mounts, SSH
    exec, port forwards, image handling.
  - `crates/ah-vm-lifecycle`, `crates/ah-vm-provision`, `crates/ah-harness-vm`,
    `crates/ah-vm-computer-use`.
- **Recipes:** `crates/ah-vm-recipe`, covering share materialization,
  secret/`host_file` resolution, schema path validation and cleanup, beyond the
  routed #469-#471.
- **Control channel:** `crates/ah-executor-control-proto`,
  `crates/ah-executor-features`, `crates/ah-iwa-executor` (a verifier library
  with no network surface and no production dependents).
- **Cloud:** `crates/ah-cloud-vm`, covering AWS launch, contract and images, GCP
  image source, Kubernetes pod, teardown and reaper.
- **ah-cli launch paths:**
  - `agent/start.rs`: `run_in_vm`, `run_vm_task`, starting-point
    materialization, output-file persistence, orchestrator selection.
  - `agent/vm_session_launcher.rs`, `agent/devcontainer_session_launcher.rs`,
    `agent/cloud_vm_session_launcher.rs`, `agent/cloud_callbacks.rs`,
    `agent/cloud_image_task_backend.rs`, `agent/placement.rs`,
    `agent/operations_worker.rs`, `agent/reconciler.rs`,
    `agent/session_isolation.rs`, `agent/vm_provisioning.rs`.
  - `agent/remote_llm_proxy{,/guest}.rs`, `server/in_vm_local_services.rs`,
    `server/enrollment_pool.rs`, `server/svid_renewal.rs`,
    `server/guest_sessions/`, `daemon/runtime.rs` (launcher wiring),
    `vm/mod.rs`, `vm/recipe.rs` (parts).
  - `agent/access_point.rs` (gateway: Hello binding, credential redemption,
    recording tokens).
- **Read for reachability (parts, `git show`):**
  - ah-rest-server `handlers/vm_sessions.rs`, `handlers/executor_enrollment.rs`,
    `handlers/tasks.rs`, `middleware/tenant.rs`, `auth.rs`,
    `enrollment/{mod,svid}.rs`;
  - ah-server `pidfile.rs`, `uploader.rs`;
  - ah-remote-exec `pinned.rs`;
  - ah-config-types `sandbox_profiles.rs`, `key_scopes.rs`;
  - config-core `provenance.rs`;
  - ah-named-starting-points `prepare.rs`;
  - llm-api-proxy `remote/relay.rs`;
  - `scripts/dev-vm/build-tart-image.sh`.

## Model and spec sections checked

- `docs/Security-Review-Threat-Model.md`: objectives 2 and 5, the assets list
  (VM/devcontainer images, bind mounts, daemon sockets), trust boundaries (Host to
  VM/devcontainer), threat actors, Local Credential Storage (credential
  propagation, :117-119), and VM and Devcontainer Prerequisites (:178-200).
- `specs/Dev-VM-Sessions.md`: status banner (single hardened path for local
  VMs) and the historical mount manifest.
- `specs/Computer-Use/VM-Powered-Computer-Use.md`.
- `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §network; `Sandbox-Spec.md` and
  `Sandbox-Profile-Catalog.md` VM rows.
- `specs/Cloud-VM-Bootstrap-Wire.md` §2, §3 (carriers, Tart/Lima/QEMU rows), §6,
  §8 (local-hypervisor parity), security properties (:738-746).
- `specs/Executor-Enrollment.md` §3.7, K2/K3, D2/D7 (:945-988, :1216).
- `specs/Cloud-VM-Adapters.md` § "Guest callbacks and the server TLS pin";
  `specs/Cloud-VM-Base-Images.md` (:178); `specs/REST-Service/API.md` (enrollment
  channel, :438-440).
- `specs/Project-VM-Recipes.md`: secrets and host files, shares, devcontainer
  carrier, Future work; `specs/Remote-LLM-Proxy-Launch.md` (:1196-1203);
  `specs/Account-Onboarding.md` (:188-189).

## Findings filed

Each was confirmed by a second reader at the tip and reported to audit-mgr
before filing. All six are `:class: security`.

| #   | Issue                                                                                                                                  |
| --- | -------------------------------------------------------------------------------------------------------------------------------------- |
| 1   | tracked as #526                                                                                                                        |
| 2   | tracked as #527                                                                                                                        |
| 3   | issues/2026-12-10-a-cloud-vm-guest-is-given-a-plain-http-server-url-and-renews-its-svid-and-uploads-its-recording-over-it-security.org |
| 4   | tracked as #530                                                                                                                        |
| 5   | tracked as #531                                                                                                                        |
| 6   | tracked as #540                                                                                                                        |

**Chains**: HELD, fix pending. <!-- 4b: neutralised -->

## New evidence for already-routed items (not refiled)

- **Enrollment**: issues/2026-12-10-a-cloud-vm-guest-is-given-a-plain-http-server-url-and-renews-its-svid-and-uploads-its-recording-over-it-security.org.
- **Session dispatch**: tracked as #272.
- **Recipes**: tracked as #469-#471.
- **#129 (IMDSv1):** no new evidence. Image selection is `Owner=self` plus the
  `ah-name` tag, or Canonical's owner id (`crates/ah-cloud-vm/src/aws.rs:1305-1320`,
  `aws_images.rs:424`). An explicit `ami-…` is used as given. Nothing checks a
  digest or signature before boot.

## Deferred (ranked)

The first four were confirmed by a second reader. The rest are unconfirmed
candidates from the sweep.

1. tracked as #541
2. tracked as #542
3. tracked as #543
4. tracked as #544
5. **Local VM launcher**: HELD, fix pending. <!-- 4b: neutralised -->
6. **Lima backend**: HELD, fix pending. <!-- 4b: neutralised -->
7. **Executor gateway**: HELD, fix pending. <!-- 4b: neutralised -->
8. **Executor gateway**: HELD, fix pending. <!-- 4b: neutralised -->
9. **Kubernetes backend**: HELD, fix pending. <!-- 4b: neutralised -->
10. **LOW, unconfirmed: other small items.**
    - **Host CLI**: HELD, fix pending. <!-- 4b: neutralised -->
    - The executor never checks the hub's SPIFFE id
      (`enrollment_pool.rs:4018-4022`); not exploitable while executor SVIDs carry
      no DNS/IP SANs.
    - **Test harness**: HELD, fix pending. <!-- 4b: neutralised -->
    - Image integrity: the `.sha256` sidecar check (`crates/ah-vm/src/images.rs:52-75`)
      has no production caller, and Tart base images are pulled by the mutable
      `:latest` tag (`tart.rs:81-86,692-706`). Recipe signing is explicitly future
      work (`specs/Project-VM-Recipes.md:1466-1477`).

## Checked and found sound

- **Session VMs get no host mounts** (`vm_session_launcher.rs:155,308`;
  `start.rs:19625`). The Tart `ah-bootstrap` share is read-only (`tart.rs:429`).
  There is no ssh-agent, Unix-socket or vsock forwarding anywhere in scope.
- **Recipe shares** are confined to the recipe root lexically
  (`crates/ah-vm-recipe/src/schema.rs:1430-1460`) and materialized as copies
  under a validated per-VM directory (`driver.rs:798-858,2409-2450`); symlinks
  are kept, not followed. Cleanup is symlink-safe.
- **QEMU SSH** is forwarded on loopback only, with per-VM ed25519 keys at 0600
  (`qemu_kvm.rs:742-782`). Cloud-init files are 0600, and diagnostics exclude
  user-data. `ah-vm-provision` checks host keys strictly (`bin/main.rs:470`).
- **Executor control channel:**
  - QUIC requires client certificates, and `Hello.executor_id` is bound to the
    SVID (`access_point.rs:5608,5643,1646`).
  - Credential redemption is bound to (org, executor, command, session)
    (`:6247,5250-5306`), and recording tokens only to sessions placed on that
    executor (`:6304`).
  - Frames are capped before allocation (`ah-executor-control-proto/src/lib.rs:1446,1477`).
  - The renewal statement is length-prefixed and spent once; the enrollment
    `jti` is single-use.
  - Features declared by a guest earn it no other session's work.
- **AWS network:** the per-run security group allows only TCP/22 from configured
  CIDRs and refuses `/0` (`aws_launch_contract.rs:56,127-147`).
- **Teardown:** deletion is by instance id, confirmed by a fresh inventory. A
  create is refused after teardown. Deadlines come from the lease, so a guest
  cannot extend its own life.
- **Guest LLM relay:** binds loopback, uses a 256-bit key, and compares it in
  constant time.

## Could not check

- Runtime behaviour of any kind. In particular:
  - **Guest networking**: HELD, fix pending. <!-- 4b: neutralised -->
  - what Tart's `--vnc-experimental` binds;
  - whether virtio-fs follows host symlinks;
  - Lima's default port forwards;
  - **Task admission**: HELD, fix pending. <!-- 4b: neutralised -->
- **Image templates**: HELD, fix pending. <!-- 4b: neutralised -->
- Who owns the hard-coded GCP image project `agent-harbor-public`
  (`crates/ah-cloud-vm/src/gcp.rs:239-241`).
- Whether a caller can boot an arbitrary or another tenant's `ami-…` through
  `base_image`.
- Whether hyper cancels the `vm-sessions/launch` handler on client disconnect,
  which would skip its teardown.
- The `x86_64` test-VM port forward, which lives in the external `nixos-modules`
  input.
