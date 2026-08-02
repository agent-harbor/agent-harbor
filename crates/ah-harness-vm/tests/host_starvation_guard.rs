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
    FULL_SUITE_EXPECTED_HOST_GROWTH_GIB, FULL_SUITE_MIN_DISK_GIB, FULL_SUITE_MIN_FREE_GIB,
    FULL_SUITE_MIN_TOTAL_GIB, GuestCapacityRequirement, HostFsExposure, HostStorageBudget,
    M34_BASE_IMAGE_DISK_GIB, M34_DEFAULT_DISK_GIB, M34_MAX_DISK_GIB, M34_MAX_RAM_MIB,
    M34_MAX_VCPUS, ResourceCaps, TestIsolationConfig, TestIsolationError, TestIsolationPlan,
    guest_capacity_requirement, host_storage_budget, validate_guest_capacity,
    validate_host_storage_available,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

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

fn write_capacity_log(test_name: &str, body: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let root = workspace_root().join("target/test-logs/ah-harness-vm-capacity");
    fs::create_dir_all(&root).expect("create capacity log root");
    let path = root.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
    fs::write(&path, body).expect("write unique capacity log");
    path
}

/// Per-host-class cap profiles, mirrored from
/// `specs/Public/AH-Test-Resource-Profile.md`'s "Per-host-class cap
/// defaults" table. The library-level enforcement contract is that
/// every profile sits at or below the M34 ceiling.
fn host_class_profiles() -> Vec<(&'static str, ResourceCaps)> {
    vec![
        (
            "laptop-focused",
            ResourceCaps::new(2, 4 * 1024, M34_BASE_IMAGE_DISK_GIB),
        ),
        (
            "workstation",
            ResourceCaps::new(M34_MAX_VCPUS, M34_MAX_RAM_MIB, M34_MAX_DISK_GIB),
        ),
        // The server disk profile stays at the measured bounded ceiling.
        // CPU/RAM may be raised only in a separately measured change.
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
        let mut config = TestIsolationConfig {
            caps: caps.clone(),
            host_fs: HostFsExposure::MutagenOnly,
            ..TestIsolationConfig::new(ws.path())
        };
        if label == "laptop-focused" {
            config.crate_selector = Some("ah-harness-vm".to_string());
        }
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

#[test]
fn workstation_disk_default_and_ceiling_propagate_without_clamping() {
    let ws = tempfile::tempdir().expect("tmpdir");
    let config = TestIsolationConfig::new(ws.path());
    let log_path = write_capacity_log(
        "default-propagation",
        &format!(
            "default={} minimum={} ceiling={}\n",
            config.caps.disk_gib, FULL_SUITE_MIN_DISK_GIB, M34_MAX_DISK_GIB
        ),
    );
    assert_eq!(
        config.caps.disk_gib,
        M34_DEFAULT_DISK_GIB,
        "default must propagate to the workstation profile; full log: {}",
        log_path.display()
    );
    assert_eq!(
        M34_DEFAULT_DISK_GIB,
        320,
        "full log: {}",
        log_path.display()
    );
    assert_eq!(
        FULL_SUITE_MIN_DISK_GIB,
        320,
        "full log: {}",
        log_path.display()
    );
    assert_eq!(M34_MAX_DISK_GIB, 320, "full log: {}", log_path.display());

    let below = TestIsolationConfig {
        caps: ResourceCaps::new(M34_MAX_VCPUS, M34_MAX_RAM_MIB, 319),
        ..TestIsolationConfig::new(ws.path())
    };
    assert!(
        matches!(
            TestIsolationPlan::validate(below),
            Err(TestIsolationError::DiskProfileTooSmall { .. })
        ),
        "a full-suite request below the measured profile must fail; full log: {}",
        log_path.display()
    );

    let above = TestIsolationConfig {
        caps: ResourceCaps::new(M34_MAX_VCPUS, M34_MAX_RAM_MIB, 321),
        ..TestIsolationConfig::new(ws.path())
    };
    assert!(
        matches!(
            TestIsolationPlan::validate(above),
            Err(TestIsolationError::ResourceCapsExceeded { .. })
        ),
        "a request above the bounded ceiling must fail; full log: {}",
        log_path.display()
    );
}

#[test]
fn host_free_space_guard_accepts_exact_boundary_and_rejects_one_byte_less() {
    let gib = 1024_u64 * 1024 * 1024;
    let budget = HostStorageBudget {
        expected_growth_bytes: FULL_SUITE_EXPECTED_HOST_GROWTH_GIB * gib,
        reserve_bytes: 64 * gib,
    };
    let required = budget.required_available_bytes();
    let log_path = write_capacity_log(
        "host-free-space-boundary",
        &format!(
            "expected_growth={} reserve={} required={}\n",
            budget.expected_growth_bytes, budget.reserve_bytes, required
        ),
    );
    validate_host_storage_available(required, budget).unwrap_or_else(|error| {
        panic!(
            "exact host boundary must pass: {error}; full log: {}",
            log_path.display()
        )
    });
    let error = validate_host_storage_available(required - 1, budget)
        .expect_err("one byte below the host budget must fail");
    assert_eq!(
        error.required_bytes,
        required,
        "full log: {}",
        log_path.display()
    );
    assert_eq!(
        error.available_bytes,
        required - 1,
        "full log: {}",
        log_path.display()
    );
}

#[test]
fn guest_preflight_accepts_exact_boundaries_and_rejects_each_shortfall() {
    let gib = 1024_u64 * 1024 * 1024;
    let requirement = GuestCapacityRequirement {
        min_total_bytes: FULL_SUITE_MIN_TOTAL_GIB * gib,
        min_free_bytes: FULL_SUITE_MIN_FREE_GIB * gib,
    };
    let log_path = write_capacity_log(
        "guest-preflight-boundary",
        &format!(
            "minimum_total={} minimum_free={}\n",
            requirement.min_total_bytes, requirement.min_free_bytes
        ),
    );
    validate_guest_capacity(
        requirement.min_total_bytes,
        requirement.min_free_bytes,
        requirement,
    )
    .unwrap_or_else(|error| {
        panic!(
            "exact guest boundary must pass: {error}; full log: {}",
            log_path.display()
        )
    });
    assert!(
        validate_guest_capacity(
            requirement.min_total_bytes - 1,
            requirement.min_free_bytes,
            requirement,
        )
        .is_err(),
        "total-capacity shortfall must fail; full log: {}",
        log_path.display()
    );
    assert!(
        validate_guest_capacity(
            requirement.min_total_bytes,
            requirement.min_free_bytes - 1,
            requirement,
        )
        .is_err(),
        "free-capacity shortfall must fail; full log: {}",
        log_path.display()
    );
}

#[test]
fn full_suite_budget_uses_expected_physical_growth_not_virtual_maximum() {
    let ws = tempfile::tempdir().expect("tmpdir");
    let config = TestIsolationConfig::new(ws.path());
    let budget = host_storage_budget(&config);
    let guest = guest_capacity_requirement(&config);
    let virtual_bytes = u64::from(config.caps.disk_gib) * 1024 * 1024 * 1024;
    let log_path = write_capacity_log(
        "physical-growth-budget",
        &format!(
            "virtual={} expected_growth={} reserve={} guest_total={} guest_free={}\n",
            virtual_bytes,
            budget.expected_growth_bytes,
            budget.reserve_bytes,
            guest.min_total_bytes,
            guest.min_free_bytes
        ),
    );
    assert!(
        budget.expected_growth_bytes < virtual_bytes,
        "sparse qcow2 guard must not require physical free space equal to the virtual maximum; full log: {}",
        log_path.display()
    );
    assert_eq!(
        budget.expected_growth_bytes,
        FULL_SUITE_EXPECTED_HOST_GROWTH_GIB * 1024 * 1024 * 1024,
        "full log: {}",
        log_path.display()
    );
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
    assert_block_contains(block, "diskSize = ahTestVmBaseDiskSize;", &recipe_path);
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
        recipe.contains("export AH_TEST_GUEST_DISK_MIB=${toString ahTestVmRuntimeDiskMiB}"),
        "{} must publish the runtime overlay size rather than the reusable base size",
        recipe_path.display()
    );
    assert!(
        recipe.contains("ahTestVmBaseDiskSize = \"160G\";")
            && recipe.contains("ahTestVmRuntimeDiskMiB = 327680;"),
        "{} must keep the sparse base layer distinct from the bounded 320 GiB runtime profile",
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
            && recipe.contains("qemu-img resize -f qcow2 \"$out/disk.qcow2\" ${ahTestVmBaseDiskSize}")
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
        recipe.contains("cloudInitUserData = pkgs.writeText")
            && recipe.contains("cp ${cloudInitUserData} \"$user_data\"")
            && recipe.contains("sed -i \"s|@SSH_PUBLIC_KEY@|$ssh_public_key|\" \"$user_data\"")
            && recipe.contains("cp \"$user_data\" \"$out/cloud-init/user-data\""),
        "{} must render cloud-init as an immutable Nix input before substituting the SSH key, without evaluating guest shell substitutions during the image build",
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
    let configuration_path = workspace_root()
        .join("nix")
        .join("vm-recipes")
        .join("ah-test-guest")
        .join("configuration.nix");
    let configuration = std::fs::read_to_string(&configuration_path)
        .unwrap_or_else(|e| panic!("read {}: {}", configuration_path.display(), e));

    assert!(
        recipe.contains("diskSizeMiB ? 163840"),
        "{} must retain the reusable 160 GiB sparse base layer",
        recipe_path.display()
    );
    assert!(
        recipe.contains("export AH_TEST_GUEST_DISK_MIB=327680"),
        "{} must expose the bounded 320 GiB runtime profile inside the guest",
        recipe_path.display()
    );
    assert!(
        configuration.contains("defaultDiskSizeMiB = 163840;")
            && configuration.contains("defaultRuntimeDiskSizeMiB = 327680;")
            && configuration
                .contains("AH_TEST_GUEST_DISK_MIB = toString defaultRuntimeDiskSizeMiB;")
            && configuration.contains("base_disk_mib_default: ${toString defaultDiskSizeMiB}")
            && configuration.contains("disk_mib_default: ${toString defaultRuntimeDiskSizeMiB}"),
        "{} must keep reusable image size separate from the runtime overlay profile",
        configuration_path.display()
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
        readme.contains("| Disk     | 320 GiB")
            && readme.contains("160 GiB base layer")
            && readme.contains("224 GiB")
            && readme.contains("64 GiB reserve"),
        "{} must document virtual size, sparse base, expected growth, and host reserve",
        readme_path.display()
    );
}
