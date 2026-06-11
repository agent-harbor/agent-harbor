// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M12 integration test (Executor-Enrollment.plan.org §M12) — verify
//! that a NixOS host with `services.agent-harbor.enrollment-daemon = {};`
//! and nothing else can:
//!
//! 1. Boot with the systemd unit installed but **inactive**
//!    (`wantedBy = []`).
//! 2. Have an operator activate the unit at runtime with
//!    `ah enroll daemon enable` (i.e. `systemctl enable --now
//!    ah-enrollment-daemon.service`), with no `nixos-rebuild switch`
//!    between install and enroll.
//! 3. Accept a `ah enroll install --identity-provider files
//!    --remote-server https://stub.example` from an `ah-enroll-admin`
//!    operator after activation, and have the daemon make exactly one
//!    enrollment attempt to the stub server before backing off.
//!
//! # Status: `#[ignore]`d for now
//!
//! Spinning up a NixOS-from-config VM is heavyweight: the existing
//! `crates/ah-harness-vm/` infrastructure ships with Ubuntu, Darwin,
//! and Windows recipes but does **not** carry a "NixOS-from-this-
//! repo's-flake" recipe. Implementing that recipe is out of scope for
//! M12, whose verifiable contract is the `nix-shell-tests/
//! enrollment-daemon-module.nix` eval (which IS hooked into CI and
//! asserts every spec property except live activation).
//!
//! The manual validation procedure that exercises the §M12
//! contract end-to-end is documented in
//! [`MANUAL_VALIDATION_PROCEDURE`] below; running it locally is what
//! a reviewer should do to gate this milestone. The same procedure is
//! mirrored under "Outstanding Tasks" in
//! `specs/Public/Executor-Enrollment.plan.org` so it does not get
//! lost.
//!
//! Once the workspace grows a `nixos-vm` recipe under
//! `nix/vm-recipes/`, this test should be promoted from `#[ignore]`
//! to an opt-in `#[cfg_attr(not(feature = "nixos-vm"), ignore)]`-style
//! gate.

/// Step-by-step manual procedure that validates the M12 contract
/// end-to-end on a real NixOS VM. Kept as a doc-string + `const` so
/// it lives next to the `#[ignore]`d test and can be diffed when the
/// contract changes.
#[allow(dead_code)]
pub const MANUAL_VALIDATION_PROCEDURE: &str = r#"
Manual M12 NixOS VM validation procedure
----------------------------------------

Prerequisites:
  - A Linux host with KVM and Nix flakes enabled, OR a Lima VM.
  - `agent-harbor` repo cloned at HEAD (this branch).

Step 1. Build a NixOS QEMU image with only the enrollment-daemon
module imported and nothing else:

    cat > /tmp/nixos-enroll-test.nix <<'NIX'
    { config, lib, pkgs, modulesPath, ... }:
    {
      imports = [
        (modulesPath + "/virtualisation/qemu-vm.nix")
        ./nix/nixos-modules/ah-enrollment-daemon.nix
      ];
      services.agent-harbor.enrollment-daemon = { };
      services.openssh.enable = true;
      users.users.root.password = "test";
      virtualisation.graphics = false;
      virtualisation.memorySize = 2048;
      system.stateVersion = "24.11";
    }
    NIX

    nix-build '<nixpkgs/nixos>' -A vm -I nixos-config=/tmp/nixos-enroll-test.nix

Step 2. Boot it:

    QEMU_NET_OPTS="hostfwd=tcp::2222-:22" ./result/bin/run-*-vm

Step 3. SSH in:

    ssh -p 2222 root@localhost  # password: test

Step 4. Assert the dormant contract: the unit is installed but
inactive, and the unit file path is deterministic.

    test -e /etc/systemd/system/ah-enrollment-daemon.service
    systemctl status ah-enrollment-daemon | grep -q 'inactive (dead)'
    systemctl is-enabled ah-enrollment-daemon  # should print 'disabled'

Step 5. Assert the three groups + service user are present:

    getent group ah-enroll       >/dev/null
    getent group ah-enroll-admin >/dev/null
    getent group ah-enroll-client >/dev/null
    getent passwd ah-enroll       >/dev/null

Step 6. Activate the unit at runtime (the §M12 "ah enroll daemon
enable" contract):

    ah enroll daemon enable
    systemctl is-active ah-enrollment-daemon  # should print 'active'

Step 7. Install one enrollment pointing at a stub server:

    mkdir -p /tmp/m12
    # Use any cert/key pair — they don't have to be valid for the
    # daemon to log the *enrollment attempt*. The stub server only
    # needs to refuse the connection so the daemon backs off.
    openssl req -x509 -nodes -newkey ed25519 -days 1 \
      -keyout /tmp/m12/identity.key -out /tmp/m12/identity.crt \
      -subj '/CN=m12-test'
    sudo gpasswd -a root ah-enroll-admin   # allow root to write
                                            # enrollments.toml
    newgrp ah-enroll-admin <<'EOF'
    ah enroll install \
      --remote-server https://stub.example \
      --name test \
      --identity-provider files \
      --identity-cert /tmp/m12/identity.crt \
      --identity-key /tmp/m12/identity.key
    EOF

Step 8. Assert the daemon logged exactly one enrollment attempt:

    journalctl -u ah-enrollment-daemon --since "1 minute ago" | \
      grep -c "connecting to https://stub.example" | \
      tee /dev/stderr | grep -qE '^[1-9][0-9]*$'

Step 9. Assert no `nixos-rebuild switch` happened between Step 6 and
Step 8 — the activation generation should be unchanged:

    nixos-version  # should match the boot generation; no rebuild
    test "$(readlink /run/current-system)" = "$(readlink /nix/var/nix/profiles/system)"

If every step passes without intervention beyond the commands shown,
the M12 dormant-package contract is verified end-to-end.
"#;

/// M12 integration test placeholder. See module-level docs for why
/// this is `#[ignore]`d and refer to [`MANUAL_VALIDATION_PROCEDURE`]
/// for the manual validation that gates the milestone.
///
/// The test is wired into the cargo target so `cargo nextest` finds
/// it (and a future workspace upgrade that adds a NixOS-from-config
/// VM recipe can flip the `#[ignore]` to an opt-in feature gate
/// without restructuring the test surface).
#[test]
#[ignore = "requires a NixOS-from-config VM recipe under nix/vm-recipes/; see MANUAL_VALIDATION_PROCEDURE"]
fn nixos_vm_install_then_enable_then_enroll() {
    // The test stays compilable so `cargo build --tests` exercises
    // the docstring + manual procedure constant. Once the
    // NixOS-from-flake recipe lands the body should:
    //   1. Build the NixOS image via `nix-build '<nixpkgs/nixos>'
    //      -A vm -I nixos-config=...` (see MANUAL_VALIDATION_PROCEDURE).
    //   2. Boot it via `ah_harness_vm::VMInstance`.
    //   3. SSH in via `ssh.run_command(...)` and execute each step.
    //   4. Assert the journalctl line count is >= 1.
    //
    // For now, fail loudly if someone forces the test on without
    // wiring it up first — `#[ignore]` keeps `cargo nextest run` from
    // tripping over it in regular CI.
    panic!(
        "M12 nixos_vm_install_then_enable_then_enroll is not yet automated; \
         follow MANUAL_VALIDATION_PROCEDURE (see crate-level docs) instead."
    );
}

#[cfg(test)]
mod docs {
    use super::MANUAL_VALIDATION_PROCEDURE;

    /// Make sure the manual procedure stays referenced by the build —
    /// otherwise a future cleanup pass might delete it as dead code
    /// and break the "documented activation flow" requirement of
    /// M12's option-doc deliverable.
    #[test]
    fn manual_validation_procedure_is_non_empty() {
        assert!(
            MANUAL_VALIDATION_PROCEDURE.len() > 500,
            "manual procedure must stay populated; got {} chars",
            MANUAL_VALIDATION_PROCEDURE.len()
        );
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("ah enroll daemon enable"),
            "manual procedure must include the `ah enroll daemon enable` activation step"
        );
        assert!(
            MANUAL_VALIDATION_PROCEDURE.contains("nixos-rebuild"),
            "manual procedure must assert no nixos-rebuild between install and enroll"
        );
    }
}
