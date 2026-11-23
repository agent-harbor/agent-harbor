// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_NONCE: AtomicU64 = AtomicU64::new(0);

#[test]
fn verify_packaging_spec_describes_installed_version_activation() {
    let mut log = TestLog::new("verify_packaging_spec_describes_installed_version_activation");
    let packaging = read_repo("specs/Packaging.md", &log);

    let activation = markdown_section(&packaging, "### Installed Version Activation Model")
        .expect("Packaging.md must have Installed Version Activation Model section");
    writeln!(log.file, "activation_section_bytes={}", activation.len()).expect("write log");

    assert_all_present(
        "Packaging.md installed-version activation section",
        &activation,
        &[
            "The package/daemon boundary is an **installed version**",
            "Managed installed version",
            "External immutable installed version",
            "ah server activate-installed-version",
            "--installed-version-dir <PATH>",
            "--activation-store <PATH>",
            "--storage-mode <managed|external-immutable>",
            "--runtime-channel <NAME>",
            "--version-id <ID>",
            "--runtime-pin <PATH>",
            "does not copy package files",
            "responsibility of the package integration",
        ],
        &log,
    );

    let canonical_rows = markdown_table_after(&packaging, "### Canonical Locations", &log);
    assert_table_headers(
        "Packaging.md Canonical Locations",
        &canonical_rows,
        &[
            "Channel",
            "Package source",
            "Activation store",
            "Current launcher",
        ],
        &log,
    );
    let canonical_by_channel = table_by_first_column(&canonical_rows);
    let expected_channels = [
        "Nix profile/home-manager",
        "Linux native packages",
        "Portable tarball",
        "macOS DMG/cask",
        "Homebrew formula",
        "Windows NSIS/MSI",
    ];
    for channel in expected_channels {
        assert!(
            canonical_by_channel.contains_key(channel),
            "Packaging.md Canonical Locations table is missing `{channel}`; rows={:?}; {}",
            canonical_by_channel.keys().collect::<Vec<_>>(),
            log.failure_hint()
        );
    }

    assert_row_mentions(
        &canonical_by_channel,
        "Nix profile/home-manager",
        &["/nix/store", "GC root", "Profile `bin/ah`"],
        &log,
    );
    assert_row_mentions(
        &canonical_by_channel,
        "Linux native packages",
        &[
            "/usr/lib/agent-harbor/pkg/<version>/",
            "/var/lib/agent-harbor/versions/<version>/",
            "/usr/bin/ah",
        ],
        &log,
    );
    // The hot-upgrade "Linux AppImage" activation channel was retired on
    // 2026-11-18 (BPP-M2n): no release ever shipped a CLI AppImage, and the
    // Electron desktop app's AppImage creates no side-by-side root. The table
    // must not list it, and the section must say why it is absent, so a
    // reader looking for a Linux install without a package manager is sent
    // to the portable tarball row instead.
    assert!(
        !canonical_by_channel.contains_key("Linux AppImage"),
        "Packaging.md Canonical Locations still lists `Linux AppImage`; the channel was retired on 2026-11-18; rows={:?}; {}",
        canonical_by_channel.keys().collect::<Vec<_>>(),
        log.failure_hint()
    );
    let canonical_section = markdown_section(&packaging, "### Canonical Locations")
        .expect("Packaging.md must have Canonical Locations section");
    assert_all_present(
        "Packaging.md Canonical Locations AppImage retirement paragraph",
        &canonical_section,
        &[
            "Linux has no AppImage row.",
            "No release ever shipped a CLI AppImage",
            "retired the channel on 2026-11-18 (Zahary Karadjov)",
            "The Electron desktop app's AppImage is not an installed-version activation channel either",
            "A Linux install without a package manager uses the portable tarball row.",
        ],
        &log,
    );
    assert_row_mentions(
        &canonical_by_channel,
        "Portable tarball",
        &[
            "side-by-side extracted tarball directory",
            "Same external immutable directory",
            "Stable `ah` launcher",
            "activation-store `current`",
        ],
        &log,
    );
    assert_row_mentions(
        &canonical_by_channel,
        "macOS DMG/cask",
        &[
            "/Applications/Agent Harbor.app/Contents/Resources/",
            "Application Support/Agent Harbor/versions/<version>/",
            "privileged/versions/<version>",
        ],
        &log,
    );
    assert_row_mentions(
        &canonical_by_channel,
        "Windows NSIS/MSI",
        &[
            "%ProgramData%\\\\Agent Harbor\\\\versions\\\\<version>\\\\",
            "%LOCALAPPDATA%\\\\Agent Harbor\\\\versions\\\\<version>\\\\",
            "Stable `ah.exe` launcher",
        ],
        &log,
    );
    // The end-user Docker image is discontinued (Packaging.md, "Discontinued:
    // the Docker image"; approved by Zahary Karadjov, 2026-11-21), so it is
    // no activation channel and has no Canonical Locations row.
    assert!(
        !canonical_by_channel.contains_key("Docker image"),
        "Packaging.md Canonical Locations still lists the discontinued `Docker image`; rows={:?}; {}",
        canonical_by_channel.keys().collect::<Vec<_>>(),
        log.failure_hint()
    );

    let procedure = markdown_section(&packaging, "### Activation Procedure")
        .expect("Packaging.md must have Activation Procedure section");
    assert_all_present(
        "Packaging.md Activation Procedure",
        &procedure,
        &[
            "Stage the new payload",
            "Verify signatures, checksums, executable bits, code-signing metadata",
            "rename the staged directory into",
            "Call `ah server activate-installed-version`",
            "Leave older activation directories in place",
            "This lets Nix, Homebrew, tarball, macOS, and Windows",
        ],
        &log,
    );
    assert_all_absent(
        "Packaging.md Activation Procedure after the AppImage channel retirement",
        &procedure,
        &["Homebrew, AppImage, tarball"],
        &log,
    );

    // A5: the Packaged Component Upgrade Stance splits the old "Portable
    // tarball and AppImage" row. The portable row keeps the side-by-side
    // guarantee; the Electron AppImage row claims no hot upgrade.
    let stance_rows =
        markdown_table_after(&packaging, "### Packaged Component Upgrade Stance", &log);
    let stance_by_component = table_by_first_column(&stance_rows);
    assert!(
        !stance_by_component.contains_key("Portable tarball and AppImage"),
        "Packaging.md Packaged Component Upgrade Stance still has the combined `Portable tarball and AppImage` row; rows={:?}; {}",
        stance_by_component.keys().collect::<Vec<_>>(),
        log.failure_hint()
    );
    assert_row_mentions(
        &stance_by_component,
        "Portable tarball",
        &[
            "User-managed extracted path",
            "Hot upgrade requires user-managed side-by-side extraction/current pointer roots.",
            "Overwriting an extracted live directory voids the guarantee.",
        ],
        &log,
    );
    assert_row_mentions(
        &stance_by_component,
        "Electron Linux AppImage",
        &[
            "Electron Linux release artifact",
            "Not an installed-version activation channel",
            "no hot upgrade is claimed",
        ],
        &log,
    );
}

#[test]
fn verify_cli_spec_describes_activate_installed_version() {
    let log = TestLog::new("verify_cli_spec_describes_activate_installed_version");
    let cli = read_repo("specs/CLI/server.md", &log);
    let activation_area = markdown_section(&cli, "## Package Hooks and Version Activation")
        .expect("server.md must have daemon activation package-hooks section");
    let section = markdown_section(&cli, "### ah server activate-installed-version")
        .expect("server.md must have ah server activate-installed-version section");

    assert_all_present(
        "server.md daemon activation area",
        &activation_area,
        &[
            "package-manager-neutral",
            "boundary",
            "installed Agent Harbor version",
            "activation-store metadata",
            "handoff",
            "does **not** understand how a package manager stages, pins, or garbage-collects",
        ],
        &log,
    );

    assert_all_present(
        "server.md activate-installed-version section",
        &section,
        &[
            "ah server activate-installed-version [OPTIONS]",
            "installed Agent Harbor version",
            "hot-upgrade handoff",
            "DESCRIPTION",
            "OPTIONS",
            "ARGUMENTS",
            "Examples",
            "None.",
        ],
        &log,
    );

    let options = parse_cli_options(&section);
    let expected_options = BTreeMap::from([
        (
            "--installed-version-dir",
            vec!["<PATH>", "Complete Agent Harbor version directory"],
        ),
        ("--activation-store", vec!["<PATH>", "AH_ACTIVATION_STORE"]),
        (
            "--storage-mode",
            vec![
                "<managed|external-immutable>",
                "managed",
                "external-immutable",
            ],
        ),
        ("--version-id", vec!["<ID>", "Required for", "managed"]),
        (
            "--runtime-channel",
            vec![
                "<NAME>",
                "nix",
                "native-linux",
                "portable-linux",
                "homebrew",
                "macos-app",
                "windows-msi",
                // `parse_cli_options` joins continuation lines without a
                // separator, so these terms stay within one source line.
                "recorded as a label",
                "retired on 2026-11-18",
                "means nothing more",
            ],
        ),
        (
            "--daemon-bin",
            vec!["<PATH>", "<installed-version-dir>/bin/ah"],
        ),
        ("--runtime-pin", vec!["<PATH>", "Nix", "GC root"]),
        ("--pid-file", vec!["<PATH>", "Hidden package/test override"]),
        (
            "--control-sock",
            vec!["<PATH>", "Hidden package/test override"],
        ),
    ]);

    assert_eq!(
        options.keys().collect::<Vec<_>>(),
        expected_options.keys().collect::<Vec<_>>(),
        "CLI.md activate-installed-version options drifted; parsed options={options:#?}; {}",
        log.failure_hint()
    );
    for (option, required_terms) in expected_options {
        let line = options
            .get(option)
            .unwrap_or_else(|| panic!("missing option `{option}`; {}", log.failure_hint()));
        for term in required_terms {
            assert!(
                line.contains(term),
                "CLI.md option `{option}` must mention `{term}`; line={line:?}; {}",
                log.failure_hint()
            );
        }
    }

    let runtime_channel = options
        .get("--runtime-channel")
        .expect("--runtime-channel option was checked above");
    assert!(
        !runtime_channel.contains("`appimage`, `homebrew`"),
        "CLI.md `--runtime-channel` must not list the retired `appimage` channel among the installer families; line={runtime_channel:?}; {}",
        log.failure_hint()
    );

    assert_all_present(
        "CLI.md examples",
        &activation_area,
        &[
            "--storage-mode external-immutable",
            "--runtime-channel nix",
            "--runtime-pin",
            "--storage-mode managed",
            "--version-id 1.2.3",
            "--runtime-channel native-linux",
            "--runtime-channel portable-linux",
        ],
        &log,
    );
    // The retired Linux AppImage channel keeps no example: the option text
    // records that `appimage` is still accepted as a label, but the examples
    // must not offer it as an installation recipe.
    assert_all_absent(
        "CLI.md examples after the AppImage channel retirement",
        &activation_area,
        &["--runtime-channel appimage", "# Linux AppImage"],
        &log,
    );
}

#[test]
fn verify_current_state_gap_matrix_is_complete() {
    let log = TestLog::new("verify_current_state_gap_matrix_is_complete");
    let milestones = read_repo(
        "milestones/Installed-Version-Activation.milestones.org",
        &log,
    );
    let m0 = org_milestone_section(&milestones, "M0")
        .expect("Installed-Version-Activation.milestones.org must contain M0");
    assert!(
        m0.contains(":status: completed"),
        "M0 must be marked completed after verification passes; {}",
        log.failure_hint()
    );

    let verification_entries = parse_verification_entries(m0);
    let verification_names: BTreeSet<_> = verification_entries.keys().copied().collect();
    let expected_m0_tests = BTreeSet::from([
        "verify_packaging_spec_describes_installed_version_activation",
        "verify_cli_spec_describes_activate_installed_version",
        "verify_current_state_gap_matrix_is_complete",
        "verify_every_planned_package_family_has_vm_or_container_release_gate",
    ]);
    assert_eq!(
        verification_names,
        expected_m0_tests,
        "M0 Verification list must match the automated tests exactly; {}",
        log.failure_hint()
    );
    for (name, entry) in verification_entries {
        assert_eq!(
            entry.status,
            "completed",
            "M0 verification `{name}` must be marked completed; {}",
            log.failure_hint()
        );
    }

    let matrix = org_table_after(m0, "Detailed survey", &log);
    assert_table_headers(
        "M0 current-state gap matrix",
        &matrix,
        &[
            "Area",
            "Current implementation",
            "Existing coverage",
            "Required gap owner",
        ],
        &log,
    );
    let matrix_by_area = table_by_first_column(&matrix);

    let required_rows = [
        MatrixRequirement {
            area: "Generic activation CLI",
            current_terms: &["`ah daemon activate-root`", "external immutable roots"],
            coverage_terms: &["daemon_nix_activation.rs"],
            owner_terms: &["M1", "`activate-installed-version`"],
        },
        MatrixRequirement {
            area: "Activation store",
            current_terms: &[
                "staged managed versions",
                "external immutable roots",
                "live references",
            ],
            coverage_terms: &["m2_hot_upgrade_contracts.rs", "m6_cleanup_gate.rs"],
            owner_terms: &["M1-M6", "real package managers"],
        },
        MatrixRequirement {
            area: "Daemon live references",
            current_terms: &["`ah daemon serve`", "immutable daemon live reference"],
            coverage_terms: &["activation-store tests", "daemon handoff tests"],
            owner_terms: &["M1", "M2-M6"],
        },
        MatrixRequirement {
            area: "Session runner live references",
            current_terms: &["`ah agent record`", "runner manifests", "live references"],
            coverage_terms: &["runner cleanup blockers", "Nix runner GC roots"],
            owner_terms: &["M2-M6", "real packaged runners"],
        },
        MatrixRequirement {
            area: "In-repo Nix flake package",
            current_terms: &["`nix/packages.nix`", "GC roots", "runtime metadata"],
            coverage_terms: &["daemon_nix_activation.rs"],
            owner_terms: &["M2", "Home Manager/NixOS/nix-darwin/nixpkgs switch flows"],
        },
        MatrixRequirement {
            area: "Home Manager module",
            current_terms: &["`nix/home-manager-module.nix`", "`activate-root`"],
            coverage_terms: &["daemon_nix_activation.rs"],
            owner_terms: &["M2", "Docker/Incus", "nix-darwin", "nixpkgs fork"],
        },
        MatrixRequirement {
            area: "NixOS modules",
            current_terms: &[
                "NixOS VM tests",
                "not an Agent Harbor hot-upgrade switch test",
            ],
            coverage_terms: &["`nix/nixos-modules/tests`"],
            owner_terms: &["M2", "NixOS VM or Incus system-container switch test"],
        },
        MatrixRequirement {
            area: "agent-harbor/nixpkgs fork",
            current_terms: &[
                "`agent-harbor` branch",
                "`pkgs/by-name/ag/agent-harbor/package.nix`",
                "`pkgs/by-name/ag/agent-harbor/update.sh`",
                "`nixos/modules/services/misc/agent-harbor.nix`",
                "`ExecStart = ${cfg.package}/bin/ah-fs-snapshots-daemon ...`",
            ],
            coverage_terms: &["No smooth-upgrade tests"],
            owner_terms: &[
                "M2",
                "wrapper",
                "activation command invocation",
                "GC-root orchestration",
            ],
        },
        MatrixRequirement {
            area: "Native Linux nFPM packages",
            current_terms: &[
                "nFPM",
                "/usr/lib/agent-harbor/pkg/${VERSION}",
                "postinstall.sh",
                "preremove.sh",
            ],
            coverage_terms: &[
                "m5_platform_package_matrix.rs",
                "scripts/verify-*-install.sh",
            ],
            owner_terms: &["M3", "dpkg", "rpm/dnf", "apk", "pacman"],
        },
        MatrixRequirement {
            area: "Native Linux repositories and install script",
            current_terms: &[
                "Repository/install-script tests",
                "install-time command availability",
            ],
            coverage_terms: &[
                "scripts/verify-install-script-e2e.sh",
                "tests/nix-install-test/docker-test.sh",
            ],
            owner_terms: &["M3/M6", "N to N+1 upgrades"],
        },
        MatrixRequirement {
            area: "Homebrew formula",
            current_terms: &["Cellar prefix", "does not stage an activation store"],
            coverage_terms: &["Formula verification", "Homebrew-like roots"],
            owner_terms: &["M4", "macOS VM or disposable host"],
        },
        MatrixRequirement {
            area: "Homebrew cask and install-native path",
            current_terms: &["cask exposes `ah-launcher`", "install/install-native.sh"],
            coverage_terms: &["m5_platform_package_matrix.rs"],
            owner_terms: &["M4", "LaunchAgent/LaunchDaemon evidence"],
        },
        MatrixRequirement {
            area: "macOS Electron app and privileged daemon",
            current_terms: &[
                "electron-builder.yml",
                "LaunchDaemon plist",
                "ah-fs-snapshots-daemon",
            ],
            coverage_terms: &[
                "m5_platform_package_matrix.rs",
                "macOS signing/bundle Just targets",
            ],
            owner_terms: &["M4", "stable launchers", "root-owned activation store"],
        },
        MatrixRequirement {
            area: "Windows Electron installers",
            current_terms: &[
                "NSIS/MSI",
                "WinFsp",
                "ProgramData/LocalAppData activation hook",
            ],
            coverage_terms: &[
                "windows_packaging_contract_tests.rs",
                "m5_platform_package_matrix.rs",
            ],
            owner_terms: &["M5", "locked EXE/DLL/model files"],
        },
        MatrixRequirement {
            area: "Docker deployment",
            current_terms: &[
                "rolling-replacement",
                "not an in-place hot-upgrade package family",
            ],
            coverage_terms: &["Docker boundary"],
            owner_terms: &["M6", "Linux package test guests"],
        },
        MatrixRequirement {
            area: "Portable tarball",
            current_terms: &[
                "Side-by-side extraction/current-pointer",
                "outside the guarantee",
            ],
            coverage_terms: &["side-by-side cleanup behavior"],
            owner_terms: &["M3/M7", "overwrite-in-place"],
        },
        MatrixRequirement {
            area: "Prepared Linux guests",
            current_terms: &[
                "Docker install scripts",
                "Incus",
                "no package-upgrade guest driver",
            ],
            coverage_terms: &["tests/fleet-container-harness"],
            owner_terms: &["M6", "base-image recipes", "lease/queue/quarantine"],
        },
        MatrixRequirement {
            area: "Prepared macOS/Windows guests",
            current_terms: &[
                "nix/vm-recipes/default.nix",
                "no smooth-upgrade VM pool harness",
            ],
            coverage_terms: &["VM recipe docs", "Nix outputs"],
            owner_terms: &["M4-M6", "base snapshots", "evidence extraction"],
        },
        MatrixRequirement {
            area: "Release gate",
            current_terms: &["no single gate proves all developed package artifacts"],
            coverage_terms: &["just test-rust", "just lint-rust", "prek run"],
            owner_terms: &["M6/M7", "real managers/installers"],
        },
    ];

    assert_eq!(
        matrix_by_area.len(),
        required_rows.len(),
        "M0 current-state gap matrix must contain only the reviewed rows; rows={:?}; {}",
        matrix_by_area.keys().collect::<Vec<_>>(),
        log.failure_hint()
    );
    for requirement in required_rows {
        assert_matrix_requirement(&matrix_by_area, requirement, &log);
    }
}

#[test]
fn verify_every_planned_package_family_has_vm_or_container_release_gate() {
    let log = TestLog::new("verify_every_planned_package_family_has_vm_or_container_release_gate");
    let milestones = read_repo(
        "milestones/Installed-Version-Activation.milestones.org",
        &log,
    );

    let planned_gates = [
        ReleaseGateRequirement {
            family: "Nix Home Manager",
            milestone: "M2",
            test_name: "container_nix_home_manager_switch_preserves_live_sessions",
            description_terms: &[
                "Home Manager switch",
                "Docker or Incus Linux container",
                "live runners survive",
            ],
        },
        ReleaseGateRequirement {
            family: "NixOS system package",
            milestone: "M2",
            test_name: "system_nixos_rebuild_switch_preserves_live_sessions",
            description_terms: &[
                "switch-to-configuration switch",
                "NixOS VM",
                "without killing live sessions",
            ],
        },
        ReleaseGateRequirement {
            family: "agent-harbor/nixpkgs fork",
            milestone: "M2",
            test_name: "nixpkgs_package_exports_same_activation_contract",
            description_terms: &[
                "nixpkgs fork package",
                "same activation behavior",
                "in-repo flake",
            ],
        },
        ReleaseGateRequirement {
            family: "Debian native Linux",
            milestone: "M3",
            test_name: "container_native_linux_deb_upgrade_preserves_live_sessions",
            description_terms: &[
                "dpkg or apt",
                "Ubuntu or Debian container",
                "live sessions survive",
            ],
        },
        ReleaseGateRequirement {
            family: "RPM native Linux",
            milestone: "M3",
            test_name: "container_native_linux_rpm_upgrade_preserves_live_sessions",
            description_terms: &["rpm or dnf", "Fedora-family container", "live sessions"],
        },
        ReleaseGateRequirement {
            family: "APK and pacman native Linux",
            milestone: "M3",
            test_name: "container_native_linux_apk_and_pacman_upgrade_hooks_are_safe",
            description_terms: &[
                "Alpine and Arch container upgrades",
                "activate N+1",
                "live daemon or runner processes",
            ],
        },
        ReleaseGateRequirement {
            family: "Homebrew",
            milestone: "M4",
            test_name: "vm_macos_homebrew_upgrade_preserves_live_sessions",
            description_terms: &[
                "Homebrew formula or cask upgrade",
                "macOS VM or dedicated macOS test host",
                "live runners survive",
            ],
        },
        ReleaseGateRequirement {
            family: "macOS app bundle",
            milestone: "M4",
            test_name: "vm_macos_app_bundle_upgrade_preserves_privileged_payloads",
            description_terms: &[
                "app bundle",
                "macOS VM or dedicated macOS test host",
                "privileged activation payloads",
            ],
        },
        ReleaseGateRequirement {
            family: "Windows NSIS",
            milestone: "M5",
            test_name: "vm_windows_nsis_upgrade_preserves_live_sessions",
            description_terms: &["NSIS", "Windows VM", "locked DLLs survive"],
        },
        ReleaseGateRequirement {
            family: "Windows MSI",
            milestone: "M5",
            test_name: "vm_windows_msi_upgrade_preserves_live_sessions",
            description_terms: &[
                "MSI",
                "Windows VM",
                "Restart Manager does not terminate live work",
            ],
        },
        ReleaseGateRequirement {
            family: "Cross-package release matrix",
            milestone: "M6",
            test_name: "container_vm_package_upgrade_matrix_uses_real_package_managers",
            description_terms: &[
                "dpkg/rpm/apk/pacman/Homebrew/NSIS/MSI/Nix",
                "local-only simulators",
            ],
        },
        ReleaseGateRequirement {
            family: "Prepared guest base artifacts",
            milestone: "M6",
            test_name: "prepared_guest_runs_start_from_base_artifact_and_cleanup",
            description_terms: &[
                "Docker image",
                "Incus snapshot",
                "VM snapshot",
                "host profile",
            ],
        },
    ];

    for gate in planned_gates {
        let section = org_milestone_section(&milestones, gate.milestone)
            .unwrap_or_else(|| panic!("missing {}; {}", gate.milestone, log.failure_hint()));
        let verifications = parse_verification_entries(section);
        let entry = verifications.get(gate.test_name).unwrap_or_else(|| {
            panic!(
                "{} release gate `{}` is missing from {}; entries={:?}; {}",
                gate.family,
                gate.test_name,
                gate.milestone,
                verifications.keys().collect::<Vec<_>>(),
                log.failure_hint()
            )
        });
        for term in gate.description_terms {
            assert!(
                entry.description.contains(term),
                "{} release gate `{}` must mention `{term}`; description={:?}; {}",
                gate.family,
                gate.test_name,
                entry.description,
                log.failure_hint()
            );
        }
    }

    let m3 = org_milestone_section(&milestones, "M3").expect("M3 must exist");
    let m3_verifications = parse_verification_entries(m3);
    // The Linux AppImage activation channel was retired on 2026-11-18 by the
    // operator's decision (BPP-M2n). Its three completed proofs leave M3's
    // Verification list, because the milestone lint has no `retired` status
    // and their recipes no longer exist, and move into a retirement record in
    // M3's body. Completed history stays readable: the record must keep each
    // proof's name, recipe and the evidence terms it was accepted on.
    let m3_verification_list =
        org_subsection(m3, "*** Verification").expect("M3 must have a Verification subsection");
    let retired_appimage_proofs = org_text_between(
        m3,
        "Retired: the Linux AppImage proofs. Until 2026-11-18",
        "The external-immutable activation contract they exercised stays covered",
    )
    .unwrap_or_else(|| {
        panic!(
            "M3 must record the retired Linux AppImage proofs in a paragraph that starts `Retired: the Linux AppImage proofs. Until 2026-11-18`; {}",
            log.failure_hint()
        )
    });
    let retired_proofs: [(&str, &[&str]); 3] = [
        (
            "appimage_linux_upgrade_preserves_live_sessions",
            &[
                "`just test-appimage-linux-upgrade`",
                "`nix bundle --bundler .#toAppImageNS .#agent-harbor`",
                "side-by-side AppImage roots",
                "`--runtime-channel appimage`",
                "runner live references rooted at AppImage roots",
                "not-managed cleanup without deleting the user-owned AppImage roots",
            ],
        ),
        (
            "appimage_linux_rollback_upgrade_preserves_old_generation",
            &[
                "`just test-appimage-linux-rollback-upgrade`",
                "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
                "current metadata remains on N",
                "daemon PID/version remain on N",
                "post-failure runner",
                "old and post-failure runners remain rooted at N",
                "new runners use N+1",
                "not-managed cleanup",
            ],
        ),
        (
            "appimage_linux_post_takeover_rollback_upgrade_restores_previous_daemon",
            &[
                "`just test-appimage-linux-post-takeover-rollback-upgrade`",
                "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
                "successor daemon takeover",
                "daemon rollback success",
                "current metadata remains on N",
                "restored to N from a new live process",
                "post-failure runner",
                "old and post-failure runners remain rooted at N",
                "new runners use N+1",
                "not-managed cleanup",
            ],
        ),
    ];
    for (test_name, evidence_terms) in retired_proofs {
        assert!(
            !m3_verifications.contains_key(test_name) && !m3_verification_list.contains(test_name),
            "M3 Verification still lists the retired Linux AppImage proof `{test_name}`; it must move to the \"Retired: the Linux AppImage proofs\" record; {}",
            log.failure_hint()
        );
        assert!(
            retired_appimage_proofs.contains(&format!("- {test_name}")),
            "M3's \"Retired: the Linux AppImage proofs\" record must list `{test_name}`; record={retired_appimage_proofs:?}; {}",
            log.failure_hint()
        );
        let entry = retired_list_item(retired_appimage_proofs, test_name)
            .expect("retired list item exists after the check above");
        assert!(
            normalize_whitespace(entry).contains(&format!("{test_name}: completed;")),
            "M3 retired AppImage proof `{test_name}` must keep its completed status; entry={entry:?}; {}",
            log.failure_hint()
        );
        assert_all_present(
            &format!("M3 retired AppImage proof `{test_name}`"),
            entry,
            evidence_terms,
            &log,
        );
    }
    assert_all_present(
        "M3 Linux AppImage retirement record",
        retired_appimage_proofs,
        &[
            "Zahary Karadjov",
            "2026-11-18",
            "BPP-M2n",
            "no release ever shipped a CLI AppImage",
            "`packaging/appimage/ah-launcher`",
        ],
        &log,
    );
    assert_all_present(
        "M3 intro after the AppImage channel retirement",
        m3,
        &[
            "Wire DEB, RPM, APK, Arch, and tarball packaging to",
            "was retired on 2026-11-18 by the operator's decision (Zahary Karadjov; BPP-M2n in milestones/2026-11-02-Background-Process-Packaging.milestones.org)",
            "See \"Retired: the Linux AppImage proofs\" below.",
            "Retired 2026-11-18 (operator decision, BPP-M2n): the proof, its recipe and packaging/appimage/ah-launcher were removed.",
        ],
        &log,
    );
    // Nothing in M3 may keep pointing at the deleted launcher or test
    // directory as a live source file, and the AppImage auto-update non-goal
    // no longer describes future work.
    assert_all_absent(
        "M3 after the AppImage channel retirement",
        m3,
        &[
            "Wire DEB, RPM, APK, Arch, AppImage, and tarball",
            "- packaging/appimage/ah-launcher - ",
            "- tests/appimage-linux-upgrade - ",
            "AppImage auto-update, macOS, Windows, package-manager real-adapter",
        ],
        &log,
    );
    assert!(
        !m3.contains("- [ ] Extend native activation coverage to AppImage"),
        "M3 must not list AppImage side-by-side activation as an outstanding Linux activation gap; {}",
        log.failure_hint()
    );
    assert!(
        !m3.contains("AppImage rollback fault injection, macOS"),
        "M3 must not list AppImage rollback fault injection as an outstanding gap; {}",
        log.failure_hint()
    );
    // V2 and V6: the three AppImage deliverables and the three matching
    // outstanding tasks stay checked and are each marked retired.
    let retired_marks = normalize_whitespace(m3)
        .matches("Retired 2026-11-18 (operator decision, BPP-M2n): the proof, its recipe and packaging/appimage/ah-launcher were removed.")
        .count();
    assert!(
        retired_marks >= 6,
        "M3 must mark each of the three AppImage deliverables and the three matching outstanding tasks as retired on 2026-11-18; found {retired_marks} marks; {}",
        log.failure_hint()
    );
    assert_all_present(
        "M3 remaining non-goals",
        m3,
        &["macOS, Windows, package-manager real-adapter", "full M6"],
        &log,
    );

    let m6 = org_milestone_section(&milestones, "M6").expect("M6 must exist");
    let justfile = read_repo("Justfile", &log);
    assert_all_present(
        "Linux package-activation gate Just targets",
        &justfile,
        &[
            "test-linux-package-activation-gate *args:",
            "run-linux-package-activation-gate.sh \"$@\"",
            "test-linux-package-activation-gate-self-test:",
            "run-linux-package-activation-gate.sh --self-test",
        ],
        &log,
    );
    assert_all_present(
        "Prepared guest lease maintenance Just target",
        &justfile,
        &[
            "test-prepared-guest-lease-maintenance:",
            "run-prepared-guest-lease-maintenance-test.sh",
        ],
        &log,
    );
    assert_all_present(
        "Package/prepared log hygiene Just target",
        &justfile,
        &[
            "test-package-test-log-hygiene:",
            "run-package-test-log-hygiene-test.sh",
        ],
        &log,
    );
    assert_all_present(
        "Incus DEB package workload Just targets",
        &justfile,
        &[
            "test-incus-deb-package-base:",
            "prepare-incus-deb-package-base.sh",
            "test-incus-native-linux-deb-upgrade:",
            "run-incus-deb-upgrade-test.sh",
            "test-incus-native-linux-deb-rollback-upgrade:",
            "test-incus-native-linux-deb-post-takeover-rollback-upgrade:",
            "run-incus-deb-rollback-upgrade-test.sh",
        ],
        &log,
    );
    assert_all_present(
        "Incus RPM package workload Just targets",
        &justfile,
        &[
            "test-incus-rpm-package-base:",
            "prepare-incus-rpm-package-base.sh",
            "test-incus-native-linux-rpm-upgrade:",
            "run-incus-rpm-upgrade-test.sh",
            "test-incus-native-linux-rpm-rollback-upgrade:",
            "test-incus-native-linux-rpm-post-takeover-rollback-upgrade:",
            "run-incus-rpm-rollback-upgrade-test.sh",
        ],
        &log,
    );
    assert_all_present(
        "Incus APK package workload Just targets",
        &justfile,
        &[
            "test-incus-apk-package-base:",
            "prepare-incus-apk-package-base.sh",
            "test-incus-native-linux-apk-upgrade:",
            "run-incus-apk-upgrade-test.sh",
            "test-incus-native-linux-apk-rollback-upgrade:",
            "test-incus-native-linux-apk-post-takeover-rollback-upgrade:",
            "AH_INCUS_APK_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication",
            "run-incus-apk-rollback-upgrade-test.sh",
        ],
        &log,
    );
    assert_all_present(
        "Incus Pacman package workload Just targets",
        &justfile,
        &[
            "test-incus-pacman-package-base:",
            "prepare-incus-pacman-package-base.sh",
            "test-incus-native-linux-pacman-upgrade:",
            "run-incus-pacman-upgrade-test.sh",
            "test-incus-native-linux-pacman-rollback-upgrade:",
            "run-incus-pacman-rollback-upgrade-test.sh",
            "test-incus-native-linux-pacman-post-takeover-rollback-upgrade:",
            "AH_INCUS_PACMAN_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication",
        ],
        &log,
    );
    let linux_package_activation_gate_design = read_repo(
        "tests/package-activation-gate/Linux-Package-Activation-Gate-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Linux package-activation gate design",
        &linux_package_activation_gate_design,
        &[
            "release mode: fail closed unless every completed Linux coverage item has",
            "developer mode: record host capabilities and validate supplied evidence where",
            "`release_coverage=true`",
            "`release_coverage=false`",
            "`--run-producers`",
            "native upgrade: `evidence-gate-summary.json`",
            "native rollback: `rollback-evidence-gate-summary.json`",
            "native post-takeover rollback:",
            "`post-takeover-rollback-evidence-gate-summary.json`",
            "`--native-post-takeover-rollback-evidence-dir DIR`",
            "AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_POST_TAKEOVER_ROLLBACK_DIR",
            "portable: `portable-linux-evidence-gate-summary.json` with schema",
            "prepared capabilities: `prepared-guest-capabilities-summary.json`",
            "Docker lifecycle: `assertions.json`",
            "Incus lifecycle: `assertions.json`",
            "Incus snapshot recipe: `prepare-record.json`",
            "Incus package-manager upgrade or rollback workloads",
            "VM restore executors and VM package workloads",
            "macOS or Windows package upgrade workloads",
            "full cross-platform release-gate orchestration",
        ],
        &log,
    );
    let incus_deb_design = read_repo(
        "tests/native-linux-package-upgrade/Incus-DEB-Upgrade-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Incus DEB upgrade design",
        &incus_deb_design,
        &[
            "first real Incus package-manager workload proof",
            "core DEB/apt upgrade path only",
            "real version N and N+1 `.deb` packages",
            "`agent-harbor-fs`",
            "`agent-harbor`",
            "`nfpm-package-set.py`",
            "## The Package Set",
            "`apt`",
            "`ah agent record`",
            "prepared Ubuntu Incus snapshot recipe is a separate maintained artifact",
            "target/test-logs/incus-deb-package-base/<run-id>/",
            "`ah-incus-deb-base-*`",
            "`ah-incus-deb-clone-*`",
            "`ahdeb*`",
            "`AH_INCUS_DEB_IMAGE_REF`",
            "`images:ubuntu/24.04`",
            "AH_INCUS_DEB_BASE_ARTIFACT_ID",
            "AH_INCUS_DEB_NETWORK_NAME",
            "guest network/DNS failure",
            "`run-incus-deb-upgrade-test.sh`",
            "`guest-deb-upgrade-driver.sh`",
            "deletes the clone before reporting success",
            "generated `ahdeb*` networks",
            "RPM/dnf",
            "rollback or post-takeover rollback",
            "`agent-harbor-ai-tools`",
            "VM package workloads",
            "macOS package workloads",
            "Windows package workloads",
            "Linux package release-gate integration",
            "full M6/M7 completion",
        ],
        &log,
    );
    // BPP-M2p (PKG-AREQ10): the CLI-only package is retired, so the design
    // names the agent-harbor package set it now installs, and not it.
    assert_all_absent(
        "Incus DEB upgrade design",
        &incus_deb_design,
        &["agent-harbor-cli"],
        &log,
    );
    let incus_deb_rollback_design = read_repo(
        "tests/native-linux-package-upgrade/Incus-DEB-Rollback-Upgrade-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Incus DEB rollback design",
        &incus_deb_rollback_design,
        &[
            "second real Incus package-manager workload proof",
            "`before-adoption`",
            "`after-successor-before-publication`",
            "real version N and N+1 `.deb` packages",
            "`agent-harbor-fs`",
            "`agent-harbor`",
            "`nfpm-package-set.py`",
            "## The Package Set",
            "production nFPM manifests",
            "real `apt` and `dpkg`",
            "real daemon and real `ah agent record` runner processes",
            "`guest-deb-rollback-upgrade-driver.sh`",
            "`test-incus-deb-package-base`",
            "target/test-logs/incus-deb-package-base/<run-id>/",
            "`ah-incus-deb-base-*`",
            "`ah-incus-deb-clone-*`",
            "`ahdeb*`",
            "`AH_INCUS_DEB_BASE_ENV_FILE`",
            "`prepare-incus-deb-package-base.sh --keep`",
            "`run-incus-deb-rollback-upgrade-test.sh`",
            "disposable Incus clone",
            "AH_DEB_ROLLBACK_UPGRADE_FAULT_MODE=before-adoption",
            "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
            "AH_INCUS_DEB_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication",
            "AH_DEB_ROLLBACK_UPGRADE_FAULT_MODE=after-successor-before-publication",
            "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
            "after the successor N+1 daemon takes",
            "restored to N from a new process",
            "`dpkg --configure -a`",
            "post-failure runner that still resolves to N",
            "new runner resolves to N+1",
            "deletes the disposable clone before success",
            "target/test-logs/incus-native-linux-deb-rollback-upgrade/<run-id>/",
            "target/test-logs/incus-native-linux-deb-post-takeover-rollback-upgrade/<run-id>/",
            "`rollback_fault_mode=before-adoption`",
            "`post_takeover_fault_restored_daemon_from_new_n_process=true`",
            "`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`",
            "pulled guest evidence",
            "generated base/network cleanup",
            "Incus RPM/dnf",
            "APK/apk",
            "Pacman/Arch",
            "Incus `agent-harbor-ai-tools`",
            "real-adapter sessions",
            "VM package workloads",
            "macOS package workloads",
            "Windows package workloads",
            "Linux package release-gate integration",
            "full M6/M7 completion",
        ],
        &log,
    );
    // BPP-M2p (PKG-AREQ10): the CLI-only package is retired, so the design
    // names the agent-harbor package set it now installs, and not it.
    assert_all_absent(
        "Incus DEB rollback design",
        &incus_deb_rollback_design,
        &["agent-harbor-cli"],
        &log,
    );
    let incus_rpm_design = read_repo(
        "tests/native-linux-package-upgrade/Incus-RPM-Upgrade-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Incus RPM upgrade design",
        &incus_rpm_design,
        &[
            "core RPM/dnf upgrade path only",
            "real version N and N+1 `.rpm` packages",
            "`agent-harbor-fs`",
            "`agent-harbor`",
            "`nfpm-package-set.py`",
            "## The Package Set",
            "production nFPM",
            "real `dnf` and `rpm`",
            "`guest-rpm-upgrade-driver.sh`",
            "`prepare-incus-rpm-package-base.sh`",
            "target/test-logs/incus-rpm-package-base/<run-id>/",
            "`images:rockylinux/9`",
            "`ah-incus-rpm-base-*`",
            "`ah-incus-rpm-clone-*`",
            "`ahrpm*`",
            "`createrepo_c`",
            "`file:///opt/agent-harbor-rpm-prereq-repo`",
            "does not depend on guest-side remote dnf metadata",
            "`AH_INCUS_RPM_BASE_ENV_FILE`",
            "`run-incus-rpm-upgrade-test.sh`",
            "package_manager=dnf",
            "old-runner survival",
            "daemon handoff",
            "cleanup refusal/success",
            "no-simulator",
            "RPM rollback or post-takeover rollback",
            "APK/apk",
            "Pacman/Arch",
            "Incus `agent-harbor-ai-tools`",
            "VM package workloads",
            "macOS package workloads",
            "Windows package workloads",
            "full M6/M7 completion",
        ],
        &log,
    );
    // BPP-M2p (PKG-AREQ10): the CLI-only package is retired, so the design
    // names the agent-harbor package set it now installs, and not it.
    assert_all_absent(
        "Incus RPM upgrade design",
        &incus_rpm_design,
        &["agent-harbor-cli"],
        &log,
    );
    let incus_pacman_design = read_repo(
        "tests/native-linux-package-upgrade/Incus-Pacman-Upgrade-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Incus Pacman upgrade design",
        &incus_pacman_design,
        &[
            "core Pacman/Arch upgrade path only",
            "real version N and N+1 `.pkg.tar.zst` packages",
            "`agent-harbor-fs`",
            "`agent-harbor`",
            "`nfpm-package-set.py`",
            "## The Package Set",
            "production nFPM",
            "real `pacman -U`",
            "`guest-pacman-upgrade-driver.sh`",
            "`prepare-incus-pacman-package-base.sh`",
            "target/test-logs/incus-pacman-package-base/<run-id>/",
            "`images:archlinux`",
            "`ah-incus-pacman-base-*`",
            "`ah-incus-pacman-clone-*`",
            "`ahpacman*`",
            "`repo-add agent-harbor-local-prereqs.db.tar.zst *.pkg.tar.zst`",
            "`/opt/agent-harbor-pacman-prereq-repo`",
            "does not depend on guest-side remote pacman mirrors through the Incus bridge",
            "`AH_INCUS_PACMAN_BASE_ENV_FILE`",
            "`run-incus-pacman-upgrade-test.sh`",
            "package_manager=pacman",
            "old-runner survival",
            "daemon handoff",
            "cleanup refusal/success",
            "no-simulator",
            "Pacman rollback or post-takeover rollback",
            "DEB/apt",
            "RPM/dnf",
            "APK/apk",
            "Incus `agent-harbor-ai-tools`",
            "VM package workloads",
            "macOS package workloads",
            "Windows package workloads",
            "full M6/M7 completion",
        ],
        &log,
    );
    // BPP-M2p (PKG-AREQ10): the CLI-only package is retired, so the design
    // names the agent-harbor package set it now installs, and not it.
    assert_all_absent(
        "Incus Pacman upgrade design",
        &incus_pacman_design,
        &["agent-harbor-cli"],
        &log,
    );
    let package_test_log_hygiene_design = read_repo(
        "tests/package-test-log-hygiene/Package-Test-Log-Hygiene-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Package/prepared log hygiene design",
        &package_test_log_hygiene_design,
        &[
            "source-contract check covers",
            "completed Linux-verifiable slices",
            "Incus DEB upgrade/rollback workload",
            "`target/test-logs/<test-name>/<run-id>`",
            "The `<test-name>` evidence namespace is not reused",
            "failure trap or equivalent `on_exit` path",
            "Failure output prints an `evidence:` line",
            "Failure output reports log paths with byte sizes",
            "Successful output is compact",
            "Machine-readable evidence is produced",
            "structured source contract",
            "Passing output is short and includes the evidence path",
            "Failing output includes the evidence path and log file sizes",
            "does not dump full log contents inline",
            "`just test-linux-package-activation-gate-self-test`",
            "`just test-prepared-guest-lease-maintenance`",
            "`just test-native-linux-package-post-takeover-rollback-evidence-gate-self-test`",
            "must not run the native package matrix",
            "Incus DEB package",
            "Incus RPM package",
            "Incus Pacman package",
        ],
        &log,
    );
    let lease_maintenance_design = read_repo(
        "tests/prepared-guest-leases/Prepared-Guest-Lease-Maintenance-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Prepared guest lease maintenance design",
        &lease_maintenance_design,
        &[
            "operator maintenance proof",
            "same pool and state directories used by",
            "`with-prepared-guest-lease.sh`",
            "active lease files whose helper lock is currently held",
            "stale active lease files whose helper lock is not held",
            "quarantined resources",
            "Inventory mode is fail-closed",
            "`guest_id`",
            "`resource_id`",
            "`base_artifact_id`",
            "`action`",
            "`status: \"passed\"`",
            "`evidence_dir`",
            "If the lock is held by a live helper or cleanup process",
            "Clearing is archival, not deletion",
            "`target/test-logs/prepared-guest-lease-maintenance/<run-id>/`",
            "does not implement",
            "full M6/M7 release gates",
        ],
        &log,
    );
    assert_all_present(
        "M6 package-upgrade release-gate narrative",
        m6,
        &[
            "real package artifacts installed",
            "Docker or Incus guests",
            "leases prepared VMs",
            "real package managers",
            "A package family is\n    considered hot-upgrade-capable only after its container-backed or VM-backed\n    test is passing",
            "Local simulators remain useful",
            "they do not satisfy this milestone's release gate",
        ],
        &log,
    );

    let m6_verifications = parse_verification_entries(m6);
    let lease_maintenance = m6_verifications
        .get("prepared_guest_lease_maintenance_requires_matching_restore_evidence")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the prepared guest lease maintenance proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        lease_maintenance.status,
        "completed",
        "Prepared guest lease maintenance proof must be completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-prepared-guest-lease-maintenance`",
        "active leases",
        "stale active lease files without held locks",
        "quarantined resources",
        "archives",
        "pool records",
        "fails closed by default",
        "refuses stale clearing while the helper lock is held",
        "`guest_id`",
        "`resource_id`",
        "`base_artifact_id`",
        "`action`",
        "`status=passed`",
        "`evidence_dir`",
        "per-action JSONL logs",
        "machine-readable summaries",
        "stale/quarantine archive records with embedded evidence",
        "successful reacquisition after matching evidence",
        "operator/control-plane maintenance proof only",
        "does not implement real Docker, Incus, VM, macOS, Windows, package-upgrade, or cleanup/restore executors",
        "does not claim full M6 release gates",
    ] {
        assert!(
            lease_maintenance.description.contains(term)
                || lease_maintenance
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Prepared guest lease maintenance proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            lease_maintenance.description,
            lease_maintenance.evidence,
            log.failure_hint()
        );
    }

    let docker_lifecycle = m6_verifications
        .get("docker_prepared_guest_lifecycle_starts_from_base_artifact_and_cleans_up")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Docker prepared guest lifecycle proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        docker_lifecycle.status,
        "completed",
        "Docker prepared guest lifecycle proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-prepared-docker-guest-lifecycle`",
        "with-prepared-guest-lease.sh",
        "fresh disposable Docker container",
        "removes the container before lease release",
        "host-side cleanup evidence",
    ] {
        assert!(
            docker_lifecycle.description.contains(term),
            "Docker prepared guest lifecycle proof must mention `{term}`; description={:?}; {}",
            docker_lifecycle.description,
            log.failure_hint()
        );
    }

    let prepared_guest_capabilities = m6_verifications
        .get("prepared_guest_capability_inventory_contract_detects_backends_and_validates_pool")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the prepared guest capability/inventory contract separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        prepared_guest_capabilities.status,
        "completed",
        "Prepared guest capability/inventory contract must be completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-prepared-guest-capabilities`",
        "`target/test-logs/prepared-guest-capabilities/<run-id>/`",
        "`docker`",
        "`incus`",
        "`qemu-system-x86_64`",
        "`/dev/kvm`",
        "`ssh`",
        "Windows remoting commands",
        "Docker, Incus image/snapshot, QEMU/libvirt VM snapshot, macOS SSH host profile, and Windows SSH/WinRM host profile records",
        "exact-match selectors",
        "quarantined records",
        "duplicate mutable resources",
        "runnable claim without host capability evidence",
        "Unavailable backends are recorded with explicit reasons",
        "does not run Incus restores, VM restores, macOS/Windows package upgrades, or full M6 release gates",
        "`prepared-guest-capabilities-summary.json`",
    ] {
        assert!(
            prepared_guest_capabilities.description.contains(term)
                || prepared_guest_capabilities
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Prepared guest capability/inventory contract must mention `{term}`; description={:?}; evidence={:?}; {}",
            prepared_guest_capabilities.description,
            prepared_guest_capabilities.evidence,
            log.failure_hint()
        );
    }

    let incus_lifecycle = m6_verifications
        .get("incus_prepared_guest_lifecycle_restores_snapshot_and_cleans_up")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus prepared guest lifecycle proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_lifecycle.status,
        "completed",
        "Incus prepared guest lifecycle proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-prepared-incus-guest-lifecycle`",
        "fails closed when `incus` or the daemon is unavailable",
        "cached local Incus container image without downloading remote images by default",
        "base_artifact_id=incus-snapshot:<project>/<instance>@<snapshot>",
        "resource_id=incus-instance:<instance>",
        "with-prepared-guest-lease.sh",
        "restores the base snapshot and verifies the mutation is gone",
        "copies the snapshot to a disposable clone",
        "deletes the clone before worker exit",
        "lease archive and no active leases remain",
        "never touches existing `agent-harbor-local-*` containers",
        "`assertions.json`",
        "This is Incus lifecycle only and does not run package-manager upgrade workloads",
    ] {
        assert!(
            incus_lifecycle.description.contains(term)
                || incus_lifecycle
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus prepared guest lifecycle proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_lifecycle.description,
            incus_lifecycle.evidence,
            log.failure_hint()
        );
    }

    let incus_snapshot_recipe = m6_verifications
        .get("incus_prepared_snapshot_recipe_rebuilds_and_validates_local_cached_snapshot")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus prepared snapshot recipe separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_snapshot_recipe.status,
        "completed",
        "Incus prepared snapshot recipe must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-prepared-incus-snapshot-recipe`",
        "fails closed when `incus`, the daemon, or a local cached Incus container image is unavailable",
        "rejects remote image references",
        "local cached NixOS container image",
        "unique `ah-prepared-incus-*` resources",
        "`user.agent-harbor.*` metadata",
        "source image fingerprint",
        "recipe fingerprint/hash",
        "generated time",
        "base artifact id",
        "evidence dir",
        "`incus-snapshot:<project>/<instance>@<snapshot>`",
        "`incus-instance:<instance>`",
        "`prepare-record.json`",
        "`env.sh`",
        "with-prepared-guest-lease.sh",
        "copies the snapshot to a disposable clone",
        "prepared marker",
        "deletes the clone before lease release",
        "deletes the generated base by default",
        "never touches existing `agent-harbor-local-*` containers",
        "`validation-summary.json`",
        "`assertions.json`",
        "does not add Incus package-manager workloads",
        "VM snapshot recipes",
        "disposable macOS/Windows host recipes",
        "full M6 release gates",
    ] {
        assert!(
            incus_snapshot_recipe.description.contains(term)
                || incus_snapshot_recipe
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus prepared snapshot recipe must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_snapshot_recipe.description,
            incus_snapshot_recipe.evidence,
            log.failure_hint()
        );
    }

    let incus_deb_upgrade = m6_verifications
        .get("incus_native_linux_deb_upgrade_preserves_live_sessions")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the first Incus DEB/apt package-manager workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_deb_upgrade.status,
        "completed",
        "Incus DEB/apt workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-deb-package-base`",
        "`just test-incus-native-linux-deb-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-DEB-Upgrade-Test-Design.md`",
        "`ah-incus-deb-base-*`",
        "`ah-incus-deb-clone-*`",
        "`ahdeb*`",
        "`AH_INCUS_DEB_IMAGE_REF`",
        "`images:ubuntu/24.04`",
        "`AH_INCUS_DEB_BASE_INSTANCE`",
        "`AH_INCUS_DEB_SNAPSHOT_NAME`",
        "`AH_INCUS_DEB_PROJECT`",
        "`AH_INCUS_DEB_BASE_ARTIFACT_ID`",
        "`AH_INCUS_DEB_NETWORK_NAME`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.deb` packages",
        "`guest-deb-upgrade-driver.sh`",
        "real `apt`",
        "old `ah agent record` runner survives",
        "daemon handoff",
        "new runners use N+1",
        "cleanup refuses the live old runner",
        "succeeds after it exits",
        "`target/test-logs/incus-deb-package-base/20260529T010235Z-1639916`",
        "`target/test-logs/incus-native-linux-deb-upgrade/20260529T010402Z-1791037`",
        "`status=passed`",
        "`package_manager=apt`",
        "`old_runner_survived=true`",
        "`daemon_handoff=true`",
        "`cleanup_refusal=true`",
        "`cleanup_success=true`",
        "`clone_deleted_before_success=true`",
        "does not claim Incus RPM/dnf",
        "rollback or post-takeover rollback",
        "`agent-harbor-ai-tools`",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_deb_upgrade.description.contains(term)
                || incus_deb_upgrade
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus DEB/apt workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_deb_upgrade.description,
            incus_deb_upgrade.evidence,
            log.failure_hint()
        );
    }

    let incus_deb_rollback = m6_verifications
        .get("incus_native_linux_deb_rollback_upgrade_preserves_old_generation")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the second Incus DEB/apt package-manager rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_deb_rollback.status,
        "completed",
        "Incus DEB/apt rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-deb-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-DEB-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-deb-package-base`",
        "`ah-incus-deb-clone-*`",
        "`ahdeb*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.deb` packages",
        "`guest-deb-rollback-upgrade-driver.sh`",
        "real `apt` and `dpkg`",
        "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "old `ah agent record` runner survives the failed apt upgrade",
        "current metadata remains on N",
        "post-failure runner uses N",
        "`dpkg --configure -a`",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-deb-rollback-upgrade/20260529T020841Z-1357100`",
        "`target/test-logs/incus-deb-package-base/20260529T020841Z-1357100-base`",
        "`status=passed`",
        "`package_manager=apt`",
        "`rollback_fault_mode=before-adoption`",
        "`old_runner_survived=true`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`cleanup_refusal=true`",
        "`cleanup_success=true`",
        "`guest_evidence_pulled=true`",
        "`clone_deleted_before_success=true`",
        "generated base/network cleanup confirmed",
        "does not claim Incus RPM/dnf",
        "post-takeover rollback",
        "`agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_deb_rollback.description.contains(term)
                || incus_deb_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus DEB/apt rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_deb_rollback.description,
            incus_deb_rollback.evidence,
            log.failure_hint()
        );
    }

    let incus_deb_post_takeover_rollback = m6_verifications
        .get("incus_native_linux_deb_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus DEB/apt post-takeover rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_deb_post_takeover_rollback.status,
        "completed",
        "Incus DEB/apt post-takeover rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-deb-post-takeover-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-DEB-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-deb-package-base`",
        "`ah-incus-deb-clone-*`",
        "`ahdeb*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.deb` packages",
        "`guest-deb-rollback-upgrade-driver.sh`",
        "real `apt` and `dpkg`",
        "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
        "successor N+1 daemon takes over",
        "current metadata remains on N",
        "restored N daemon from a new process",
        "post-failure runner uses N",
        "`dpkg --configure -a`",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-deb-post-takeover-rollback-upgrade/",
        "`status=passed`",
        "`package_manager=apt`",
        "`rollback_fault_mode=after-successor-before-publication`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`post_takeover_fault_restored_daemon_from_new_n_process=true`",
        "`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`",
        "`cleanup_refusal=true`",
        "`cleanup_success=true`",
        "`guest_evidence_pulled=true`",
        "`clone_deleted_before_success=true`",
        "generated base/network cleanup confirmed",
        "does not claim Incus RPM/dnf",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_deb_post_takeover_rollback.description.contains(term)
                || incus_deb_post_takeover_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus DEB/apt post-takeover rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_deb_post_takeover_rollback.description,
            incus_deb_post_takeover_rollback.evidence,
            log.failure_hint()
        );
    }

    let incus_rpm_upgrade = m6_verifications
        .get("incus_native_linux_rpm_upgrade_preserves_live_sessions")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus RPM/dnf package-manager workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_rpm_upgrade.status,
        "completed",
        "Incus RPM/dnf workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-rpm-package-base`",
        "`just test-incus-native-linux-rpm-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-RPM-Upgrade-Test-Design.md`",
        "`ah-incus-rpm-base-*`",
        "`ah-incus-rpm-clone-*`",
        "`ahrpm*`",
        "`AH_INCUS_RPM_IMAGE_REF`",
        "`images:rockylinux/9`",
        "`createrepo_c`",
        "`file:///opt/agent-harbor-rpm-prereq-repo`",
        "`AH_INCUS_RPM_BASE_INSTANCE`",
        "`AH_INCUS_RPM_SNAPSHOT_NAME`",
        "`AH_INCUS_RPM_PROJECT`",
        "`AH_INCUS_RPM_BASE_ARTIFACT_ID`",
        "`AH_INCUS_RPM_NETWORK_NAME`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.rpm` packages",
        "`guest-rpm-upgrade-driver.sh`",
        "real `dnf` and `rpm`",
        "old `ah agent record` runner survives",
        "daemon handoff",
        "new runner uses N+1",
        "cleanup refuses the live old runner",
        "succeeds after it exits",
        "`target/test-logs/incus-rpm-package-base/20260529T043406Z-815594`",
        "`target/test-logs/incus-native-linux-rpm-upgrade/20260529T043913Z-825428`",
        "`target/test-logs/incus-rpm-package-base/20260529T043913Z-825428-base`",
        "`status=passed`",
        "`package_manager=dnf`",
        "`old_runner_survived=true`",
        "`daemon_handoff=true`",
        "`new_runner_on_n_plus_one=true`",
        "`cleanup_refusal=true`",
        "`cleanup_success=true`",
        "`guest_evidence_pulled=true`",
        "`clone_deleted_before_success=true`",
        "`real_nfpm_rpm_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "generated base/network cleanup confirmed",
        "the Incus RPM before-adoption rollback and post-takeover rollback proofs are tracked separately",
        "APK/apk",
        "Pacman/Arch",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_rpm_upgrade.description.contains(term)
                || incus_rpm_upgrade
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus RPM/dnf workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_rpm_upgrade.description,
            incus_rpm_upgrade.evidence,
            log.failure_hint()
        );
    }

    let incus_apk_upgrade = m6_verifications
        .get("incus_native_linux_apk_upgrade_preserves_live_sessions")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus APK/apk package-manager workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_apk_upgrade.status,
        "completed",
        "Incus APK/apk workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-apk-package-base`",
        "`just test-incus-native-linux-apk-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-APK-Upgrade-Test-Design.md`",
        "`ah-incus-apk-base-*`",
        "`ah-incus-apk-clone-*`",
        "`ahapk*`",
        "`AH_INCUS_APK_IMAGE_REF`",
        "`images:alpine/edge`",
        "`apk fetch --recursive --root <staging> --arch x86_64 --allow-untrusted`",
        "`apk index --allow-untrusted --output APKINDEX.tar.gz`",
        "`/opt/agent-harbor-apk-prereq-repo`",
        "`AH_INCUS_APK_BASE_INSTANCE`",
        "`AH_INCUS_APK_SNAPSHOT_NAME`",
        "`AH_INCUS_APK_PROJECT`",
        "`AH_INCUS_APK_BASE_ARTIFACT_ID`",
        "`AH_INCUS_APK_NETWORK_NAME`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.apk` packages",
        "`guest-apk-upgrade-driver.sh`",
        "real `apk add --allow-untrusted`",
        "old `ah agent record` runner survives",
        "daemon handoff",
        "new runner uses N+1",
        "cleanup refuses the live old runner",
        "succeeds after it exits",
        "`target/test-logs/incus-apk-package-base/<run-id>`",
        "`target/test-logs/incus-native-linux-apk-upgrade/<run-id>`",
        "`status=passed`",
        "`package_manager_apk=true`",
        "`old_runner_survived=true`",
        "`daemon_handoff_observed=true`",
        "`new_runner_on_n_plus_one=true`",
        "`cleanup_refused_live_old_runner=true`",
        "`cleanup_removed_old_after_runner_exit=true`",
        "`guest_assertions_passed=true`",
        "`clone_deleted_before_success=true`",
        "`real_nfpm_apk_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "`generated_base_deleted_or_external=true`",
        "`generated_network_deleted_or_external=true`",
        "the Incus APK before-adoption rollback and post-takeover rollback proofs are tracked separately",
        "Pacman/Arch",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_apk_upgrade.description.contains(term)
                || incus_apk_upgrade
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus APK/apk workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_apk_upgrade.description,
            incus_apk_upgrade.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("Incus DEB post-takeover rollback remains outstanding"),
        "M6 must not keep the Incus DEB post-takeover rollback proof listed as outstanding after the proof was added; {}",
        log.failure_hint()
    );
    assert!(
        !m6.contains("remaining non-DEB Incus package-manager workloads"),
        "M6 must narrow non-DEB Incus wording after the RPM/dnf upgrade proof was added; {}",
        log.failure_hint()
    );
    assert!(
        !m6.contains(
            "Remaining Incus package-manager workloads, rollback/post-takeover rollback coverage"
        ),
        "M6 must not keep the old broad Incus rollback/post-takeover wording after the DEB post-takeover proof was added; {}",
        log.failure_hint()
    );

    let incus_rpm_rollback = m6_verifications
        .get("incus_native_linux_rpm_rollback_upgrade_recovers_runner")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus RPM/dnf before-adoption rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_rpm_rollback.status,
        "completed",
        "Incus RPM/dnf rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-rpm-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-RPM-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-rpm-package-base`",
        "`ah-incus-rpm-clone-*`",
        "`ahrpm*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.rpm` packages",
        "`guest-rpm-rollback-upgrade-driver.sh`",
        "real `dnf` and `rpm`",
        "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "old `ah agent record` runner survives the failed dnf upgrade",
        "current metadata remains on N",
        "post-failure runner uses N",
        "`rpm -Uvh --replacepkgs`",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-rpm-rollback-upgrade/",
        "`status=passed`",
        "`package_manager_dnf=true`",
        "`rollback_fault_mode=before-adoption`",
        "`old_runner_survived=true`",
        "`daemon_remains_on_n=true`",
        "`daemon_pid_unchanged_after_fault=true`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`cleanup_refused_live_old_runner=true`",
        "`cleanup_removed_old_after_runner_exit=true`",
        "`guest_assertions_passed=true`",
        "`scriptlet_failure_evidence_recorded=true`",
        "`real_nfpm_rpm_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "`clone_deleted_before_success=true`",
        "`generated_base_deleted_or_external=true`",
        "`generated_network_deleted_or_external=true`",
        "the Incus RPM post-takeover rollback proof is tracked separately",
        "APK/apk",
        "Pacman/Arch",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_rpm_rollback.description.contains(term)
                || incus_rpm_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus RPM/dnf rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_rpm_rollback.description,
            incus_rpm_rollback.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("RPM rollback/post-takeover rollback"),
        "M6 must not keep the old broad Incus RPM rollback/post-takeover wording after the RPM rollback proof was added; {}",
        log.failure_hint()
    );

    let incus_rpm_post_takeover_rollback = m6_verifications
        .get("incus_native_linux_rpm_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus RPM/dnf post-takeover rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_rpm_post_takeover_rollback.status,
        "completed",
        "Incus RPM/dnf post-takeover rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-rpm-post-takeover-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-RPM-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-rpm-package-base`",
        "`ah-incus-rpm-clone-*`",
        "`ahrpm*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.rpm` packages",
        "`guest-rpm-rollback-upgrade-driver.sh`",
        "real `dnf` and `rpm`",
        "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
        "successor N+1 daemon takes over",
        "current metadata remains on N",
        "restored N daemon from a new process",
        "post-failure runner uses N",
        "`rpm -Uvh --replacepkgs`",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-rpm-post-takeover-rollback-upgrade/",
        "`status=passed`",
        "`package_manager_dnf=true`",
        "`rollback_fault_mode=after-successor-before-publication`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`post_takeover_fault_restored_daemon_from_new_n_process=true`",
        "`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`",
        "`cleanup_refusal=true`",
        "`cleanup_success=true`",
        "`guest_evidence_pulled=true`",
        "`clone_deleted_before_success=true`",
        "`real_nfpm_rpm_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "`rpm_repair_left_no_incomplete_packages=true`",
        "generated base/network cleanup confirmed",
        "APK/apk",
        "Pacman/Arch",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_rpm_post_takeover_rollback.description.contains(term)
                || incus_rpm_post_takeover_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus RPM/dnf post-takeover rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_rpm_post_takeover_rollback.description,
            incus_rpm_post_takeover_rollback.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("Incus RPM post-takeover rollback remains outstanding"),
        "M6 must not keep the Incus RPM post-takeover rollback proof listed as outstanding after the proof was added; {}",
        log.failure_hint()
    );

    let incus_apk_rollback = m6_verifications
        .get("incus_native_linux_apk_rollback_upgrade_preserves_old_generation")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus APK/apk before-adoption rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_apk_rollback.status,
        "completed",
        "Incus APK/apk rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-apk-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-APK-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-apk-package-base`",
        "`ah-incus-apk-clone-*`",
        "`ahapk*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.apk` packages",
        "`guest-apk-rollback-upgrade-driver.sh`",
        "real `apk add --allow-untrusted`",
        "apk strips `AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "stale dead-pid runner live reference",
        "old `ah agent record` runner survives the failed `apk add`",
        "current metadata remains on N",
        "post-failure runner uses N",
        "`apk fix --reinstall`",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-apk-rollback-upgrade/",
        "`status=passed`",
        "`package_manager_apk=true`",
        "`rollback_fault_mode=stale-runner-live-reference`",
        "`old_runner_survived=true`",
        "`daemon_remains_on_n=true`",
        "`daemon_pid_unchanged_after_fault=true`",
        "`stale_runner_live_reference_created=true`",
        "`stale_runner_live_reference_cleared_before_repair=true`",
        "`apk_scriptlet_preserved_ah_daemon_upgrade_fault=false`",
        "`apk_recorded_n_plus_one_after_fault=true`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`cleanup_refused_live_old_runner=true`",
        "`cleanup_removed_old_after_runner_exit=true`",
        "`guest_assertions_passed=true`",
        "`scriptlet_failure_evidence_recorded=true`",
        "`real_nfpm_apk_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "`clone_deleted_before_success=true`",
        "`generated_base_deleted_or_external=true`",
        "`generated_network_deleted_or_external=true`",
        "the Incus APK post-takeover rollback proof is tracked separately",
        "Pacman/Arch",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_apk_rollback.description.contains(term)
                || incus_apk_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus APK/apk rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_apk_rollback.description,
            incus_apk_rollback.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("Incus APK before-adoption rollback remains outstanding"),
        "M6 must not keep the Incus APK before-adoption rollback proof listed as outstanding after the proof was added; {}",
        log.failure_hint()
    );

    let incus_apk_post_takeover_rollback = m6_verifications
        .get("incus_native_linux_apk_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus APK/apk post-takeover rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_apk_post_takeover_rollback.status,
        "completed",
        "Incus APK/apk post-takeover rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-apk-post-takeover-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-APK-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-apk-package-base`",
        "`ah-incus-apk-clone-*`",
        "`ahapk*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.apk` packages",
        "`guest-apk-rollback-upgrade-driver.sh`",
        "real `apk add --allow-untrusted`",
        "apk strips `AH_DAEMON_ACTIVATION_FAULT`",
        "activation-store `current` pointer publication fault",
        "successor N+1 daemon takes over",
        "current metadata remains on N",
        "restored N daemon from a new process",
        "post-failure runner uses N",
        "`apk fix --reinstall`",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-apk-post-takeover-rollback-upgrade/",
        "`status=passed`",
        "`package_manager_apk=true`",
        "`rollback_fault_mode=after-successor-before-publication`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`post_takeover_fault_restored_daemon_from_new_n_process=true`",
        "`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`",
        "`cleanup_refusal=true`",
        "`cleanup_success=true`",
        "`guest_evidence_pulled=true`",
        "`clone_deleted_before_success=true`",
        "`real_nfpm_apk_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "generated base/network cleanup confirmed",
        "Pacman/Arch",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_apk_post_takeover_rollback.description.contains(term)
                || incus_apk_post_takeover_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus APK/apk post-takeover rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_apk_post_takeover_rollback.description,
            incus_apk_post_takeover_rollback.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("Incus APK post-takeover rollback remains outstanding"),
        "M6 must not keep the Incus APK post-takeover rollback proof listed as outstanding after the proof was added; {}",
        log.failure_hint()
    );

    let incus_pacman_upgrade = m6_verifications
        .get("incus_native_linux_pacman_upgrade_preserves_live_sessions")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus Pacman/Arch package-manager workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_pacman_upgrade.status,
        "completed",
        "Incus Pacman/Arch workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-pacman-package-base`",
        "`just test-incus-native-linux-pacman-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-Pacman-Upgrade-Test-Design.md`",
        "`ah-incus-pacman-base-*`",
        "`ah-incus-pacman-clone-*`",
        "`ahpacman*`",
        "`AH_INCUS_PACMAN_IMAGE_REF`",
        "`images:archlinux`",
        "`repo-add agent-harbor-local-prereqs.db.tar.zst *.pkg.tar.zst`",
        "`file:///opt/agent-harbor-pacman-prereq-repo`",
        "`AH_INCUS_PACMAN_BASE_INSTANCE`",
        "`AH_INCUS_PACMAN_SNAPSHOT_NAME`",
        "`AH_INCUS_PACMAN_PROJECT`",
        "`AH_INCUS_PACMAN_BASE_ARTIFACT_ID`",
        "`AH_INCUS_PACMAN_NETWORK_NAME`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.pkg.tar.zst` packages",
        "`guest-pacman-upgrade-driver.sh`",
        "real `pacman -U`",
        "old `ah agent record` runner survives",
        "daemon handoff",
        "new runner uses N+1",
        "cleanup refuses the live old runner",
        "succeeds after it exits",
        "`target/test-logs/incus-pacman-package-base/<run-id>`",
        "`target/test-logs/incus-native-linux-pacman-upgrade/<run-id>`",
        "`status=passed`",
        "`package_manager_pacman=true`",
        "`old_runner_survived=true`",
        "`daemon_handoff_observed=true`",
        "`new_runner_on_n_plus_one=true`",
        "`cleanup_refused_live_old_runner=true`",
        "`cleanup_removed_old_after_runner_exit=true`",
        "`guest_assertions_passed=true`",
        "`clone_deleted_before_success=true`",
        "`real_nfpm_pacman_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "`generated_base_deleted_or_external=true`",
        "`generated_network_deleted_or_external=true`",
        "the Incus Pacman before-adoption rollback and post-takeover rollback proofs are tracked separately",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_pacman_upgrade.description.contains(term)
                || incus_pacman_upgrade
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus Pacman/Arch workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_pacman_upgrade.description,
            incus_pacman_upgrade.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("remaining Pacman/Arch Incus package-manager workloads"),
        "M6 must narrow Pacman/Arch Incus wording after the Pacman upgrade proof was added; {}",
        log.failure_hint()
    );

    let incus_pacman_rollback = m6_verifications
        .get("incus_native_linux_pacman_rollback_upgrade_preserves_old_generation")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus Pacman/Arch before-adoption rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_pacman_rollback.status,
        "completed",
        "Incus Pacman/Arch rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-pacman-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-Pacman-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-pacman-package-base`",
        "`ah-incus-pacman-clone-*`",
        "`ahpacman*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.pkg.tar.zst` packages",
        "`guest-pacman-rollback-upgrade-driver.sh`",
        "real `pacman -U`",
        "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "old `ah agent record` runner survives the failed pacman upgrade",
        "current metadata remains on N",
        "post-failure runner uses N",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-pacman-rollback-upgrade/",
        "`status=passed`",
        "`package_manager_pacman=true`",
        "`rollback_fault_mode=before-adoption`",
        "`old_runner_survived=true`",
        "`daemon_remains_on_n=true`",
        "`daemon_pid_unchanged_after_fault=true`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`cleanup_refused_live_old_runner=true`",
        "`cleanup_removed_old_after_runner_exit=true`",
        "`guest_assertions_passed=true`",
        "`scriptlet_failure_evidence_recorded=true`",
        "`real_nfpm_pacman_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "`clone_deleted_before_success=true`",
        "`generated_base_deleted_or_external=true`",
        "`generated_network_deleted_or_external=true`",
        "the Incus Pacman post-takeover rollback proof is tracked separately",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_pacman_rollback.description.contains(term)
                || incus_pacman_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus Pacman/Arch rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_pacman_rollback.description,
            incus_pacman_rollback.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("remaining Pacman/Arch Incus package-manager rollback workloads,"),
        "M6 must narrow Pacman/Arch Incus rollback wording after the Pacman before-adoption rollback proof was added; {}",
        log.failure_hint()
    );

    let incus_pacman_post_takeover_rollback = m6_verifications
        .get("incus_native_linux_pacman_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Incus Pacman/Arch post-takeover rollback workload separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        incus_pacman_post_takeover_rollback.status,
        "completed",
        "Incus Pacman/Arch post-takeover rollback workload proof must be marked completed after the real Incus target passed; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-incus-native-linux-pacman-post-takeover-rollback-upgrade`",
        "`tests/native-linux-package-upgrade/Incus-Pacman-Rollback-Upgrade-Test-Design.md`",
        "`test-incus-pacman-package-base`",
        "`ah-incus-pacman-clone-*`",
        "`ahpacman*`",
        "real N/N+1 nFPM `agent-harbor-fs` and `agent-harbor-cli` `.pkg.tar.zst` packages",
        "`guest-pacman-rollback-upgrade-driver.sh`",
        "real `pacman -U`",
        "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
        "successor N+1 daemon takes over",
        "current metadata remains on N",
        "restored N daemon from a new process",
        "post-failure runner uses N",
        "N+1 activation and daemon handoff after repair",
        "new runner uses N+1",
        "cleanup refuses live old runners",
        "succeeds after they exit",
        "`target/test-logs/incus-native-linux-pacman-post-takeover-rollback-upgrade/",
        "`status=passed`",
        "`package_manager_pacman=true`",
        "`rollback_fault_mode=after-successor-before-publication`",
        "`post_failure_runner_on_n=true`",
        "`repair_activated_n_plus_one=true`",
        "`new_runner_on_n_plus_one=true`",
        "`post_takeover_fault_restored_daemon_from_new_n_process=true`",
        "`post_takeover_fault_logs_reported_takeover_and_rollback_success=true`",
        "`cleanup_refusal=true`",
        "`cleanup_success=true`",
        "`guest_evidence_pulled=true`",
        "`clone_deleted_before_success=true`",
        "`real_nfpm_pacman_packages_built=true`",
        "`no_simulator_shortcuts=true`",
        "generated base/network cleanup confirmed",
        "Incus `agent-harbor-ai-tools`",
        "real-adapter package-manager sessions",
        "VM/macOS/Windows package workloads",
        "Linux package release-gate integration",
        "full M6/M7 completion",
    ] {
        assert!(
            incus_pacman_post_takeover_rollback.description.contains(term)
                || incus_pacman_post_takeover_rollback
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Incus Pacman/Arch post-takeover rollback workload proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            incus_pacman_post_takeover_rollback.description,
            incus_pacman_post_takeover_rollback.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("Incus Pacman post-takeover rollback remains outstanding"),
        "M6 must not keep the Incus Pacman post-takeover rollback proof listed as outstanding after the proof was added; {}",
        log.failure_hint()
    );
    assert!(
        !m6.contains("remaining Pacman/Arch Incus package-manager post-takeover rollback workload"),
        "M6 must narrow Pacman/Arch Incus rollback wording after the Pacman post-takeover rollback proof was added; {}",
        log.failure_hint()
    );
    assert!(
        !m6.contains("remaining Pacman/Arch Incus package-manager rollback workloads beyond the before-adoption slice"),
        "M6 must narrow Pacman/Arch Incus rollback wording after the Pacman post-takeover rollback proof was added; {}",
        log.failure_hint()
    );

    let linux_package_activation_gate = m6_verifications
        .get("linux_package_activation_coverage_gate_enforces_completed_linux_slices")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Linux package-activation coverage gate separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        linux_package_activation_gate.status,
        "completed",
        "Linux package-activation coverage gate must be completed after its target and self-test were added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-linux-package-activation-gate`",
        "`just test-linux-package-activation-gate --run-producers`",
        "`tests/package-activation-gate/Linux-Package-Activation-Gate-Test-Design.md`",
        "Docker/Linux package upgrade evidence gate",
        "Docker/Linux package rollback evidence gate",
        "Docker/Linux package-manager post-takeover rollback evidence gate",
        "Linux portable/AppImage evidence gate",
        "prepared guest capability contract",
        "Docker prepared guest lifecycle proof",
        "Incus prepared guest lifecycle proof",
        "Incus prepared snapshot recipe",
        "`--mode release`",
        "fails closed unless every required Linux item is present, fresh, structurally valid, and passing",
        "fresh producer run",
        "`--mode developer`",
        "`host-capabilities.json`",
        "`release_coverage=true`",
        "`release_coverage=false`",
        "`run_producers=true`",
        "`--run-producers`",
        "`post-takeover-rollback-evidence-gate-summary.json`",
        "`--native-post-takeover-rollback-evidence-dir`",
        "AH_LINUX_PACKAGE_ACTIVATION_GATE_NATIVE_POST_TAKEOVER_ROLLBACK_DIR",
        "all eight post-takeover targets",
        "rejects upgrade/rollback evidence substituted for post-takeover rollback evidence",
        "`just test-linux-package-activation-gate-self-test`",
        "missing, failing, stale, malformed, unavailable, and wrong-producer evidence",
        "`target/test-logs/linux-package-activation-gate/<run-id>/gate-summary.json`",
        "`target/test-logs/linux-package-activation-gate/20260528T235025Z-68296/`",
        "portable tarball, AppImage upgrade, AppImage rollback, and AppImage post-takeover rollback",
        "`appimage_post_takeover_rollback`",
        "does not claim full M6/M7 completion",
        "non-Docker portable/AppImage platform coverage",
        "VM/macOS/Windows package workloads",
        "full cross-platform release-gate orchestration",
    ] {
        assert!(
            linux_package_activation_gate.description.contains(term)
                || linux_package_activation_gate
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Linux package-activation coverage gate must mention `{term}`; description={:?}; evidence={:?}; {}",
            linux_package_activation_gate.description,
            linux_package_activation_gate.evidence,
            log.failure_hint()
        );
    }

    let package_log_hygiene = m6_verifications
        .get("package_prepared_log_hygiene_gate_enforces_per_test_evidence_and_concise_failures")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the package/prepared log-hygiene gate separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        package_log_hygiene.status,
        "completed",
        "Package/prepared log-hygiene gate must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-package-test-log-hygiene`",
        "`tests/package-test-log-hygiene/Package-Test-Log-Hygiene-Test-Design.md`",
        "source contracts and runtime behavior",
        "without running slow native package matrices",
        "`target/test-logs/<test-name>/<run-id>`",
        "failure traps or equivalent `on_exit` paths",
        "failure `evidence:` lines",
        "log path byte-size summaries",
        "compact success output",
        "machine-readable summary/assertion JSON",
        "completed Incus DEB upgrade and rollback workload scripts plus the Incus RPM upgrade/rollback workload scripts, the Incus APK upgrade, before-adoption rollback, and post-takeover rollback workload scripts, and the Incus Pacman upgrade, before-adoption rollback, and post-takeover rollback workload scripts",
        "`just test-incus-native-linux-deb-rollback-upgrade`",
        "`test-incus-native-linux-deb-post-takeover-rollback-upgrade`",
        "`just test-incus-rpm-package-base`",
        "`just test-incus-native-linux-rpm-upgrade`",
        "`just test-incus-native-linux-rpm-rollback-upgrade`",
        "`test-incus-native-linux-rpm-rollback-upgrade`",
        "`test-incus-native-linux-rpm-post-takeover-rollback-upgrade`",
        "`just test-incus-native-linux-apk-rollback-upgrade`",
        "`test-incus-native-linux-apk-rollback-upgrade`",
        "`just test-incus-native-linux-apk-post-takeover-rollback-upgrade`",
        "`test-incus-native-linux-apk-post-takeover-rollback-upgrade`",
        "`just test-incus-pacman-package-base`",
        "`test-incus-pacman-package-base`",
        "`just test-incus-native-linux-pacman-upgrade`",
        "`test-incus-native-linux-pacman-upgrade`",
        "`just test-incus-native-linux-pacman-rollback-upgrade`",
        "`test-incus-native-linux-pacman-rollback-upgrade`",
        "`just test-incus-native-linux-pacman-post-takeover-rollback-upgrade`",
        "`test-incus-native-linux-pacman-post-takeover-rollback-upgrade`",
        "controlled passing/failing runtime fixtures",
        "`just test-linux-package-activation-gate-self-test`",
        "`just test-prepared-guest-lease-maintenance`",
        "source-contracts.json",
        "`assertions.json`",
        "does not claim the full host-side package harness",
        "VM/macOS/Windows package workloads",
        "full M6/M7 release gates",
    ] {
        assert!(
            package_log_hygiene.description.contains(term)
                || package_log_hygiene
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Package/prepared log-hygiene gate must mention `{term}`; description={:?}; evidence={:?}; {}",
            package_log_hygiene.description,
            package_log_hygiene.evidence,
            log.failure_hint()
        );
    }

    let docker_evidence_gate = m6_verifications
        .get("linux_native_docker_package_upgrade_evidence_bundle_gate_inspects_nested_proofs")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Docker/Linux evidence-bundle gate separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        docker_evidence_gate.status,
        "completed",
        "Docker/Linux evidence-bundle gate must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-native-linux-package-evidence-gate`",
        "fresh prepared-matrix evidence",
        "all eight Docker/Linux package proof evidence directories",
        "package-family-aware logs",
        "`assertions.json`",
    ] {
        assert!(
            docker_evidence_gate.description.contains(term),
            "Docker/Linux evidence-bundle gate must mention `{term}`; description={:?}; {}",
            docker_evidence_gate.description,
            log.failure_hint()
        );
    }

    let docker_rollback_evidence_gate = m6_verifications
        .get("linux_native_docker_package_rollback_evidence_bundle_gate_inspects_nested_proofs")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Docker/Linux rollback evidence-bundle gate separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        docker_rollback_evidence_gate.status,
        "completed",
        "Docker/Linux rollback evidence-bundle gate must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-native-linux-package-rollback-evidence-gate`",
        "fresh prepared rollback matrix evidence",
        "all eight Docker/Linux rollback proof evidence directories",
        "package-family-aware fault logs",
        "repair logs",
        "AI-tool cmdline captures",
        "`assertions.json`",
    ] {
        assert!(
            docker_rollback_evidence_gate.description.contains(term),
            "Docker/Linux rollback evidence-bundle gate must mention `{term}`; description={:?}; {}",
            docker_rollback_evidence_gate.description,
            log.failure_hint()
        );
    }

    let docker_post_takeover_rollback_evidence_gate = m6_verifications
        .get("linux_native_docker_package_post_takeover_rollback_evidence_gate_inspects_nested_proofs")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Docker/Linux post-takeover rollback evidence gate separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        docker_post_takeover_rollback_evidence_gate.status,
        "completed",
        "Docker/Linux post-takeover rollback evidence gate must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-native-linux-package-post-takeover-rollback-evidence-gate`",
        "fresh post-takeover rollback matrix evidence",
        "all eight Docker/Linux core plus `agent-harbor-ai-tools` package-manager post-takeover rollback proof evidence directories",
        "AI-tools `codex` readiness/cmdline/direct-launcher evidence",
        "`post-takeover-rollback-evidence-gate-summary.json`",
        "`just test-native-linux-package-post-takeover-rollback-evidence-gate-self-test`",
        "wrong core and AI-tools proof evidence",
        "does not claim Incus/VM/macOS/Windows",
    ] {
        assert!(
            docker_post_takeover_rollback_evidence_gate.description.contains(term)
                || docker_post_takeover_rollback_evidence_gate
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Docker/Linux post-takeover rollback evidence gate must mention `{term}`; description={:?}; evidence={:?}; {}",
            docker_post_takeover_rollback_evidence_gate.description,
            docker_post_takeover_rollback_evidence_gate.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("requires all four Docker/Linux package-manager post-takeover rollback proof evidence directories"),
        "M6 must not regress the post-takeover evidence gate back to four required proofs; {}",
        log.failure_hint()
    );
    assert!(
        !docker_post_takeover_rollback_evidence_gate
            .description
            .contains("does not claim AI-tools post-takeover rollback")
            && !docker_post_takeover_rollback_evidence_gate.evidence.as_ref().is_some_and(
                |evidence| evidence.contains("does not claim AI-tools post-takeover rollback")
            ),
        "M6 post-takeover evidence gate must not say it omits AI-tools proofs; {}",
        log.failure_hint()
    );

    // The portable evidence-bundle gate was narrowed to the portable tarball
    // proof on 2026-11-18 (BPP-M2n), when the Linux AppImage channel was
    // retired. The narrowed gate is a new verification entry that stays
    // pending until it is re-run; the completed portable/AppImage entry moves,
    // verbatim, into M6's retirement record.
    let portable_evidence_gate = m6_verifications
        .get("linux_portable_evidence_bundle_gate_inspects_nested_proofs")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the narrowed Linux portable evidence-bundle gate as `linux_portable_evidence_bundle_gate_inspects_nested_proofs`; {}",
                log.failure_hint()
            )
        });
    assert!(
        portable_evidence_gate.status.starts_with("pending"),
        "the narrowed Linux portable evidence-bundle gate must stay pending until it is re-run; status={:?}; {}",
        portable_evidence_gate.status,
        log.failure_hint()
    );
    assert_all_present(
        "Linux portable evidence-bundle gate",
        &portable_evidence_gate.description,
        &[
            "Runs `just test-portable-linux-evidence-gate`",
            "creates fresh portable tarball evidence by default (or validates an existing directory)",
            "validates the nested proof directory instead of trusting exit status",
            "`portable-linux-evidence-gate-summary.json` with one proof, `portable_tarball_upgrade`",
            "were retired with the Linux AppImage channel (BPP-M2n)",
        ],
        &log,
    );
    assert!(
        !m6_verifications
            .contains_key("linux_portable_appimage_evidence_bundle_gate_inspects_nested_proofs"),
        "M6 Verification still lists `linux_portable_appimage_evidence_bundle_gate_inspects_nested_proofs`; it must move to M6's retirement record; {}",
        log.failure_hint()
    );
    let retired_portable_appimage_gate = org_text_between(
        m6,
        "Retired: the Linux portable/AppImage evidence-bundle gate entry.",
        "The narrowed portable gate is tracked by",
    )
    .unwrap_or_else(|| {
        panic!(
            "M6 must record the retired portable/AppImage evidence-bundle gate entry in a paragraph that starts `Retired: the Linux portable/AppImage evidence-bundle gate entry.`; {}",
            log.failure_hint()
        )
    });
    let retired_gate_entry = retired_list_item(
        retired_portable_appimage_gate,
        "linux_portable_appimage_evidence_bundle_gate_inspects_nested_proofs",
    )
    .unwrap_or_else(|| {
        panic!(
            "M6's retirement record must list `linux_portable_appimage_evidence_bundle_gate_inspects_nested_proofs`; record={retired_portable_appimage_gate:?}; {}",
            log.failure_hint()
        )
    });
    assert_all_present(
        "M6 portable/AppImage gate retirement record",
        retired_portable_appimage_gate,
        &["Zahary Karadjov", "2026-11-18", "BPP-M2n"],
        &log,
    );
    assert_all_present(
        "M6 retired portable/AppImage evidence-bundle gate entry",
        retired_gate_entry,
        &[
            "linux_portable_appimage_evidence_bundle_gate_inspects_nested_proofs: completed;",
            "`just test-portable-linux-evidence-gate`",
            "fresh portable tarball, AppImage upgrade, AppImage rollback, and AppImage post-takeover rollback evidence",
            "`nix bundle --bundler .#toAppImageNS .#agent-harbor`",
            "`AH_APPIMAGE_PATH`",
            "reuses that exact artifact for both rollback proofs",
            "fails closed if that artifact cannot be parsed",
            "before-adoption rollback fault evidence",
            "post-takeover rollback fault evidence",
            "appimage_post_takeover_rollback",
            "not-managed cleanup",
            "`portable-linux-evidence-gate-summary.json`",
            "Linux Docker portable tarball/AppImage evidence only",
            "does not claim AppImage auto-update, Incus restore, VM snapshot restore, macOS, Windows, real adapter AppImage sessions, non-Docker portable gates",
        ],
        &log,
    );
    assert_all_present(
        "M6 portable evidence-bundle gate history",
        m6,
        &[
            "- [X] Build a Linux portable/AppImage evidence-bundle gate over the Docker-backed portable tarball, AppImage upgrade, AppImage rollback, and AppImage post-takeover rollback proofs. Narrowed to the portable tarball proof on 2026-11-18 (BPP-M2n), when the AppImage channel was retired.",
            "Its AppImage half was retired on 2026-11-18 (BPP-M2n); the gate now validates the portable tarball proof only.",
            "- tests/portable-linux-upgrade/Portable-Linux-Evidence-Gate-Test-Design.md - Linux-only portable evidence-bundle gate design and remaining M6 scope.",
        ],
        &log,
    );

    let deb_rollback = m6_verifications
        .get("container_native_linux_deb_rollback_upgrade_preserves_old_generation")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the DEB/apt package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        deb_rollback.status,
        "completed",
        "DEB/apt rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-fs`",
        "`agent-harbor-cli`",
        "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "`dpkg --configure -a`",
        "new post-failure `/usr/bin/ah` runner",
        "package-manager attempt to fail or leave configuration incomplete",
        "cleanup refuses N until old runners exit",
    ] {
        assert!(
            deb_rollback.description.contains(term),
            "DEB/apt rollback proof must mention `{term}`; description={:?}; {}",
            deb_rollback.description,
            log.failure_hint()
        );
    }

    let deb_ai_tools_rollback = m6_verifications
        .get("container_native_linux_deb_ai_tools_rollback_upgrade_preserves_installed_version")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the DEB/apt AI-tools package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        deb_ai_tools_rollback.status,
        "completed",
        "DEB/apt AI-tools rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`/usr/bin/codex --hold ...`",
        "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "`dpkg --configure -a`",
        "actual dpkg configure ordering",
        "new post-failure `/usr/bin/codex` invocation",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            deb_ai_tools_rollback.description.contains(term),
            "DEB/apt AI-tools rollback proof must mention `{term}`; description={:?}; {}",
            deb_ai_tools_rollback.description,
            log.failure_hint()
        );
    }

    let deb_ai_tools_post_takeover = m6_verifications
        .get("container_native_linux_deb_ai_tools_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the DEB/apt AI-tools post-takeover rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        deb_ai_tools_post_takeover.status,
        "completed",
        "DEB/apt AI-tools post-takeover rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
        "successor daemon takeover",
        "daemon rollback success",
        "restored to N from a new live process",
        "post-failure direct and recorded `codex` launches still use N",
        "`dpkg --configure -a`",
        "new direct and recorded `codex` launches use N+1",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            deb_ai_tools_post_takeover.description.contains(term)
                || deb_ai_tools_post_takeover
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "DEB/apt AI-tools post-takeover rollback proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            deb_ai_tools_post_takeover.description,
            deb_ai_tools_post_takeover.evidence,
            log.failure_hint()
        );
    }
    assert!(
        !m6.contains("AI-tools post-takeover rollback, non-Docker"),
        "M6 must no longer track all AI-tools post-takeover rollback as outstanding after the DEB/apt slice was added; {}",
        log.failure_hint()
    );
    assert_all_present(
        "M6 AI-tools post-takeover remaining package-manager scope",
        m6,
        &[
            "real-adapter package-manager sessions",
            "full M6 release gates",
        ],
        &log,
    );

    let rpm_rollback = m6_verifications
        .get("container_native_linux_rpm_rollback_upgrade_preserves_old_generation")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the RPM/dnf package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        rpm_rollback.status,
        "completed",
        "RPM/dnf rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-fs`",
        "`agent-harbor-cli`",
        "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "`rpm -Uvh --replacepkgs`",
        "new post-failure `/usr/bin/ah` runner",
        "whether dnf exits nonzero or rpm records N+1",
        "cleanup refuses N until old runners exit",
    ] {
        assert!(
            rpm_rollback.description.contains(term),
            "RPM/dnf rollback proof must mention `{term}`; description={:?}; {}",
            rpm_rollback.description,
            log.failure_hint()
        );
    }

    let rpm_ai_tools_rollback = m6_verifications
        .get("container_native_linux_rpm_ai_tools_rollback_upgrade_preserves_installed_version")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the RPM/dnf AI-tools package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        rpm_ai_tools_rollback.status,
        "completed",
        "RPM/dnf AI-tools rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`/usr/bin/codex --hold ...`",
        "`AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "`rpm -Uvh --replacepkgs`",
        "whether dnf exits nonzero",
        "whether rpm metadata records N+1",
        "new post-failure `/usr/bin/codex` invocation",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            rpm_ai_tools_rollback.description.contains(term),
            "RPM/dnf AI-tools rollback proof must mention `{term}`; description={:?}; {}",
            rpm_ai_tools_rollback.description,
            log.failure_hint()
        );
    }

    let rpm_ai_tools_post_takeover = m6_verifications
        .get("container_native_linux_rpm_ai_tools_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the RPM/dnf AI-tools post-takeover rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        rpm_ai_tools_post_takeover.status,
        "completed",
        "RPM/dnf AI-tools post-takeover rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
        "whether dnf exits nonzero or rpm metadata records N+1",
        "successor daemon takeover",
        "daemon rollback success",
        "restored to N from a new live process",
        "post-failure direct and recorded `codex` launches still use N",
        "`rpm -Uvh --replacepkgs`",
        "new direct and recorded `codex` launches use N+1",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            rpm_ai_tools_post_takeover.description.contains(term)
                || rpm_ai_tools_post_takeover
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "RPM/dnf AI-tools post-takeover rollback proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            rpm_ai_tools_post_takeover.description,
            rpm_ai_tools_post_takeover.evidence,
            log.failure_hint()
        );
    }

    let apk_rollback = m6_verifications
        .get("container_native_linux_apk_rollback_upgrade_preserves_old_generation")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the APK/apk package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        apk_rollback.status,
        "completed",
        "APK/apk rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-fs`",
        "`agent-harbor-cli`",
        "apk strips `AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "stale dead-pid runner live reference",
        "`apk fix --reinstall`",
        "new post-failure `/usr/bin/ah` runner",
        "cleanup refuses N until old runners exit",
    ] {
        assert!(
            apk_rollback.description.contains(term),
            "APK/apk rollback proof must mention `{term}`; description={:?}; {}",
            apk_rollback.description,
            log.failure_hint()
        );
    }

    let apk_ai_tools_rollback = m6_verifications
        .get("container_native_linux_apk_ai_tools_rollback_upgrade_preserves_installed_version")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the APK/apk AI-tools package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        apk_ai_tools_rollback.status,
        "completed",
        "APK/apk AI-tools rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`/usr/bin/codex --hold ...`",
        "apk strips `AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "stale dead-pid runner live reference",
        "`apk fix --reinstall`",
        "new post-failure `/usr/bin/codex` invocation",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            apk_ai_tools_rollback.description.contains(term),
            "APK/apk AI-tools rollback proof must mention `{term}`; description={:?}; {}",
            apk_ai_tools_rollback.description,
            log.failure_hint()
        );
    }

    let apk_ai_tools_post_takeover = m6_verifications
        .get("container_native_linux_apk_ai_tools_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the APK/apk AI-tools post-takeover rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        apk_ai_tools_post_takeover.status,
        "completed",
        "APK/apk AI-tools post-takeover rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
        "apk strips both",
        "activation-store `current` pointer path",
        "successor daemon takeover",
        "daemon rollback success",
        "restored to N from a new live process",
        "post-failure direct and recorded `codex` launches still use N",
        "`apk fix --reinstall`",
        "new direct and recorded `codex` launches use N+1",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            apk_ai_tools_post_takeover.description.contains(term)
                || apk_ai_tools_post_takeover
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "APK/apk AI-tools post-takeover rollback proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            apk_ai_tools_post_takeover.description,
            apk_ai_tools_post_takeover.evidence,
            log.failure_hint()
        );
    }

    let pacman_rollback = m6_verifications
        .get("container_native_linux_pacman_rollback_upgrade_preserves_old_generation")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Pacman/Arch package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        pacman_rollback.status,
        "completed",
        "Pacman/Arch rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-fs`",
        "`agent-harbor-cli`",
        "Pacman preserves `AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "Pacman status 0",
        "`pacman -U --noconfirm`",
        "new post-failure `/usr/bin/ah` runner",
        "cleanup refuses N until old runners exit",
    ] {
        assert!(
            pacman_rollback.description.contains(term),
            "Pacman/Arch rollback proof must mention `{term}`; description={:?}; {}",
            pacman_rollback.description,
            log.failure_hint()
        );
    }

    let pacman_ai_tools_rollback = m6_verifications
        .get("container_native_linux_pacman_ai_tools_rollback_upgrade_preserves_installed_version")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Pacman/Arch AI-tools package-manager rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        pacman_ai_tools_rollback.status,
        "completed",
        "Pacman/Arch AI-tools rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`/usr/bin/codex --hold ...`",
        "Pacman preserves `AH_DAEMON_UPGRADE_FAULT=before-adoption`",
        "Pacman status 0",
        "`pacman -U --noconfirm`",
        "whether the package database records N+1",
        "new post-failure `/usr/bin/codex` invocation",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            pacman_ai_tools_rollback.description.contains(term),
            "Pacman/Arch AI-tools rollback proof must mention `{term}`; description={:?}; {}",
            pacman_ai_tools_rollback.description,
            log.failure_hint()
        );
    }

    let pacman_ai_tools_post_takeover = m6_verifications
        .get("container_native_linux_pacman_ai_tools_post_takeover_rollback_upgrade_restores_previous_daemon")
        .unwrap_or_else(|| {
            panic!(
                "M6 must track the Pacman/Arch AI-tools post-takeover rollback proof separately; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        pacman_ai_tools_post_takeover.status,
        "completed",
        "Pacman/Arch AI-tools post-takeover rollback proof must be marked completed after its target was added; {}",
        log.failure_hint()
    );
    for term in [
        "`agent-harbor-ai-tools`",
        "deterministic shell payload fixtures",
        "`AH_DAEMON_ACTIVATION_FAULT=after-successor-before-publication`",
        "Pacman preserves both",
        "`post_upgrade`",
        "successor daemon takeover",
        "daemon rollback success",
        "restored to N from a new live process",
        "post-failure direct and recorded `codex` launches still use N",
        "`pacman -U --noconfirm`",
        "whether the package database records N+1",
        "new direct and recorded `codex` launches use N+1",
        "cleanup refuses N until old AI-tool runners exit",
    ] {
        assert!(
            pacman_ai_tools_post_takeover.description.contains(term)
                || pacman_ai_tools_post_takeover
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Pacman/Arch AI-tools post-takeover rollback proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            pacman_ai_tools_post_takeover.description,
            pacman_ai_tools_post_takeover.evidence,
            log.failure_hint()
        );
    }

    let broad_prepared_guest_gate = m6_verifications
        .get("prepared_guest_runs_start_from_base_artifact_and_cleanup")
        .unwrap_or_else(|| {
            panic!(
                "M6 must keep the broad prepared guest base-artifact gate; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        broad_prepared_guest_gate.status,
        "pending",
        "The broad prepared guest lifecycle release gate must remain pending until package-upgrade, VM, and disposable-host coverage are implemented; {}",
        log.failure_hint()
    );
    let broad_base_recipe_gate = m6_verifications
        .get("prepared_guest_base_recipe_validates_agent_harbor_dev_prereqs")
        .unwrap_or_else(|| {
            panic!(
                "M6 must keep the broad prepared guest base-recipe gate; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        broad_base_recipe_gate.status,
        "pending",
        "The broad prepared guest base-recipe gate must remain pending until Incus package-workload, VM, and disposable-host recipes are implemented; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-native-linux-package-base-images`",
        "`just test-prepared-incus-snapshot-recipe`",
        "`just test-incus-deb-package-base`",
        "remaining Incus package-workload images",
        "VM base-snapshot recipes",
        "macOS/Windows disposable-host profiles",
        "package-manager workload prerequisites outside Docker are not fully implemented",
    ] {
        assert!(
            broad_base_recipe_gate.description.contains(term)
                || broad_base_recipe_gate
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Prepared guest base-recipe gate must mention `{term}`; description={:?}; evidence={:?}; {}",
            broad_base_recipe_gate.description,
            broad_base_recipe_gate.evidence,
            log.failure_hint()
        );
    }
    let broad_evidence_gate = m6_verifications
        .get("package_upgrade_evidence_bundle_contains_required_artifacts")
        .unwrap_or_else(|| {
            panic!(
                "M6 must keep the broad package evidence bundle gate; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        broad_evidence_gate.status,
        "pending",
        "The broad package evidence bundle gate must remain pending until decoded sessions and non-Docker platforms are implemented; {}",
        log.failure_hint()
    );
    for term in [
        "`just test-linux-package-activation-gate`",
        "release-mode fail-closed validation",
        "developer-mode capability-aware non-release summaries",
        "`just test-incus-native-linux-deb-upgrade`",
        "`just test-incus-native-linux-deb-rollback-upgrade`",
        "`just test-incus-native-linux-deb-post-takeover-rollback-upgrade`",
        "`just test-incus-native-linux-rpm-upgrade`",
        "`just test-incus-native-linux-rpm-rollback-upgrade`",
        "`just test-incus-native-linux-rpm-post-takeover-rollback-upgrade`",
        "`just test-incus-native-linux-pacman-rollback-upgrade`",
        "`just test-incus-native-linux-pacman-post-takeover-rollback-upgrade`",
        "`just test-native-linux-package-post-takeover-rollback-evidence-gate`",
        "eight nested DEB/RPM/APK/Pacman core and AI-tools publication-failure rollback proof evidence directories",
        "Decoded real third-party adapter session events with mocked LLM",
        "VM package workloads",
        "macOS",
        "Windows",
        "full release gates remain outstanding",
    ] {
        assert!(
            broad_evidence_gate.description.contains(term)
                || broad_evidence_gate
                    .evidence
                    .as_ref()
                    .is_some_and(|evidence| evidence.contains(term)),
            "Broad package evidence gate must mention `{term}` after the Linux coverage policy gate was added; description={:?}; evidence={:?}; {}",
            broad_evidence_gate.description,
            broad_evidence_gate.evidence,
            log.failure_hint()
        );
    }
    assert_all_present(
        "M6 remaining broad host-side package harness gaps",
        m6,
        &[
            "- [ ] Build the full host-side package-upgrade harness that starts from maintained Docker, Incus, VM, or disposable-host base artifacts.",
            "- [ ] Integrate the lease helper with the full host-side package-upgrade harness and backend cleanup/restore executors.",
            "- [X] Add the Linux-verifiable operator stale-lease maintenance runbook proof with evidence-gated stale/quarantine clearing.",
            "- [X] Add separate fast local package contract tests and slow container/VM release-gate tests.",
            "- [X] Add per-test log files and concise failure summaries for completed Linux-verifiable package/prepared harness slices.",
            "- [ ] Export per-guest evidence directories and compact host-side failure summaries from the full host-side package-upgrade harness.",
            "- [X] Gate developer convenience runs by host capability while keeping release-gate container/VM jobs mandatory.",
        ],
        &log,
    );
    assert_all_present(
        "M6 Docker prepared guest lifecycle and evidence-gate non-goals",
        m6,
        &[
            "This is Docker-only and does not claim Incus snapshots",
            "VM snapshots",
            "macOS/Windows disposable hosts",
            "package-upgrade driver integration",
            "real-adapter mocked-LLM sessions",
            "non-Docker portable platform coverage",
            "rollback",
            "full release gates",
            "broader package-manager/container/VM rollback coverage",
            "Decoded real third-party adapter session events with mocked LLM",
            "The prepared guest capability/inventory slice is covered by `just test-prepared-guest-capabilities`",
            "does not run Incus restores, VM restores, macOS/Windows package upgrades, or full M6 release gates",
            "unavailable backends are recorded with explicit reasons",
            "The Linux portable slice is covered by `just test-portable-linux-evidence-gate`, which validates the portable tarball Docker proof evidence directory",
            "The completed Linux-slice coverage policy is covered by `just test-linux-package-activation-gate`",
            "release-mode fail-closed validation and developer-mode capability-aware non-release summaries",
            "VM package workloads",
            "The log-hygiene gate satisfies the per-test log file and concise",
            "slow native package matrices",
            "Docker base-image builders",
            "AppImage bundler",
            "QEMU/libvirt VM restore executors",
            "does not claim decoded real third-party adapter sessions with mocked LLM, Incus, VM, macOS, Windows, AppImage auto-update, broader package-manager/container/VM rollback coverage, or full release gates",
        ],
        &log,
    );
    // V8: the forward-looking scope lists no longer promise AppImage
    // auto-update or non-Docker AppImage coverage, because the Linux AppImage
    // activation channel was retired on 2026-11-18 (BPP-M2n). Completed
    // entries and slice histories keep their dated "does not claim" wording.
    let next_steps = milestones
        .lines()
        .find(|line| line.trim_start().starts_with(":next_steps:"))
        .expect("the Document properties must have :next_steps:");
    let forward_looking_m6_paragraphs = [
        (
            "the first M6 slice's outstanding list",
            org_text_between(
                m6,
                "This Linux Docker matrix is deliberately not the full M6 package matrix.",
                "Those remain outstanding before M6 can be marked complete.",
            ),
        ),
        (
            "the Docker base-image slice's outstanding list",
            org_text_between(
                m6,
                "The Docker base-image slice is still not the full prepared-environment",
                "outstanding and are tracked below.",
            ),
        ),
        (
            "the raw matrix evidence-export slice's outstanding list",
            org_text_between(m6, "This completes the raw/prepared", "remain outstanding."),
        ),
        (
            "the log-hygiene gate's non-claims",
            org_text_between(
                m6,
                "The log-hygiene gate satisfies the per-test log file and concise",
                "full M6/M7 release-gate orchestration.",
            ),
        ),
        (
            "the broad evidence-bundle entry's outstanding list",
            org_text_between(
                m6,
                "Decoded real third-party adapter session events with mocked LLM, VM package workloads",
                "remain outstanding.",
            ),
        ),
    ];
    for (context, paragraph) in forward_looking_m6_paragraphs {
        let paragraph = paragraph
            .unwrap_or_else(|| panic!("M6 must still contain {context}; {}", log.failure_hint()));
        assert_all_absent(
            &format!("M6 {context}"),
            paragraph,
            &["AppImage auto-update", "portable/AppImage"],
            &log,
        );
    }
    assert_all_absent(
        "Document :next_steps:",
        next_steps,
        &[
            "AppImage auto-update",
            "portable/AppImage platform coverage",
        ],
        &log,
    );
    assert_all_present(
        "Document :next_steps:",
        next_steps,
        &["non-Docker portable platform coverage"],
        &log,
    );
    assert!(
        !m6.contains("- [ ] Add per-test log files and concise failure summaries."),
        "M6 must not leave the package/prepared log-hygiene slice listed as unchecked after the gate was added; {}",
        log.failure_hint()
    );
    assert!(
        !m6.contains("- [ ] Implement actual Incus image/snapshot restore and cleanup executors."),
        "M6 must not leave the Incus image/snapshot lifecycle proof listed as an unchecked outstanding task after the proof was added; {}",
        log.failure_hint()
    );
    assert!(
        !m6.contains("- [ ] Add a Pacman/Arch AI-tools package-manager post-takeover publication-failure rollback proof."),
        "M6 must not leave the Pacman/Arch AI-tools post-takeover rollback proof listed as unchecked after the proof was added; {}",
        log.failure_hint()
    );
}

#[test]
fn verify_m7_operator_docs_and_cleanup_policy_locked_by_status_lint() {
    let log = TestLog::new("verify_m7_operator_docs_and_cleanup_policy_locked_by_status_lint");
    let hot_upgrades = read_repo("specs/Daemon-Hot-Upgrades.md", &log);
    let packaging = read_repo("specs/Packaging.md", &log);
    let milestones = read_repo(
        "milestones/Installed-Version-Activation.milestones.org",
        &log,
    );

    let observability = markdown_section(&hot_upgrades, "## Observability")
        .expect("Daemon-Hot-Upgrades.md must have Observability section");
    assert_all_present(
        "Daemon-Hot-Upgrades.md Observability section",
        &observability,
        &[
            "operator-visible upgrade events",
            "`upgrade_id`",
            "`old_generation`",
            "`new_generation`",
            "`installed_version_id`",
            "`runtime_channel`",
            "`listener_name`",
            "`session_id`",
            "`runner_pid`",
            "`runner_version_id`",
            "Common failure outcomes",
            "Listener handoff failure before commit",
            "Successor validation or startup failure",
            "Client drain timeout after commit",
            "Old generation exit failure",
            "The old daemon remains current",
            "Do not remove the old payload until its live reference is gone",
        ],
        &log,
    );

    let event_table = parse_first_table(&observability);
    assert_table_headers(
        "Daemon-Hot-Upgrades.md operator event semantics",
        &event_table,
        &["Event", "Meaning", "Operator action"],
        &log,
    );
    let events_by_name = table_by_first_column(&event_table);
    let required_events = [
        EventRequirement {
            event: "`daemon.upgrade.requested`",
            terms: &["activation hook", "`upgrade_id`"],
        },
        EventRequirement {
            event: "`daemon.upgrade.negotiated`",
            terms: &["peer validation", "protocol-version negotiation"],
        },
        EventRequirement {
            event: "`daemon.upgrade.listener_handoff_started`",
            terms: &["control, REST, ACP, recorder", "reconnects are expected"],
        },
        EventRequirement {
            event: "`daemon.upgrade.listener_handoff_failed`",
            terms: &["listener", "Retry activation"],
        },
        EventRequirement {
            event: "`daemon.upgrade.session_adopted`",
            terms: &["adopted a live runner", "No action"],
        },
        EventRequirement {
            event: "`daemon.upgrade.session_unreachable`",
            terms: &["runner PID", "stale references"],
        },
        EventRequirement {
            event: "`daemon.upgrade.client_drain_started`",
            terms: &["REST, SSE, WebSocket, or ACP", "reconnect"],
        },
        EventRequirement {
            event: "`daemon.upgrade.committed`",
            terms: &["serving generation", "Old payloads stay on disk"],
        },
        EventRequirement {
            event: "`daemon.upgrade.rolled_back`",
            terms: &["previous generation remains current", "`rollback_reason`"],
        },
        EventRequirement {
            event: "`daemon.upgrade.old_generation_exited`",
            terms: &["previous daemon", "No action"],
        },
    ];
    assert_eq!(
        events_by_name.len(),
        required_events.len(),
        "Observability event table must contain only the required upgrade events; rows={:?}; {}",
        events_by_name.keys().collect::<Vec<_>>(),
        log.failure_hint()
    );
    for requirement in required_events {
        assert_row_mentions(&events_by_name, requirement.event, requirement.terms, &log);
    }

    let failure_table = parse_table_after_marker(&observability, "Common failure outcomes", &log);
    assert_table_headers(
        "Daemon-Hot-Upgrades.md common failure outcomes",
        &failure_table,
        &["Outcome", "Events", "Result for operators"],
        &log,
    );
    let failures_by_outcome = table_by_first_column(&failure_table);
    for (outcome, terms) in [
        (
            "Success",
            &[
                "`daemon.upgrade.committed`",
                "Old runner payloads remain until cleanup proves they are unused",
            ][..],
        ),
        (
            "Success with unreachable stale runner",
            &[
                "`daemon.upgrade.session_unreachable`",
                "cleanup must keep that installed version",
            ],
        ),
        (
            "Listener handoff failure before commit",
            &[
                "`daemon.upgrade.listener_handoff_failed`",
                "`daemon.upgrade.rolled_back`",
                "old daemon remains current",
            ],
        ),
        (
            "Successor validation or startup failure",
            &["Activation fails without publishing the new current pointer"],
        ),
        (
            "Client drain timeout after commit",
            &["Long-lived clients should reconnect"],
        ),
        (
            "Old generation exit failure",
            &["Do not remove the old payload until its live reference is gone"],
        ),
    ] {
        assert_row_mentions(&failures_by_outcome, outcome, terms, &log);
    }

    let cleanup = markdown_section(
        &packaging,
        "### Cleanup, Final Uninstall, and Forced Destructive Uninstall",
    )
    .expect("Packaging.md must have cleanup/final-uninstall/forced-uninstall section");
    assert_all_present(
        "Packaging.md cleanup policy section",
        &cleanup,
        &[
            "no normal package operation deletes an installed version while a live daemon, runner, mount host, mapped shim, voice runtime, or external reference points at it",
            "Normal cleanup is retention maintenance",
            "Final uninstall is the ordinary package-manager removal path",
            "Forced destructive uninstall is an explicit operator action",
            "data-loss wording",
            "must not silently remove arbitrary user workspaces",
        ],
        &log,
    );
    let cleanup_table = parse_first_table(&cleanup);
    assert_table_headers(
        "Packaging.md cleanup policy table",
        &cleanup_table,
        &[
            "Channel",
            "Normal cleanup and probes",
            "Final uninstall",
            "Forced destructive uninstall",
        ],
        &log,
    );
    let cleanup_by_channel = table_by_first_column(&cleanup_table);
    assert!(
        !cleanup_by_channel.contains_key("Linux AppImage"),
        "Packaging.md cleanup policy table still has the retired `Linux AppImage` row; rows={:?}; {}",
        cleanup_by_channel.keys().collect::<Vec<_>>(),
        log.failure_hint()
    );
    let cleanup_requirements = [
        CleanupRequirement {
            channel: "Nix profile/home-manager",
            normal_terms: &["external immutable", "`/nix/store`", "GC roots"],
            final_terms: &["Home Manager/profile activation wiring", "pinned"],
            forced_terms: &["Stop the user service", "normal Nix garbage collection"],
        },
        CleanupRequirement {
            channel: "Linux native packages",
            normal_terms: &["`/var/lib/agent-harbor/versions/<version>/`", "non-current"],
            final_terms: &["`/usr/bin/ah` launcher", "service metadata"],
            forced_terms: &[
                "unmount AgentHarborFS mounts",
                "purge Agent Harbor package/service files",
            ],
        },
        CleanupRequirement {
            channel: "Portable tarball",
            normal_terms: &["Probe side-by-side extracted tarball roots", "never delete"],
            final_terms: &["stable launchers", "leave extracted tarball directories"],
            forced_terms: &[
                "delete extracted tarball roots only when the operator explicitly supplies those paths",
            ],
        },
        CleanupRequirement {
            channel: "macOS DMG/cask",
            normal_terms: &[
                "user activation-store versions",
                "privileged helper versions",
            ],
            final_terms: &[
                "LaunchAgent",
                "LaunchDaemon",
                "app drag-to-trash alone is not final uninstall",
            ],
            forced_terms: &[
                "Boot out LaunchAgent/LaunchDaemon jobs",
                "administrator confirmation",
            ],
        },
        CleanupRequirement {
            channel: "Homebrew formula",
            normal_terms: &["old Cellar kegs", "pinned by a live runner"],
            final_terms: &["formula/cask wrappers", "pinned kegs"],
            forced_terms: &["Stop Homebrew services", "`brew cleanup`"],
        },
        CleanupRequirement {
            channel: "Windows NSIS/MSI",
            normal_terms: &[
                "`%ProgramData%\\Agent Harbor\\versions\\<version>\\`",
                "`%LOCALAPPDATA%\\Agent Harbor\\versions\\<version>\\`",
            ],
            final_terms: &["stable `ah.exe` launchers", "installer registry entries"],
            forced_terms: &["unmount WinFsp mounts", "`MoveFileEx` delayed deletion"],
        },
    ];
    assert_eq!(
        cleanup_by_channel.len(),
        cleanup_requirements.len(),
        "Cleanup policy table must cover exactly the canonical package families; rows={:?}; {}",
        cleanup_by_channel.keys().collect::<Vec<_>>(),
        log.failure_hint()
    );
    for requirement in cleanup_requirements {
        assert_cleanup_requirement(&cleanup_by_channel, requirement, &log);
    }

    let m7 = org_milestone_section(&milestones, "M7").expect("M7 must exist");
    let justfile = read_repo("Justfile", &log);
    assert_all_present(
        "Package activation release gate Just targets",
        &justfile,
        &[
            "test-package-activation-release-gate *args:",
            "run-package-activation-release-gate.sh \"$@\"",
            "test-package-activation-release-gate-self-test:",
            "run-package-activation-release-gate.sh --self-test",
        ],
        &log,
    );
    let package_activation_release_gate_design = read_repo(
        "tests/package-release-gate/Package-Activation-Release-Gate-Test-Design.md",
        &log,
    );
    assert_all_present(
        "Package activation release gate design",
        &package_activation_release_gate_design,
        &[
            "top-level package activation release policy layer",
            "does not produce activation evidence",
            "fixture-backed policy tests only",
            "do not satisfy the full production release gate",
            "Nix Home Manager",
            "NixOS system package",
            "`agent-harbor/nixpkgs` fork",
            "Debian native Linux",
            "RPM native Linux",
            "APK native Linux",
            "Pacman native Linux",
            "Linux portable tarball (`linux-portable-tarball` /",
            "Homebrew",
            "macOS app bundle, DMG, or cask",
            "Windows NSIS",
            "Windows MSI",
            "container, VM, or disposable",
            "`coverage.rollback`",
            "`coverage.post_takeover_rollback`",
            "post-takeover publication-failure rollback coverage",
            "local-simulator-only evidence",
            "wrong family or producer evidence",
            "The end-user Docker image is discontinued",
            "must not be cited as real macOS, Windows, VM, or package-manager evidence",
        ],
        &log,
    );
    // The Docker rolling-replacement family left the gate with the end-user
    // image (Packaging.md, "Discontinued: the Docker image", 2026-11-21).
    assert_all_absent(
        "Package activation release gate design after the Docker image discontinuation",
        &package_activation_release_gate_design,
        &[
            "Docker rolling replacement (`docker-rolling-replacement`",
            "boundary-only",
        ],
        &log,
    );
    let package_activation_release_gate_script = read_repo(
        "tests/package-release-gate/run-package-activation-release-gate.sh",
        &log,
    );
    assert_all_present(
        "Package activation release gate script",
        &package_activation_release_gate_script,
        &[
            "agent-harbor.package-activation-release-gate.v1",
            "agent-harbor.package-activation-evidence.v1",
            "target/test-logs/package-activation-release-gate/$run_id",
            "package_activation_release_gate_self_test passed",
            "release-linux-only",
            "release-local-simulator",
            "release-wrong-family",
            "release-wrong-producer",
            "release-missing-rollback-coverage",
            "release-failing-rollback-coverage",
            "release-missing-post-takeover-rollback-coverage",
            "release-failing-post-takeover-rollback-coverage",
            "release-retired-docker-family",
            "unexpected package family/channel evidence docker-rolling-replacement/docker-image",
            "post_takeover_rollback",
        ],
        &log,
    );
    assert_all_absent(
        "Package activation release gate script after the Docker image discontinuation",
        &package_activation_release_gate_script,
        &[
            "release-docker-in-place",
            "Docker boundary proof must be an object",
            "RequiredFamily(\"docker-rolling-replacement\"",
        ],
        &log,
    );
    assert_all_present(
        "M7 documentation deliverables",
        m7,
        &[
            ":status: planned",
            "- [X] Document operator-visible upgrade events and failure handling.",
            "- [X] Document cleanup and forced-uninstall behavior for every package family.",
            "- [X] Add fixture-backed release-gate policy checks that fail when a standard non-Docker package family lacks passing container-backed, VM-backed, or disposable-host-backed activation, upgrade, rollback, post-takeover rollback, and cleanup evidence, or when Docker lacks rolling-replacement boundary evidence.",
            "- [X] Update user-facing installation and upgrade docs.",
            "- [X] Run the full repository validation suite for the reviewed change set.",
            "- [ ] Satisfy the production package-family activation release gate with passing container-backed, VM-backed, or disposable-host-backed coverage evidence for every standard release package family. The Docker rolling-replacement family left the gate with the end-user Docker image (specs/Packaging.md, \"Discontinued: the Docker image\", approved by Zahary Karadjov, 2026-11-21).",
        ],
        &log,
    );
    let m7_verifications = parse_verification_entries(m7);
    let status_lint = m7_verifications
        .get("verify_m7_operator_docs_and_cleanup_policy_locked_by_status_lint")
        .unwrap_or_else(|| {
            panic!(
                "M7 must track the focused status-lint documentation proof; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        status_lint.status,
        "completed",
        "M7 focused status-lint documentation proof must be completed; {}",
        log.failure_hint()
    );
    for term in [
        "operator-visible upgrade event semantics",
        "Nix/Home Manager",
        "native Linux packages",
        "portable tarball",
        "macOS DMG/cask",
        "Homebrew formula",
        "Windows NSIS/MSI",
        "Docker image",
        "M7 remains planned",
        "`just test-rust-package ah-cli --test milestone_lint_installed_version_activation_docs`",
    ] {
        assert!(
            status_lint.description.contains(term)
                || status_lint.evidence.as_ref().is_some_and(|evidence| evidence.contains(term)),
            "M7 focused status-lint proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            status_lint.description,
            status_lint.evidence,
            log.failure_hint()
        );
    }
    // V10: the retired Linux AppImage channel leaves the M7 channel lists.
    assert_all_absent(
        "M7 focused status-lint proof description",
        &status_lint.description,
        &["Linux AppImage"],
        &log,
    );
    let user_docs = m7_verifications
        .get("verify_user_install_upgrade_docs_describe_installed_version_model")
        .unwrap_or_else(|| {
            panic!(
                "M7 must track the user-facing install/upgrade documentation proof; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        user_docs.status,
        "completed",
        "M7 user-facing install/upgrade documentation proof must be completed; {}",
        log.failure_hint()
    );
    for term in [
        "README.md",
        "docs/Installing-And-Upgrading.md",
        "installed-version activation model",
        "Nix/Home Manager smooth-upgrade workflow",
        "native Linux",
        "portable tarball",
        "Homebrew/macOS/Windows",
        "Docker rolling replacement",
        "cleanup/forced uninstall",
        "`just test-rust-package ah-cli --test milestone_lint_installed_version_activation_docs`",
    ] {
        assert!(
            user_docs.description.contains(term)
                || user_docs.evidence.as_ref().is_some_and(|evidence| evidence.contains(term)),
            "M7 user docs proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            user_docs.description,
            user_docs.evidence,
            log.failure_hint()
        );
    }
    assert_all_absent(
        "M7 user docs proof description",
        &user_docs.description,
        &["native Linux, AppImage, portable tarball"],
        &log,
    );
    let release_gate = m7_verifications
        .get("package_activation_release_gate_self_test_fails_closed_for_missing_family_coverage")
        .unwrap_or_else(|| {
            panic!(
                "M7 must track the package activation release-gate self-test proof; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        release_gate.status,
        "completed",
        "M7 package activation release-gate self-test proof must be completed; {}",
        log.failure_hint()
    );
    for term in [
        "top-level package activation release-gate policy checker",
        "Nix Home Manager",
        "NixOS system package",
        "agent-harbor/nixpkgs fork",
        "Debian",
        "RPM",
        "APK",
        "Pacman",
        "Linux portable tarball",
        "Homebrew",
        "macOS app bundle/DMG or cask",
        "Windows NSIS",
        "Windows MSI",
        "Docker rolling-replacement",
        "missing",
        "malformed",
        "failing",
        "non-release",
        "local-simulator-only",
        "stale",
        "wrong-family",
        "wrong-producer",
        "Linux-only",
        "missing rollback coverage",
        "failing rollback coverage",
        "missing post-takeover publication-failure rollback coverage",
        "failing post-takeover publication-failure rollback coverage",
        "`coverage.rollback`",
        "`coverage.post_takeover_rollback`",
        "Docker rolling-replacement summaries remain boundary-only",
        "Docker in-place-hot-upgrade",
        "`just test-package-activation-release-gate-self-test`",
        "`target/test-logs/package-activation-release-gate/<run-id>/self-test-summary.json`",
        "does not produce real macOS, Windows, VM, or disposable-host activation evidence",
        "production macOS, Windows, VM, and disposable-host evidence remains outstanding",
    ] {
        assert!(
            release_gate.description.contains(term)
                || release_gate.evidence.as_ref().is_some_and(|evidence| evidence.contains(term)),
            "M7 package activation release-gate proof must mention `{term}`; description={:?}; evidence={:?}; {}",
            release_gate.description,
            release_gate.evidence,
            log.failure_hint()
        );
    }
    assert_all_absent(
        "M7 package activation release-gate proof description",
        &release_gate.description,
        &["tarball/AppImage"],
        &log,
    );
    let pending_gate = "verify_all_package_activation_gates_green";
    let entry = m7_verifications.get(pending_gate).unwrap_or_else(|| {
        panic!(
            "M7 must keep broad pending verification `{pending_gate}`; {}",
            log.failure_hint()
        )
    });
    assert_eq!(
        entry.status,
        "pending",
        "M7 verification `{pending_gate}` must remain pending; {}",
        log.failure_hint()
    );
    for completed_gate in ["just test-rust", "just lint-rust", "prek run"] {
        let entry = m7_verifications.get(completed_gate).unwrap_or_else(|| {
            panic!(
                "M7 must track completed repository validation `{completed_gate}`; {}",
                log.failure_hint()
            )
        });
        assert_eq!(
            entry.status,
            "completed",
            "M7 repository validation `{completed_gate}` must be completed; {}",
            log.failure_hint()
        );
        for term in ["347fad1957487499f87cd65aaef4a4ea0bf2dded", "2026-05-28"] {
            assert!(
                entry.evidence.as_ref().is_some_and(|evidence| evidence.contains(term)),
                "M7 repository validation `{completed_gate}` evidence must mention `{term}`; evidence={:?}; {}",
                entry.evidence,
                log.failure_hint()
            );
        }
    }
}

#[test]
fn verify_installed_version_milestones_do_not_overclaim_completion() {
    let log = TestLog::new("verify_installed_version_milestones_do_not_overclaim_completion");
    let milestones = read_repo(
        "milestones/Installed-Version-Activation.milestones.org",
        &log,
    );

    let expected_statuses = [
        ("M0", "completed"),
        ("M1", "completed"),
        ("M2", "in_progress"),
        ("M3", "in_progress"),
        ("M4", "planned"),
        ("M5", "planned"),
        ("M6", "in_progress"),
        ("M7", "planned"),
    ];
    for (milestone_id, expected_status) in expected_statuses {
        let section = org_milestone_section(&milestones, milestone_id)
            .unwrap_or_else(|| panic!("{milestone_id} must exist; {}", log.failure_hint()));
        let status = milestone_status(section)
            .unwrap_or_else(|| panic!("{milestone_id} must have :status:; {}", log.failure_hint()));
        assert_eq!(
            status,
            expected_status,
            "{milestone_id} status must not overclaim completion; {}",
            log.failure_hint()
        );

        if status == "completed" {
            assert!(
                !section.contains("- [ ]"),
                "{milestone_id} is completed but still has unchecked tasks or deliverables; {}",
                log.failure_hint()
            );
            let incomplete_verifications: Vec<_> = parse_verification_entries(section)
                .into_iter()
                .filter(|(_, entry)| matches!(entry.status.as_str(), "" | "pending" | "failing"))
                .map(|(name, entry)| format!("{name}:{}", entry.status))
                .collect();
            assert!(
                incomplete_verifications.is_empty(),
                "{milestone_id} is completed but has incomplete verification entries: {incomplete_verifications:?}; {}",
                log.failure_hint()
            );
        }
    }

    let m7 = org_milestone_section(&milestones, "M7").expect("M7 must exist");
    assert_all_present(
        "M7 planned production gate split",
        m7,
        &[
            ":status: planned",
            "- [ ] Satisfy the production package-family activation release gate with passing container-backed, VM-backed, or disposable-host-backed coverage evidence for every standard release package family. The Docker rolling-replacement family left the gate with the end-user Docker image (specs/Packaging.md, \"Discontinued: the Docker image\", approved by Zahary Karadjov, 2026-11-21).",
            "- [ ] Keep `verify_all_package_activation_gates_green` pending until every standard release package family has passing container-backed, VM-backed, or disposable-host-backed activation, upgrade, rollback, post-takeover publication-failure rollback, and cleanup evidence.",
            "- [X] Audit completed milestone/status consistency for this 2026-05-28 Linux-verifiable documentation slice.",
            "- [ ] Keep future completed milestones limited to slices with verified passing tests and no unchecked outstanding work.",
        ],
        &log,
    );

    let m7_verifications = parse_verification_entries(m7);
    let release_gate = m7_verifications
        .get("verify_all_package_activation_gates_green")
        .unwrap_or_else(|| {
            panic!(
                "M7 must keep verify_all_package_activation_gates_green; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        release_gate.status,
        "pending",
        "M7 production package-family activation gate must remain pending until real release evidence is present; {}",
        log.failure_hint()
    );
    let status_audit = m7_verifications
        .get("verify_installed_version_milestones_do_not_overclaim_completion")
        .unwrap_or_else(|| {
            panic!(
                "M7 must track this focused milestone status-consistency audit; {}",
                log.failure_hint()
            )
        });
    assert_eq!(
        status_audit.status,
        "completed",
        "The focused milestone status-consistency audit must be recorded as completed; {}",
        log.failure_hint()
    );
    for term in [
        "only M0 and M1 are completed",
        "completed milestones have no unchecked tasks or pending verification entries",
        "M2/M3/M6 remain in progress",
        "M4/M5/M7 remain planned",
        "M7 keeps the production package-family activation gate pending",
        "`just test-rust-package ah-cli --test milestone_lint_installed_version_activation_docs`",
    ] {
        assert!(
            status_audit.description.contains(term)
                || status_audit.evidence.as_ref().is_some_and(|evidence| evidence.contains(term)),
            "M7 status-consistency audit must mention `{term}`; description={:?}; evidence={:?}; {}",
            status_audit.description,
            status_audit.evidence,
            log.failure_hint()
        );
    }
}

#[test]
fn verify_user_install_upgrade_docs_describe_installed_version_model() {
    let log = TestLog::new("verify_user_install_upgrade_docs_describe_installed_version_model");
    let readme = read_repo("README.md", &log);
    let guide = read_repo("docs/Installing-And-Upgrading.md", &log);

    // The README's upgrade text is the public one: re-run the installer, or
    // upgrade through the package manager, with the public install docs for
    // the rest (operator decision RD1 (a), Zahary Karadjov, 2026-11-23). The
    // Home Manager flow over the product flake and the pointer to
    // docs/Installing-And-Upgrading.md left the README under IS-M2 D8 and
    // IS-M8 Q5, and H1 (2026-11-21) keeps the Home Manager pointer removed
    // (milestones/2026-11-19-Install-Script-and-Nix-Route.milestones.org).
    // The installed-version model itself is checked in the guide below.
    assert_all_present(
        "README.md install/upgrade pointers",
        &readme,
        &[
            "curl -fsSL https://install.agent-harbor.com | sh",
            "To upgrade, run the install script again",
            "or use your package manager",
            "`apt upgrade`",
            "`dnf upgrade`",
            "`pacman -Syu`",
            "`apk upgrade`",
            "`brew upgrade`",
            "[Installation](https://docs.agent-harbor.com/getting-started/installation)",
        ],
        &log,
    );
    assert_all_absent(
        "README.md after the Home Manager pointer's removal (IS-M8 Q5, H1)",
        &readme,
        &["home-manager switch"],
        &log,
    );

    assert_all_present(
        "Installing and Upgrading guide installed-version model",
        &guide,
        &[
            "Agent Harbor upgrades select a new installed version for new daemon starts and new sessions.",
            "Existing `ah agent record` runners keep using the installed version they started with until they exit.",
            "activation store current pointer",
            "stable launcher target",
            "Cleanup is a separate operation and waits until live references drain",
            "Package hooks use the package-manager-neutral command `ah daemon activate-installed-version`",
        ],
        &log,
    );
    assert_all_present(
        "Installing and Upgrading guide Nix/Home Manager workflow",
        &guide,
        &[
            "nix flake update",
            "home-manager switch",
            "source checkout input",
            "Package hooks run generic `ah daemon activate-installed-version`.",
            "Daemon and runner GC roots/pins are package/module responsibilities.",
            "There is no special `ah daemon nix-*` command.",
            "Nix store paths are external immutable installed versions.",
        ],
        &log,
    );
    assert_all_present(
        "Installing and Upgrading guide native Linux workflow",
        &guide,
        &[
            "ordinary package-manager upgrade path",
            "`apt upgrade`",
            "`dnf upgrade`",
            "`apk upgrade`",
            "`pacman -Syu`",
            "activation hooks run `ah daemon activate-installed-version`",
            "Cleanup of old managed versions is deferred until live references drain.",
        ],
        &log,
    );
    assert_all_present(
        "Installing and Upgrading guide portable tarball workflow",
        &guide,
        &[
            "## Portable Tarball",
            "Portable tarball installs need side-by-side roots plus a stable launcher/current pointer",
            "Extract each version into its own directory.",
            "Overwriting a live extracted directory voids the uninterrupted upgrade guarantee.",
            "## The Desktop App's AppImage",
            "The desktop app's AppImage is not an installed-version channel",
            "quit the app before you start the new image",
            "the channel is retired",
            "Use the portable tarball for the CLI without a package manager.",
        ],
        &log,
    );
    assert_all_absent(
        "Installing and Upgrading guide after the AppImage channel retirement",
        &guide,
        &[
            "## AppImage and Portable Tarball",
            "AppImage and portable tarball installs need side-by-side roots",
            "or AppImage path voids",
        ],
        &log,
    );
    assert_all_present(
        "Installing and Upgrading guide remaining package families",
        &guide,
        &[
            "Homebrew, macOS app or cask installs, and Windows NSIS/MSI installs",
            "side-by-side/stable launcher behavior",
            "Package-family release evidence is required before claiming production smooth upgrade",
        ],
        &log,
    );
    // The guide's Docker section went with the end-user image (Packaging.md,
    // "Discontinued: the Docker image", 2026-11-21).
    assert_all_absent(
        "Installing and Upgrading guide after the Docker image discontinuation",
        &guide,
        &[
            "## Docker",
            "Docker uses rolling replacement only.",
            "does not provide an in-place daemon hot upgrade inside a running Docker container",
            "ghcr.io/agent-harbor/agent-harbor",
        ],
        &log,
    );
    assert_all_present(
        "Installing and Upgrading guide cleanup and troubleshooting",
        &guide,
        &[
            "Normal cleanup refuses live references.",
            "Forced destructive uninstall is explicit.",
            "It may terminate daemons, sessions, mounts, helpers, or packaged tools",
            "Activation store/current pointer",
            "Live references",
            "Upgrade events",
            "`ah daemon cleanup-installed-version`",
            "Do not delete old roots just because a package-manager upgrade completed.",
        ],
        &log,
    );
}

struct MatrixRequirement {
    area: &'static str,
    current_terms: &'static [&'static str],
    coverage_terms: &'static [&'static str],
    owner_terms: &'static [&'static str],
}

struct ReleaseGateRequirement {
    family: &'static str,
    milestone: &'static str,
    test_name: &'static str,
    description_terms: &'static [&'static str],
}

struct EventRequirement {
    event: &'static str,
    terms: &'static [&'static str],
}

struct CleanupRequirement {
    channel: &'static str,
    normal_terms: &'static [&'static str],
    final_terms: &'static [&'static str],
    forced_terms: &'static [&'static str],
}

#[derive(Debug)]
struct VerificationEntry {
    description: String,
    evidence: Option<String>,
    status: String,
}

fn assert_matrix_requirement(
    matrix_by_area: &BTreeMap<String, Vec<String>>,
    requirement: MatrixRequirement,
    log: &TestLog,
) {
    let row = matrix_by_area.get(requirement.area).unwrap_or_else(|| {
        panic!(
            "M0 current-state gap matrix missing `{}`; rows={:?}; {}",
            requirement.area,
            matrix_by_area.keys().collect::<Vec<_>>(),
            log.failure_hint()
        )
    });
    assert_eq!(
        row.len(),
        4,
        "matrix row `{}` must have four columns; row={row:?}; {}",
        requirement.area,
        log.failure_hint()
    );
    for term in requirement.current_terms {
        assert!(
            row[1].contains(term),
            "matrix row `{}` Current implementation must mention `{term}`; row={row:?}; {}",
            requirement.area,
            log.failure_hint()
        );
    }
    for term in requirement.coverage_terms {
        assert!(
            row[2].contains(term),
            "matrix row `{}` Existing coverage must mention `{term}`; row={row:?}; {}",
            requirement.area,
            log.failure_hint()
        );
    }
    for term in requirement.owner_terms {
        assert!(
            row[3].contains(term),
            "matrix row `{}` Required gap owner must mention `{term}`; row={row:?}; {}",
            requirement.area,
            log.failure_hint()
        );
    }
}

fn assert_cleanup_requirement(
    table_by_first_column: &BTreeMap<String, Vec<String>>,
    requirement: CleanupRequirement,
    log: &TestLog,
) {
    let row = table_by_first_column.get(requirement.channel).unwrap_or_else(|| {
        panic!(
            "cleanup policy table missing `{}`; rows={:?}; {}",
            requirement.channel,
            table_by_first_column.keys().collect::<Vec<_>>(),
            log.failure_hint()
        )
    });
    assert_eq!(
        row.len(),
        4,
        "cleanup row `{}` must have four columns; row={row:?}; {}",
        requirement.channel,
        log.failure_hint()
    );
    for term in requirement.normal_terms {
        assert!(
            row[1].contains(term),
            "cleanup row `{}` Normal cleanup must mention `{term}`; row={row:?}; {}",
            requirement.channel,
            log.failure_hint()
        );
    }
    for term in requirement.final_terms {
        assert!(
            row[2].contains(term),
            "cleanup row `{}` Final uninstall must mention `{term}`; row={row:?}; {}",
            requirement.channel,
            log.failure_hint()
        );
    }
    for term in requirement.forced_terms {
        assert!(
            row[3].contains(term),
            "cleanup row `{}` Forced uninstall must mention `{term}`; row={row:?}; {}",
            requirement.channel,
            log.failure_hint()
        );
    }
}

fn assert_all_present(context: &str, content: &str, required_terms: &[&str], log: &TestLog) {
    let normalized_content = normalize_whitespace(content);
    for term in required_terms {
        let normalized_term = normalize_whitespace(term);
        assert!(
            content.contains(term) || normalized_content.contains(&normalized_term),
            "{context} must mention `{term}`; {}",
            log.failure_hint()
        );
    }
}

/// Asserts that none of `forbidden_terms` occurs in `content`, comparing both
/// verbatim and with whitespace normalized so a reflowed paragraph cannot hide
/// a forbidden phrase across a line break.
fn assert_all_absent(context: &str, content: &str, forbidden_terms: &[&str], log: &TestLog) {
    let normalized_content = normalize_whitespace(content);
    for term in forbidden_terms {
        let normalized_term = normalize_whitespace(term);
        assert!(
            !content.contains(term) && !normalized_content.contains(&normalized_term),
            "{context} must not mention `{term}`; {}",
            log.failure_hint()
        );
    }
}

fn normalize_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn assert_table_headers(context: &str, rows: &[Vec<String>], expected: &[&str], log: &TestLog) {
    assert!(
        !rows.is_empty(),
        "{context} must contain a parseable table; {}",
        log.failure_hint()
    );
    let headers: Vec<_> = rows[0].iter().map(String::as_str).collect();
    assert_eq!(
        headers,
        expected,
        "{context} table headers drifted; rows={rows:#?}; {}",
        log.failure_hint()
    );
}

fn assert_row_mentions(
    table_by_first_column: &BTreeMap<String, Vec<String>>,
    key: &str,
    required_terms: &[&str],
    log: &TestLog,
) {
    let row = table_by_first_column
        .get(key)
        .unwrap_or_else(|| panic!("missing table row `{key}`; {}", log.failure_hint()));
    for term in required_terms {
        assert!(
            row.iter().any(|cell| cell.contains(term)),
            "row `{key}` must mention `{term}`; row={row:?}; {}",
            log.failure_hint()
        );
    }
}

fn markdown_section(content: &str, heading: &str) -> Option<String> {
    let heading_level = heading.chars().take_while(|ch| *ch == '#').count();
    let lines: Vec<&str> = content.lines().collect();
    let start = lines.iter().position(|line| line.trim() == heading)?;
    let mut end = lines.len();
    let mut in_fence = false;

    for (idx, line) in lines.iter().enumerate().skip(start + 1) {
        let trimmed = line.trim_start();
        let lower = trimmed.to_ascii_lowercase();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if lower.starts_with("#+begin_") {
            in_fence = true;
            continue;
        }
        if lower.starts_with("#+end_") {
            in_fence = false;
            continue;
        }
        if in_fence {
            continue;
        }

        let level = trimmed.chars().take_while(|ch| *ch == '#').count();
        if level > 0 && level <= heading_level && trimmed.chars().nth(level) == Some(' ') {
            end = idx;
            break;
        }
    }

    Some(lines[start..end].join("\n"))
}

fn markdown_table_after(content: &str, heading: &str, log: &TestLog) -> Vec<Vec<String>> {
    let section = markdown_section(content, heading).unwrap_or_else(|| {
        panic!(
            "missing Markdown section `{heading}`; {}",
            log.failure_hint()
        )
    });
    parse_first_table(&section)
}

fn org_table_after(content: &str, marker: &str, log: &TestLog) -> Vec<Vec<String>> {
    let start = content
        .find(marker)
        .unwrap_or_else(|| panic!("missing marker `{marker}`; {}", log.failure_hint()));
    parse_first_table(&content[start..])
}

fn parse_table_after_marker(content: &str, marker: &str, log: &TestLog) -> Vec<Vec<String>> {
    let start = content
        .find(marker)
        .unwrap_or_else(|| panic!("missing marker `{marker}`; {}", log.failure_hint()));
    parse_first_table(&content[start..])
}

fn parse_first_table(content: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut in_table = false;
    for line in content.lines() {
        if line.trim_start().starts_with('|') {
            in_table = true;
            let row = split_table_row(line);
            if row.iter().all(|cell| {
                !cell.is_empty()
                    && cell.chars().all(|ch| ch == '-' || ch == '+' || ch == ':' || ch == ' ')
            }) {
                continue;
            }
            rows.push(row);
        } else if in_table && !line.trim().is_empty() {
            break;
        }
    }
    rows
}

fn split_table_row(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|cell| cell.trim().to_string())
        .collect()
}

fn table_by_first_column(rows: &[Vec<String>]) -> BTreeMap<String, Vec<String>> {
    rows.iter()
        .skip(1)
        .map(|row| {
            (
                row.first().expect("table row must have first column").clone(),
                row.clone(),
            )
        })
        .collect()
}

fn parse_cli_options(section: &str) -> BTreeMap<&str, String> {
    let option_re = Regex::new(r"^- `(?P<option>--[a-z0-9-]+)(?:\s+[^`]*)?`:").unwrap();
    let mut options = BTreeMap::new();
    let mut current_option: Option<&str> = None;
    for line in section.lines() {
        if let Some(capture) = option_re.captures(line) {
            let option = capture.name("option").expect("option capture").as_str();
            options.insert(option, line.to_string());
            current_option = Some(option);
            continue;
        }

        if line.starts_with("- `") {
            current_option = None;
            continue;
        }

        if let Some(option) = current_option {
            if !line.trim().is_empty() && line.starts_with("  ") {
                options.get_mut(option).expect("current option exists").push_str(line.trim());
            }
        }
    }
    options
}

fn org_milestone_section<'a>(content: &'a str, milestone_id: &str) -> Option<&'a str> {
    let heading = format!("** {milestone_id}:");
    let start = content.find(&heading)?;
    let tail = &content[start..];
    let end = tail.find("\n** M").filter(|idx| *idx > 0).unwrap_or(tail.len());
    Some(&tail[..end])
}

/// Returns an Org subsection of a milestone (for example `*** Verification`),
/// from its heading line up to the next heading of level three or above.
fn org_subsection<'a>(section: &'a str, heading: &str) -> Option<&'a str> {
    let mut offset = 0;
    let mut start = None;
    for line in section.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(begin) = start {
            if trimmed.starts_with("*** ") || trimmed.starts_with("** ") {
                return Some(&section[begin..offset]);
            }
        } else if trimmed == heading {
            start = Some(offset);
        }
        offset += line.len();
    }
    start.map(|begin| &section[begin..])
}

/// Returns the text from the first occurrence of `start_marker` up to (not
/// including) the first occurrence of `end_marker` after it.
fn org_text_between<'a>(content: &'a str, start_marker: &str, end_marker: &str) -> Option<&'a str> {
    let start = content.find(start_marker)?;
    let end = content[start..].find(end_marker)? + start;
    Some(&content[start..end])
}

/// Returns one `- <name>...` item of a prose list, up to the next item or the
/// next blank line.
fn retired_list_item<'a>(list: &'a str, name: &str) -> Option<&'a str> {
    let start = list.find(&format!("- {name}"))?;
    let tail = &list[start + 2..];
    let end = [tail.find("\n    - "), tail.find("\n\n")]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(tail.len());
    Some(&list[start..start + 2 + end])
}

fn milestone_status(section: &str) -> Option<&str> {
    section.lines().find_map(|line| line.trim().strip_prefix(":status: "))
}

fn parse_verification_entries(section: &str) -> BTreeMap<&str, VerificationEntry> {
    let mut entries = BTreeMap::new();
    let mut current_name: Option<&str> = None;
    for line in section.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("- test_name: ") {
            entries.insert(
                name,
                VerificationEntry {
                    description: String::new(),
                    evidence: None,
                    status: String::new(),
                },
            );
            current_name = Some(name);
            continue;
        }
        let Some(name) = current_name else {
            continue;
        };
        if let Some(description) = trimmed.strip_prefix("description: ") {
            entries.get_mut(name).expect("verification entry exists").description =
                description.to_string();
        } else if let Some(evidence) = trimmed.strip_prefix("evidence: ") {
            entries.get_mut(name).expect("verification entry exists").evidence =
                Some(evidence.to_string());
        } else if let Some(status) = trimmed.strip_prefix("status: ") {
            entries.get_mut(name).expect("verification entry exists").status = status.to_string();
        }
    }
    entries
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate must live under <repo>/crates/ah-cli")
        .to_path_buf()
}

fn read_repo(path: &str, log: &TestLog) -> String {
    let full = repo_root().join(path);
    fs::read_to_string(&full)
        .unwrap_or_else(|err| {
            panic!(
                "failed to read {}: {err}; {}",
                full.display(),
                log.failure_hint()
            )
        })
        .replace("\r\n", "\n")
}

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let log_dir = repo_root().join("target/test-logs/ah-cli-milestone-lint");
        fs::create_dir_all(&log_dir).expect("create log dir");
        // The log name has to be unique per run, not just per process:
        // `TEST_NONCE` restarts at 0 in every process and Windows recycles
        // PIDs aggressively, so `<test>-<pid>-<nonce>` could name a log left
        // behind by an earlier run, and `create_new` then aborted the test
        // before its body ran. The wall-clock stamp separates runs that reuse
        // a PID; the nonce keeps logs distinct inside one process.
        let run_stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_nanos();
        let path = log_dir.join(format!(
            "{test_name}-{}-{run_stamp}-{}.log",
            std::process::id(),
            TEST_NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .unwrap_or_else(|error| panic!("create test log {}: {error}", path.display()));
        writeln!(file, "test_name={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn failure_hint(&self) -> String {
        format!("full test log: {}", self.path.display())
    }
}
