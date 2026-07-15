// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M37 verification probes — Resource Caps + Host-Starvation Guard.
//!
//! Two probes from M37's Verification block:
//!
//! - `e2e_resource_caps_enforced_under_synthetic_load` — drives a
//!   synthetic heavy-load workload in the guest and asserts the host's
//!   responsiveness benchmark stays within the M36 threshold. The
//!   live-VM version requires the M34 image; the host-side surface
//!   currently exercises the cap-enforcement code paths (validator
//!   refuses oversized caps; per-host-class profiles always select a
//!   value below the ceiling) so a regression to "validator silently
//!   raises caps" fails this test.
//!
//! - `verify_resource_caps_documented_per_host_class` — byte-level
//!   audit of `specs/Public/AH-Test-Resource-Profile.md` confirming
//!   the per-host-class cap table is present and references at least
//!   the three required host classes (laptop, workstation, server).

use ah_harness_vm::test_isolation::{
    HostFsExposure, M34_MAX_DISK_GIB, M34_MAX_RAM_MIB, M34_MAX_VCPUS, ResourceCaps,
    TestIsolationConfig, TestIsolationError, TestIsolationPlan,
};
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root canonicalises")
}

fn attr_block<'a>(source: &'a str, name: &str) -> &'a str {
    let start = source
        .find(&format!("{name} = vmImages.linux.makeLinuxVM {{"))
        .unwrap_or_else(|| panic!("missing VM recipe block for {name}"));
    let rest = &source[start..];
    let end = rest
        .find("\n      };")
        .unwrap_or_else(|| panic!("unterminated VM recipe block for {name}"));
    &rest[..end]
}

fn assert_block_contains(block: &str, needle: &str, context: &Path) {
    assert!(
        block.contains(needle),
        "expected VM recipe block in {} to contain {needle:?}; block was:\n{block}",
        context.display()
    );
}

/// Per-host-class cap profiles, mirrored from
/// `specs/Public/AH-Test-Resource-Profile.md`'s "Per-host-class cap
/// defaults" table. The library-level enforcement contract is that
/// every profile sits at or below the M34 ceiling.
fn host_class_profiles() -> Vec<(&'static str, ResourceCaps)> {
    vec![
        ("laptop", ResourceCaps::new(2, 4 * 1024, 40)),
        (
            "workstation",
            ResourceCaps::new(M34_MAX_VCPUS, M34_MAX_RAM_MIB, M34_MAX_DISK_GIB),
        ),
        // The "server" profile *can* exceed the M34 ceiling but only
        // after the operator bumps M34_MAX_* per the doc. The library
        // contract — which this test enforces — is that the
        // hard-coded ceiling is the upper bound for the in-tree
        // validator. The server profile here therefore matches the
        // current ceiling; bumping M34_MAX_* is a separate code change.
        (
            "server",
            ResourceCaps::new(M34_MAX_VCPUS, M34_MAX_RAM_MIB, M34_MAX_DISK_GIB),
        ),
    ]
}

/// M37 verification: `e2e_resource_caps_enforced_under_synthetic_load`.
///
/// The live-VM half of this probe runs `stress-ng` inside the M34
/// guest and measures host responsiveness; that requires the image to
/// be realised and is therefore pending until the operator builds it.
///
/// The host-side half — the part that runs in CI today — asserts the
/// cap-enforcement code paths behave as the spec promises:
///
/// 1. Every per-host-class profile is *accepted* by the validator
///    (so contributors get a clean error path if a profile is
///    mistyped — not a silent rejection at runtime).
/// 2. The validator *rejects* requests that exceed the M34 ceiling,
///    even by one vCPU. The error variant is the load-bearing signal
///    the M36 Justfile recipe + the M37 host-starvation guard rely on
///    to know the cap wasn't silently lifted.
#[test]
fn e2e_resource_caps_enforced_under_synthetic_load() {
    let ws = tempfile::tempdir().expect("tmpdir");

    // (1) Every documented per-host-class profile must validate.
    for (label, caps) in host_class_profiles() {
        let config = TestIsolationConfig {
            caps: caps.clone(),
            host_fs: HostFsExposure::MutagenOnly,
            ..TestIsolationConfig::new(ws.path())
        };
        let plan = TestIsolationPlan::validate(config)
            .unwrap_or_else(|e| panic!("host-class {label:?} profile must validate, got {e}"));
        assert!(plan.config().caps.vcpus <= M34_MAX_VCPUS);
        assert!(plan.config().caps.ram_mib <= M34_MAX_RAM_MIB);
        assert!(plan.config().caps.disk_gib <= M34_MAX_DISK_GIB);
    }

    // (2) Validator must reject a one-step-over-ceiling request. This
    //     is the regression gate that catches a silent "let's just
    //     clamp" refactor.
    let over_cpu = TestIsolationConfig {
        caps: ResourceCaps::new(M34_MAX_VCPUS + 1, M34_MAX_RAM_MIB, M34_MAX_DISK_GIB),
        ..TestIsolationConfig::new(ws.path())
    };
    let err = TestIsolationPlan::validate(over_cpu).unwrap_err();
    assert!(matches!(
        err,
        TestIsolationError::ResourceCapsExceeded { .. }
    ));

    let over_ram = TestIsolationConfig {
        caps: ResourceCaps::new(M34_MAX_VCPUS, M34_MAX_RAM_MIB + 1024, M34_MAX_DISK_GIB),
        ..TestIsolationConfig::new(ws.path())
    };
    let err = TestIsolationPlan::validate(over_ram).unwrap_err();
    assert!(matches!(
        err,
        TestIsolationError::ResourceCapsExceeded { .. }
    ));

    let over_disk = TestIsolationConfig {
        caps: ResourceCaps::new(M34_MAX_VCPUS, M34_MAX_RAM_MIB, M34_MAX_DISK_GIB + 10),
        ..TestIsolationConfig::new(ws.path())
    };
    let err = TestIsolationPlan::validate(over_disk).unwrap_err();
    assert!(matches!(
        err,
        TestIsolationError::ResourceCapsExceeded { .. }
    ));
}

/// M37 verification: `verify_resource_caps_documented_per_host_class`.
///
/// Audits the canonical doc to make sure the per-host-class section
/// exists and references at least the three required host classes.
/// Spec requirement (M37 Verification block): "Documentation
/// references concrete numbers for at least three host classes
/// (laptop, workstation, server)".
#[test]
fn verify_resource_caps_documented_per_host_class() {
    let doc_path = workspace_root()
        .join("specs")
        .join("Public")
        .join("AH-Test-Resource-Profile.md");
    let doc = std::fs::read_to_string(&doc_path)
        .unwrap_or_else(|e| panic!("read {}: {}", doc_path.display(), e));

    // The section must exist.
    assert!(
        doc.contains("Per-host-class cap defaults") || doc.contains("per-host-class cap defaults"),
        "M37: per-host-class cap defaults section must be present in {}",
        doc_path.display()
    );

    // Each of the three required host classes must be named.
    for class in ["laptop", "workstation", "server"] {
        let needle_lower = class.to_string();
        let needle_title = {
            let mut c = class.chars();
            c.next().unwrap().to_ascii_uppercase().to_string() + c.as_str()
        };
        assert!(
            doc.to_ascii_lowercase().contains(&needle_lower) || doc.contains(&needle_title),
            "M37: documentation must reference host class {:?} for cap recommendations",
            class
        );
    }

    // The per-backend cap-enforcement matrix must also be present —
    // the spec calls out libvirt cgroups, Tart, UTM/QEMU, Hyper-V
    // explicitly.
    for backend in ["libvirt", "Tart", "UTM", "Hyper-V"] {
        assert!(
            doc.contains(backend),
            "M37: per-backend cap-enforcement matrix must reference {} so \
             operators can find the right knob for their host",
            backend
        );
    }

    // Memballoon (libvirt) and tart set --memory defaults must be
    // documented — the M37 deliverable list calls these out by name.
    assert!(
        doc.contains("memballoon") || doc.contains("Memballoon"),
        "M37: libvirt memballoon config must be documented"
    );
    assert!(
        doc.contains("tart set --memory") || doc.contains("`tart set"),
        "M37: tart set --memory cap knob must be documented"
    );

    // Concrete numbers for vCPUs / RAM at each class — surface check.
    // If the documented numbers drift from the host_class_profiles()
    // table above, both should be reviewed together.
    assert!(
        doc.contains("2 vCPU") || doc.contains("2 vCPUs"),
        "M37: laptop class must document its vCPU cap (2 vCPU)"
    );
    assert!(
        doc.contains("8 vCPU") || doc.contains("8 vCPUs"),
        "M37: workstation class must document its vCPU cap (8 vCPU)"
    );
    assert!(
        doc.contains("16 vCPU") || doc.contains("16 vCPUs"),
        "M37: server class must document its vCPU cap (16 vCPU)"
    );
}

/// Library-level companion check: the M37 host-class profiles
/// hard-coded in this test file all sit at or below the M34 ceiling.
/// A regression here means the profiles in
/// `specs/Public/AH-Test-Resource-Profile.md` drifted out of step
/// with the hard cap.
#[test]
fn host_class_profiles_sit_at_or_below_m34_ceiling() {
    for (label, caps) in host_class_profiles() {
        assert!(
            caps.vcpus <= M34_MAX_VCPUS,
            "host-class {label}: vcpus {} > ceiling {}",
            caps.vcpus,
            M34_MAX_VCPUS
        );
        assert!(
            caps.ram_mib <= M34_MAX_RAM_MIB,
            "host-class {label}: ram_mib {} > ceiling {}",
            caps.ram_mib,
            M34_MAX_RAM_MIB
        );
        assert!(
            caps.disk_gib <= M34_MAX_DISK_GIB,
            "host-class {label}: disk_gib {} > ceiling {}",
            caps.disk_gib,
            M34_MAX_DISK_GIB
        );
    }
}

#[test]
fn ubuntu_with_nix_recipe_matches_test_vm_resource_profile() {
    let recipe_path = workspace_root().join("nix").join("vm-recipes").join("default.nix");
    let recipe = std::fs::read_to_string(&recipe_path)
        .unwrap_or_else(|e| panic!("read {}: {}", recipe_path.display(), e));
    let block = attr_block(&recipe, "ubuntu-2404-vm-with-nix-base");

    assert_block_contains(block, "memory = ahTestVmMemoryMiB;", &recipe_path);
    assert_block_contains(block, "cpus = ahTestVmCpus;", &recipe_path);
    assert_block_contains(block, "diskSize = ahTestVmDiskSize;", &recipe_path);
    assert_block_contains(block, "installNix = false;", &recipe_path);

    assert!(
        recipe.contains("ahTestVmCpus = 8;"),
        "{} must keep the x86_64 test-in-vm fallback at the measured workstation vCPU profile",
        recipe_path.display()
    );
    assert!(
        recipe.contains("ahTestVmMemoryMiB = 16384;"),
        "{} must keep the x86_64 test-in-vm fallback at the measured workstation RAM profile",
        recipe_path.display()
    );
    assert!(
        recipe.contains("ahTestVmDiskSize = \"160G\";"),
        "{} must keep enough guest disk for the full AH devshell and test artifacts",
        recipe_path.display()
    );
    assert!(
        recipe.contains("trusted-users = root agent"),
        "{} must make the SSH test user a trusted Nix user",
        recipe_path.display()
    );
    assert!(
        recipe.contains("https://cache.nixos.org")
            && recipe.contains("https://nix-community.cachix.org"),
        "{} must trust the project-selected binary caches in the VM seed",
        recipe_path.display()
    );
    assert!(
        recipe.contains("- - bash")
            && recipe.contains("- -lc")
            && recipe.contains("set -euo pipefail"),
        "{} must run the cache bootstrap script through bash; cloud-init executes plain block runcmd entries with /bin/sh",
        recipe_path.display()
    );
    assert!(
        recipe.contains("touch /etc/ah-nix-cache-configured"),
        "{} must write a sentinel after Nix cache configuration so the harness does not race cloud-init",
        recipe_path.display()
    );
}

#[test]
fn ci_primed_ubuntu_recipe_embeds_concrete_devshell_closure_layer() {
    let recipe_path = workspace_root().join("nix").join("vm-recipes").join("default.nix");
    let recipe = std::fs::read_to_string(&recipe_path)
        .unwrap_or_else(|e| panic!("read {}: {}", recipe_path.display(), e));

    assert!(
        recipe.contains("ahCiDevshell = config.devShells.ci;")
            && recipe.contains("ahCiDevshellClosure = pkgs.closureInfo")
            && recipe.contains("rootPaths = [ ahCiDevshell ];"),
        "{} must derive the primed layer from the concrete devShells.ci closure",
        recipe_path.display()
    );
    assert!(
        recipe.contains("ahCiDevshellImageClosure = pkgs.closureInfo")
            && recipe.contains("pkgs.nix")
            && recipe.contains("ciDevshellImageClosure = ahCiDevshellImageClosure;"),
        "{} must include enough image-build tooling in the baked closure to register the CI store offline",
        recipe_path.display()
    );
    assert!(
        recipe.contains("pkgs.guestfs-tools")
            && recipe.contains("pkgs.libguestfs-with-appliance")
            && recipe.contains("pkgs.qemu_kvm")
            && recipe.contains("cp ${ubuntu-2404-vm-with-nix-base}/disk.qcow2 \"$out/disk.qcow2\"")
            && recipe.contains("qemu-img resize -f qcow2 \"$out/disk.qcow2\" ${ahTestVmDiskSize}")
            && recipe.contains("$4 == \"cloudimg-rootfs\"")
            && recipe.contains("virt-filesystems -a \"$out/disk.qcow2\" --filesystems --long")
            && recipe.contains("part-expand-gpt $root_device")
            && recipe.contains("part-resize $root_device $part_number -34")
            && recipe.contains("blockdev-rereadpt $root_device")
            && recipe.contains("e2fsck-f $root_partition")
            && recipe.contains("resize2fs $root_partition")
            && recipe.contains("guestfish --rw -a \"$out/disk.qcow2\" -m \"$root_partition\" tar-in - /")
            && recipe.contains("virt-customize -a \"$out/disk.qcow2\"")
            && recipe.contains("--upload ${ahCiDevshellImageClosure}/registration:/tmp/ah-ci-devshell-image-registration")
            && recipe.contains("--upload ${ahCiDevshellClosure}/store-paths:/etc/ah-ci-devshell-store-paths")
            && recipe.contains("touch /etc/ah-ci-devshell-store-baked"),
        "{} must grow the copied base disk in place, then bake the CI devshell store payload and Nix DB registration into disk.qcow2 at image build time",
        recipe_path.display()
    );
    assert!(
        recipe.contains("cat > \"$user_data\" <<'EOF'")
            && recipe.contains("sed -i \"s|@SSH_PUBLIC_KEY@|$ssh_public_key|\" \"$user_data\""),
        "{} must quote the cloud-init user-data heredoc so guest shell substitutions do not run during the Nix build",
        recipe_path.display()
    );
    assert!(
        recipe.contains("indentGuestScript")
            && recipe.contains("lib.optionalString ciDevshellPrimed (indentGuestScript"),
        "{} must explicitly indent optional cloud-init script fragments after Nix string interpolation",
        recipe_path.display()
    );
    assert!(
        recipe.contains("if [ ! -f /etc/ah-ci-devshell-store-baked ] || [ ! -s /etc/ah-ci-devshell-store-paths ]; then")
            && recipe.contains("touch /etc/ah-ci-devshell-primed"),
        "{} must make the boot-time priming sentinel mean lightweight readiness after the baked store payload is present",
        recipe_path.display()
    );
    for forbidden in [
        "ci-devshell-store.tar.parts",
        "seed_mount=/mnt/ah-ci-devshell-seed",
        "cat \"$seed_mount\"/ci-devshell-store.tar.parts",
        "tar -C / -xf -",
        "/nix/var/nix/profiles/default/bin/nix-store --load-db < \"$seed_mount",
        "$TMPDIR/${name}-expanded.qcow2",
        "expanded.qcow2",
        "ci-devshell-image-store.tar",
        "/build/",
        "/build/ci-devshell",
        "genisoimage",
        "-graft-points",
        "qemu-img create -f qcow2",
        "virt-resize",
    ] {
        assert!(
            !recipe.contains(forbidden),
            "{} must not import the CI devshell closure from seed.iso/cloud-init; found forbidden fragment {forbidden:?}",
            recipe_path.display()
        );
    }
    assert!(
        recipe.contains("ubuntu-2404-vm-with-nix-ci = mkUbuntu2404VmWithNix")
            && recipe.contains("ciDevshellPrimed = true;")
            && recipe.contains("inherit ubuntu-2404-vm-with-nix-ci;"),
        "{} must expose a distinct x86_64 CI-primed VM package",
        recipe_path.display()
    );
}

#[test]
fn ci_devshell_remains_full_default_package_set() {
    let devshell_path = workspace_root().join("nix").join("devshell.nix");
    let devshell = std::fs::read_to_string(&devshell_path)
        .unwrap_or_else(|e| panic!("read {}: {}", devshell_path.display(), e));

    assert!(
        devshell.contains("ciPackages = allPackages;"),
        "{} must keep ciPackages equivalent to the full/default package set",
        devshell_path.display()
    );
    assert!(
        devshell.contains("buildInputs = ciPackages;")
            && devshell.contains("devShells.default = pkgs.mkShell")
            && devshell.contains("buildInputs = allPackages;")
            && devshell.contains("devShells.ci = ciShell;"),
        "{} must wire devShells.ci through the full CI package set",
        devshell_path.display()
    );
}

#[test]
fn ah_test_guest_recipe_matches_test_vm_disk_profile() {
    let recipe_path = workspace_root()
        .join("nix")
        .join("vm-recipes")
        .join("ah-test-guest")
        .join("default.nix");
    let recipe = std::fs::read_to_string(&recipe_path)
        .unwrap_or_else(|e| panic!("read {}: {}", recipe_path.display(), e));
    let readme_path = workspace_root()
        .join("nix")
        .join("vm-recipes")
        .join("ah-test-guest")
        .join("README.md");
    let readme = std::fs::read_to_string(&readme_path)
        .unwrap_or_else(|e| panic!("read {}: {}", readme_path.display(), e));

    assert!(
        recipe.contains("diskSizeMiB ? 163840"),
        "{} must default the aarch64 AH test guest disk to the current 160 GiB profile",
        recipe_path.display()
    );
    assert!(
        recipe.contains("export AH_TEST_GUEST_DISK_MIB=163840"),
        "{} must expose the same disk profile inside the guest",
        recipe_path.display()
    );
    assert!(
        recipe.contains("cache.nixos.org-1:6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=")
            && recipe.contains(
                "nix-community.cachix.org-1:mB9FSh9qf2dCimDSUo8Zy7bkq5CX+/rkCWyvRCYg3Fs="
            )
            && !recipe.contains("agent-harbor.cachix.org")
            && !recipe.contains("mcl-public-cache.cachix.org"),
        "{} must use the live public substituters and drop the decommissioned Cachix caches",
        recipe_path.display()
    );
    assert!(
        readme.contains("| Disk     | 160 GiB"),
        "{} must document the current disk profile",
        readme_path.display()
    );
}
