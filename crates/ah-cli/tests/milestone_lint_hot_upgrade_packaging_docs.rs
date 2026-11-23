// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct InventoryItem {
    component: String,
    channel: &'static str,
    source: &'static str,
}

#[derive(Clone, Debug)]
struct StanceRow {
    component: String,
    packaged_in: String,
    upgrade_stance: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ComponentRequirement {
    canonical: &'static str,
    aliases: &'static [&'static str],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ComponentClassification {
    KnownRequirement(ComponentRequirement),
    ExplicitlyStatelessOrOutOfScope(&'static str),
    UnknownRuntimeSensitive,
}

#[test]
fn verify_hot_upgrade_component_stance_is_complete() {
    let root = repo_root();
    let packaging = read(&root.join("specs/Packaging.md"));
    let stance_rows = parse_stance_rows(&packaging);
    assert!(
        !stance_rows.is_empty(),
        "Packaging.md must contain a parseable Packaged Component Upgrade Stance table"
    );

    let inventory = collect_package_inventory(&root);
    let channels: BTreeSet<_> = inventory.iter().map(|item| item.channel).collect();
    for expected in ["Nix", "nFPM", "Homebrew", "Electron", "Windows", "Portable"] {
        assert!(
            channels.contains(expected),
            "package inventory did not inspect the {expected} channel; inspected: {channels:?}"
        );
    }

    let mut failures = Vec::new();
    for item in &inventory {
        let requirement = match classify_component(&item.component, item.source) {
            ComponentClassification::KnownRequirement(requirement) => requirement,
            ComponentClassification::ExplicitlyStatelessOrOutOfScope(reason) => {
                failures.push(format!(
                    "{} exposes `{}` via {}, which is classified as stateless/out-of-scope ({reason}) but was still kept in the runtime inventory",
                    item.channel, item.component, item.source
                ));
                continue;
            }
            ComponentClassification::UnknownRuntimeSensitive => {
                failures.push(format!(
                    "{} exposes `{}` via {}, but the inventory test does not know which Packaging.md stance row owns it",
                    item.channel, item.component, item.source
                ));
                continue;
            }
        };

        let row = match find_stance_row(&stance_rows, requirement.aliases) {
            Some(row) => row,
            None => {
                failures.push(format!(
                    "{} exposes `{}` via {}, but Packaging.md has no upgrade stance row for {}",
                    item.channel, item.component, item.source, requirement.canonical
                ));
                continue;
            }
        };

        if row.upgrade_stance.trim().is_empty() {
            failures.push(format!(
                "Packaging.md row for {} has an empty upgrade stance",
                requirement.canonical
            ));
        }

        if !channel_is_documented(item.channel, &row.packaged_in) {
            failures.push(format!(
                "Packaging.md row for {} does not mention {} packaging; row says: {}",
                requirement.canonical, item.channel, row.packaged_in
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "hot-upgrade packaging stance coverage failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn unknown_executable_and_hook_payloads_are_not_silently_filtered() {
    assert_eq!(
        classify_component("new-session-helper", "packaging/nfpm/agent-harbor.yaml"),
        ComponentClassification::UnknownRuntimeSensitive,
        "unknown executable payloads from package manifests must stay in inventory until explicitly documented or classified"
    );
    assert_eq!(
        classify_component(
            "packaging/nfpm/scripts/postupgrade.sh",
            "packaging/nfpm/scripts/postupgrade.sh",
        ),
        ComponentClassification::UnknownRuntimeSensitive,
        "unknown package lifecycle hooks must fail closed until their hot-upgrade stance is reviewed"
    );
}

#[test]
fn unknown_portable_payloads_are_discovered_from_manifests() {
    let mut inventory = BTreeSet::new();
    collect_portable_nix_manifest(
        "nix/packages.nix",
        r#"
      new-session-helper-portable = pkgs.runCommand "new-session-helper-portable" { } ''
        mkdir -p $out/bin
        cp ${new-session-helper}/bin/new-session-helper $out/bin/new-session-helper
      '';

      ai-coding-agents-portable = pkgs.symlinkJoin {
        name = "ai-coding-agents-portable";
        paths = [
          codex-portable
          new-ai-helper
        ];
      };
        "#,
        &mut inventory,
    );

    assert_inventory_contains_unknown(
        &inventory,
        "Portable",
        "new-session-helper",
        "portable runCommand $out/bin payloads must not be filtered by a known-name list",
    );
    assert_inventory_contains_unknown(
        &inventory,
        "Portable",
        "new-ai-helper",
        "portable symlinkJoin path payloads must not be filtered by a known-name list",
    );
}

#[test]
fn known_platform_and_interpose_payloads_map_to_documented_components() {
    assert_known_component(
        "agentharborfs-interpose-shim-portable",
        "nix/packages.nix",
        "macOS/Linux interpose shims and sandbox tools",
    );
    assert_known_component(
        "libagentharborfs_interpose_shim.so",
        "packaging/nfpm/agent-harbor-fs.yaml",
        "macOS/Linux interpose shims and sandbox tools",
    );
    assert_known_component(
        "ah-billing",
        "nix/packages.nix",
        "`ah-rest-server`, `ah-admin-api`, `ah-access-pointd`, `ah-billing`",
    );
    assert_known_component("ah-migrate", "nix/packages.nix", "`ah-migrate`");
    for (component, source) in [
        ("agentharborfs-fuse-host", "nix/packages.nix"),
        ("agentharborfs-fuse-host-portable", "nix/packages.nix"),
    ] {
        assert_known_component(
            component,
            source,
            "`agentharborfs-fuse` / `agentharborfs-fuse-host`",
        );
    }
    assert_known_component(
        "codex-code-mode-host",
        "electron-app/electron-builder.yml",
        "Bundled AI tools",
    );
    // ST1 (A): `oq` in every form the packages ship it.
    for (component, source) in [
        ("oq", "nix/packages.nix"),
        ("oq-portable", "scripts/build-lightweight-packages.sh"),
        ("oq.exe", "electron-app/electron-builder.yml"),
        ("oq", "packaging/nfpm/agent-harbor.yaml"),
    ] {
        assert_known_component(component, source, "`oq`");
    }
    // ST3 (A): the polkit action policy of the nFPM packages.
    assert_known_component(
        "org.agentharbor.approval.policy",
        "packaging/nfpm/agent-harbor.yaml",
        "polkit action policy (`org.agentharbor.approval.policy`)",
    );
    for (component, source) in [
        ("ah-background", "electron-app/electron-builder.yml"),
        ("ah-background.exe", "electron-app/electron-builder.yml"),
        ("ah-background-portable", "nix/packages.nix"),
    ] {
        assert_known_component(component, source, "Background Process (`ah-background`)");
    }
}

#[test]
fn test_only_harness_and_config_builder_payloads_are_explicitly_out_of_scope() {
    for component in [
        "ah-m0-hosted-cell-check",
        "ah-m8-faults-check",
        "ah-m16-redteam-check",
        "formats.toml",
        "writeShellScript",
        // ST2 (B): a host maintenance tool, in no end-user package.
        "ah-cargo-target-prune",
    ] {
        assert!(
            matches!(
                classify_component(component, "nix/packages.nix"),
                ComponentClassification::ExplicitlyStatelessOrOutOfScope(_)
            ),
            "{component} should have an explicit out-of-scope reason rather than being silently unknown"
        );
    }
}

fn assert_known_component(component: &str, source: &str, expected_canonical: &str) {
    match classify_component(component, source) {
        ComponentClassification::KnownRequirement(requirement) => {
            assert_eq!(requirement.canonical, expected_canonical);
        }
        other => panic!("{component} should be known; got {other:?}"),
    }
}

fn assert_inventory_contains_unknown(
    inventory: &BTreeSet<InventoryItem>,
    channel: &str,
    component: &str,
    message: &str,
) {
    assert!(
        inventory
            .iter()
            .any(|item| item.channel == channel && item.component == component),
        "{message}; inventory was: {inventory:#?}"
    );
    assert_eq!(
        classify_component(component, "nix/packages.nix"),
        ComponentClassification::UnknownRuntimeSensitive,
        "{component} should fail closed until documented or explicitly classified"
    );
}

#[test]
fn verify_hot_upgrade_test_design_links_architecture() {
    let root = repo_root();
    let docs = [
        (
            "specs/Daemon-Hot-Upgrades.md",
            &[
                "Packaging.md",
                "Daemon-Hot-Upgrade-Integration-Test-Design.md",
            ][..],
        ),
        (
            "specs/Packaging.md",
            &[
                "Daemon-Hot-Upgrades.md",
                "Daemon-Hot-Upgrade-Integration-Test-Design.md",
            ][..],
        ),
        (
            "specs/Daemon-Hot-Upgrade-Integration-Test-Design.md",
            &["Daemon-Hot-Upgrades.md", "Packaging.md"][..],
        ),
    ];

    let mut failures = Vec::new();
    for (path, required_links) in docs {
        let content = read(&root.join(path));
        for required_link in required_links {
            if !content.contains(required_link) {
                failures.push(format!("{path} does not reference {required_link}"));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "hot-upgrade spec linkage failures:\n{}",
        failures.join("\n")
    );
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("crate must live under <repo>/crates/ah-cli")
        .to_path_buf()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", path.display()))
}

fn parse_stance_rows(markdown: &str) -> Vec<StanceRow> {
    let mut rows = Vec::new();
    let mut in_section = false;
    let mut saw_header = false;

    for line in markdown.lines() {
        if line.trim() == "### Packaged Component Upgrade Stance" {
            in_section = true;
            continue;
        }

        if in_section && line.starts_with("### ") {
            break;
        }

        if !in_section || !line.trim_start().starts_with('|') {
            continue;
        }

        let cells = split_table_row(line);
        if cells.len() < 4 {
            continue;
        }

        if cells[0] == "Component" {
            saw_header = true;
            continue;
        }

        if !saw_header || cells[0].chars().all(|ch| ch == '-' || ch == ' ') {
            continue;
        }

        rows.push(StanceRow {
            component: cells[0].clone(),
            packaged_in: cells[1].clone(),
            upgrade_stance: cells[3].clone(),
        });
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

fn collect_package_inventory(root: &Path) -> BTreeSet<InventoryItem> {
    let mut inventory = BTreeSet::new();

    collect_nfpm(root, &mut inventory);
    collect_homebrew(root, &mut inventory);
    collect_electron(root, &mut inventory);
    collect_nix(root, &mut inventory);
    collect_portable(root, &mut inventory);
    collect_installers(root, &mut inventory);

    inventory
}

fn collect_nfpm(root: &Path, inventory: &mut BTreeSet<InventoryItem>) {
    let dst_re = Regex::new(r"(?m)^\s*dst:\s*([^#\n]+)").unwrap();
    for source in [
        "packaging/nfpm/agent-harbor.yaml",
        "packaging/nfpm/agent-harbor-fs.yaml",
        "packaging/nfpm/agent-harbor-ai-tools.yaml",
    ] {
        let content = read(&root.join(source));
        for capture in dst_re.captures_iter(&content) {
            add_path_component(inventory, "nFPM", source, &capture[1]);
        }
    }

    for source in [
        "packaging/nfpm/scripts/postinstall.sh",
        "packaging/nfpm/scripts/preremove.sh",
    ] {
        add_component(inventory, "nFPM", source, source);
    }
}

fn collect_homebrew(root: &Path, inventory: &mut BTreeSet<InventoryItem>) {
    let bin_install_re = Regex::new(r#"bin\.install\s+"([^"]+)""#).unwrap();
    let cask_binary_target_re =
        Regex::new(r#"(?s)binary\s+"[^"]*?/cli/[^"]+"\s*,\s*target:\s*"([^"]+)""#).unwrap();

    // The CLI-only formula is retired (BPP-M2p); the cask is the one
    // Homebrew package.
    for source in ["packaging/homebrew/agent-harbor.rb.cask"] {
        let content = read(&root.join(source));
        add_component(inventory, "Homebrew", source, source);

        for capture in bin_install_re.captures_iter(&content) {
            add_component(inventory, "Homebrew", source, &capture[1]);
        }

        for capture in cask_binary_target_re.captures_iter(&content) {
            add_component(inventory, "Homebrew", source, &capture[1]);
        }

        if content.contains("share/\"agent-harbor/ah-lib\"") {
            add_component(inventory, "Homebrew", source, "ah-lib");
        }
        if content.contains("libexec/\"electron\"") || content.contains("Agent Harbor.app") {
            add_component(inventory, "Homebrew", source, "Agent Harbor.app");
        }
    }
}

fn collect_electron(root: &Path, inventory: &mut BTreeSet<InventoryItem>) {
    let source = "electron-app/electron-builder.yml";
    let content = read(&root.join(source));
    for capture in Regex::new(r"(?m)^\s*to:\s*([^#\n]+)").unwrap().captures_iter(&content) {
        add_path_component(inventory, "Electron", source, &capture[1]);
    }

    for marker in [
        "build-resources/installer.nsh",
        "build-resources/msiWinFsp.cjs",
    ] {
        if content.contains(marker) {
            add_component(inventory, "Windows", source, marker);
        }
    }

    if content.contains("target: nsis") || content.contains("target: msi") {
        add_component(inventory, "Windows", source, "windows-installer");
    }
    // The Linux AppImage is the Electron app's own release artifact. It is
    // not a portable CLI channel: the hot-upgrade "Linux AppImage" activation
    // channel was retired on 2026-11-18 (BPP-M2n), and Packaging.md's stance
    // table gives the Electron AppImage its own row.
    if content.contains("target: AppImage") {
        add_component(inventory, "Electron", source, "AppImage");
    }
}

fn collect_nix(root: &Path, inventory: &mut BTreeSet<InventoryItem>) {
    let source = "nix/packages.nix";
    let content = read(&root.join(source));

    for capture in Regex::new(r#"mainProgram\s*=\s*"([^"]+)""#).unwrap().captures_iter(&content) {
        add_component(inventory, "Nix", source, &capture[1]);
    }

    for capture in Regex::new(r#"\$out/bin/([A-Za-z0-9_.-]+)"#).unwrap().captures_iter(&content) {
        add_component(inventory, "Nix", source, &capture[1]);
    }

    for capture in Regex::new(r#""([A-Za-z0-9_.-]+-portable)""#).unwrap().captures_iter(&content) {
        add_component(inventory, "Portable", source, &capture[1]);
    }

    if content.contains("ah-lib-docker") || content.contains("cp -r ${../ah-lib}") {
        add_component(inventory, "Nix", source, "ah-lib");
    }

    let nix_package_ref_re = Regex::new(r#"pkgs\.([A-Za-z0-9_.-]+)"#).unwrap();
    let bin_path_re = Regex::new(r#"/bin/([A-Za-z0-9_.-]+)"#).unwrap();
    for module in [
        "nix/nixos-modules/ah-access-point.nix",
        "nix/nixos-modules/ah-admin-api.nix",
        "nix/nixos-modules/ah-webui.nix",
    ] {
        let module_content = read(&root.join(module));
        for capture in nix_package_ref_re.captures_iter(&module_content) {
            add_component(inventory, "Nix", module, &capture[1]);
        }
        for capture in bin_path_re.captures_iter(&module_content) {
            add_component(inventory, "Nix", module, &capture[1]);
        }
    }
}

fn collect_portable(root: &Path, inventory: &mut BTreeSet<InventoryItem>) {
    let nix_source = "nix/packages.nix";
    collect_portable_nix_manifest(nix_source, &read(&root.join(nix_source)), inventory);

    for source in [
        "scripts/package-macos-cli-tarball.sh",
        "scripts/build-lightweight-packages.sh",
        "scripts/verify-package-completeness.sh",
        "scripts/compare-portable-builds.sh",
        "packaging/portable/ah-launcher",
    ] {
        let content = read(&root.join(source));
        collect_portable_script(source, &content, inventory);
    }
}

fn collect_portable_nix_manifest(
    source: &'static str,
    content: &str,
    inventory: &mut BTreeSet<InventoryItem>,
) {
    for capture in Regex::new(r"(?m)^\s*([A-Za-z0-9_.-]+-portable)\s*=")
        .unwrap()
        .captures_iter(content)
    {
        add_component(inventory, "Portable", source, &capture[1]);
    }

    for block in portable_run_command_blocks(content) {
        collect_out_bin_writes("Portable", source, block, inventory);
    }

    for block in portable_symlink_join_path_blocks(content) {
        for item in nix_list_items(block) {
            add_nix_list_component(inventory, "Portable", source, &item);
        }
    }
}

fn collect_portable_script(
    source: &'static str,
    content: &str,
    inventory: &mut BTreeSet<InventoryItem>,
) {
    if source == "packaging/portable/ah-launcher" {
        add_component(inventory, "Portable", source, "ah-launcher");
    }

    for capture in Regex::new(r#"\.#([A-Za-z0-9_.-]+-portable)\b"#).unwrap().captures_iter(content)
    {
        add_component(inventory, "Portable", source, &capture[1]);
    }

    for capture in
        Regex::new(r#"\b(?:result-[A-Za-z0-9_.-]+|[$][{]?[A-Za-z_]+[}]?)/bin/([A-Za-z0-9_.-]+)"#)
            .unwrap()
            .captures_iter(content)
    {
        add_component(inventory, "Portable", source, &capture[1]);
    }

    for capture in Regex::new(r#"(?s)(?:EXPECTED|OPTIONAL)?_?BINARIES=\((.*?)\)"#)
        .unwrap()
        .captures_iter(content)
    {
        for value in shell_words(&capture[1]) {
            add_shell_component(inventory, "Portable", source, &value);
        }
    }

    for capture in Regex::new(r#"(?m)\bfor\s+[A-Za-z_][A-Za-z0-9_]*\s+in\s+([^;\n]+);\s*do"#)
        .unwrap()
        .captures_iter(content)
    {
        for value in shell_words(&capture[1]) {
            add_shell_component(inventory, "Portable", source, &value);
        }
    }

    if content.contains("ah-lib/") || content.contains("ah-lib") {
        add_component(inventory, "Portable", source, "ah-lib");
    }
}

fn collect_out_bin_writes(
    channel: &'static str,
    source: &'static str,
    content: &str,
    inventory: &mut BTreeSet<InventoryItem>,
) {
    for capture in
        Regex::new(r#"(?m)\bcp\s+\$\{[^}\n]+}/bin/[A-Za-z0-9_.-]+\s+\$out/bin/([A-Za-z0-9_.-]+)"#)
            .unwrap()
            .captures_iter(content)
    {
        add_component(inventory, channel, source, &capture[1]);
    }

    for capture in Regex::new(r#"(?m)\bcat\s*>\s*\$out/bin/([A-Za-z0-9_.-]+)"#)
        .unwrap()
        .captures_iter(content)
    {
        add_component(inventory, channel, source, &capture[1]);
    }

    for capture in Regex::new(r#"(?m)\bln\s+-s\s+[^\n]*["']?\$out/bin/([A-Za-z0-9_.-]+)"#)
        .unwrap()
        .captures_iter(content)
    {
        add_component(inventory, channel, source, &capture[1]);
    }
}

fn portable_run_command_blocks(content: &str) -> Vec<&str> {
    Regex::new(r#"(?s)[A-Za-z0-9_.-]+-portable\s*=\s*(?:pkgs\.)?runCommand\b.*?''(.*?)'';"#)
        .unwrap()
        .captures_iter(content)
        .filter_map(|capture| capture.get(1).map(|matched| matched.as_str()))
        .collect()
}

fn portable_symlink_join_path_blocks(content: &str) -> Vec<&str> {
    Regex::new(
        r#"(?s)[A-Za-z0-9_.-]+-portable\s*=\s*pkgs\.symlinkJoin\s*\{.*?paths\s*=\s*\[(.*?)\];"#,
    )
    .unwrap()
    .captures_iter(content)
    .filter_map(|capture| capture.get(1).map(|matched| matched.as_str()))
    .collect()
}

fn nix_list_items(block: &str) -> Vec<String> {
    block
        .lines()
        .filter_map(|line| {
            let without_comment = line.split('#').next()?.trim();
            if without_comment.is_empty() || without_comment.starts_with('"') {
                return None;
            }
            let token = without_comment.trim_end_matches(',').split_whitespace().next()?.trim();
            (!token.is_empty()).then(|| token.to_string())
        })
        .collect()
}

fn add_nix_list_component(
    inventory: &mut BTreeSet<InventoryItem>,
    channel: &'static str,
    source: &'static str,
    item: &str,
) {
    let component = item
        .trim()
        .trim_start_matches("pkgs.")
        .trim_end_matches(".out")
        .trim_end_matches(".dev");
    add_component(inventory, channel, source, component);
}

fn shell_words(text: &str) -> Vec<String> {
    text.lines()
        .flat_map(|line| line.split('#').next().unwrap_or("").split_whitespace())
        .map(|word| {
            word.trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim_end_matches(';')
                .to_string()
        })
        // A retry loop such as `for _ in $(seq 1 30); do` contributes shell
        // syntax fragments (`$(seq`, `1`, `30)`), not binary names. Binary
        // names never contain parentheses and are never purely numeric, so
        // those words are dropped rather than inventoried as components.
        .filter(|word| {
            !word.is_empty()
                && !word.starts_with('$')
                && !word.contains('=')
                && !word.contains('(')
                && !word.contains(')')
                && !word.chars().all(|c| c.is_ascii_digit())
        })
        .collect()
}

fn add_shell_component(
    inventory: &mut BTreeSet<InventoryItem>,
    channel: &'static str,
    source: &'static str,
    value: &str,
) {
    if value.contains("/bin/") {
        add_path_component(inventory, channel, source, value);
    } else {
        add_component(inventory, channel, source, value);
    }
}

fn collect_installers(root: &Path, inventory: &mut BTreeSet<InventoryItem>) {
    for source in [
        "install/install-native.sh",
        "install/install.sh",
        "electron-app/build-resources/installer.nsh",
        "electron-app/build-resources/msiWinFsp.cjs",
    ] {
        if root.join(source).exists() {
            add_component(inventory, "Windows", source, source);
        }
    }
}

fn add_path_component(
    inventory: &mut BTreeSet<InventoryItem>,
    channel: &'static str,
    source: &'static str,
    raw_path: &str,
) {
    let normalized = raw_path.trim().trim_matches('"').trim_matches('\'').replace('\\', "/");

    let component = if normalized.contains("ah-lib") {
        "ah-lib".to_string()
    } else if normalized.contains("claude-code-acp") {
        "claude-code-acp".to_string()
    } else if normalized.contains("voice-models") {
        "voice-models".to_string()
    } else if normalized.contains("sandbox-tools") {
        "sandbox-tools".to_string()
    } else if normalized.contains("cli/lib") || normalized.contains("onnxruntime") {
        "onnxruntime-portable".to_string()
    } else if normalized.contains("AgentHarborFSKitExtension.appex") {
        "AgentHarborFSKitExtension.appex".to_string()
    } else if normalized.contains("electron") {
        "electron".to_string()
    } else if normalized.contains(".service")
        || normalized.contains(".socket")
        || normalized.contains(".plist")
        || normalized.contains("daemons/")
    {
        "service-metadata".to_string()
    } else if normalized.contains("apparmor/") {
        "apparmor-profile".to_string()
    } else if normalized.contains(".desktop")
        || normalized.contains("applications/")
        || normalized.contains("share/icons/")
    {
        // The desktop entry and the hicolor icons it names (BPP-M2p): both
        // are stateless desktop integration.
        "desktop-entry".to_string()
    } else {
        normalized
            .rsplit('/')
            .next()
            .filter(|value| !value.is_empty())
            .unwrap_or(normalized.as_str())
            .to_string()
    };

    add_component(inventory, channel, source, &component);
}

fn add_component(
    inventory: &mut BTreeSet<InventoryItem>,
    channel: &'static str,
    source: &'static str,
    component: &str,
) {
    let component = component.trim().trim_matches('"').trim_matches('\'');
    if component.is_empty() {
        return;
    }

    if let ComponentClassification::ExplicitlyStatelessOrOutOfScope(_reason) =
        classify_component(component, source)
    {
        return;
    }

    inventory.insert(InventoryItem {
        component: component.to_string(),
        channel,
        source,
    });
}

fn classify_component(component: &str, source: &str) -> ComponentClassification {
    if let Some(requirement) = requirement_for(component) {
        return ComponentClassification::KnownRequirement(requirement);
    }

    if let Some(reason) = stateless_or_out_of_scope_reason(component, source) {
        return ComponentClassification::ExplicitlyStatelessOrOutOfScope(reason);
    }

    ComponentClassification::UnknownRuntimeSensitive
}

fn stateless_or_out_of_scope_reason(component: &str, _source: &str) -> Option<&'static str> {
    let name = component
        .trim()
        .trim_matches('"')
        .trim_matches('\'')
        .trim_end_matches("-portable")
        .trim_end_matches(".exe")
        .to_ascii_lowercase();

    let reason = match name.as_str() {
        "ai-coding-agents" | "ai-coding-agents-portable" => {
            "aggregate portable package derivation; executable AI tool payloads are covered individually"
        }
        "electron.desktop" => {
            "desktop launcher metadata is covered by the desktop-entry stance row"
        }
        "com.agentharbor.daemon.plist" => {
            "launchd service metadata is covered by the service-metadata stance row"
        }
        "pjdfstest" => {
            "POSIX conformance test helper is not shipped as an Agent Harbor runtime payload"
        }
        "ah-m5-failover-check" => {
            "Durable-HA M5 failover system-test harness; built only so the `nixos_test_sharded_two_replicas_failover` VM test can drive the real M5 stores. It is exposed as a top-level Nix package for that test machine and is never bundled into any nFPM/Homebrew/Electron/Windows/Portable/Docker runtime payload"
        }
        "ah-m8-faults-check" => {
            "Durable-HA M8 fault-injection gate harness; built only so NixOS VM tests can drive real M8 stores and deterministic failures. It is exposed as a top-level Nix package for test machines and is not a shipped runtime payload"
        }
        "ah-m0-hosted-cell-check" => {
            "Hosted-cell M0 multi-node system-test harness; built only so NixOS VM tests can drive hosted-cell boot and failover smoke flows. It is exposed as a top-level Nix package for test machines and is not a shipped runtime payload"
        }
        "ah-m16-redteam-check" => {
            "Hosted-cell M16 red-team release-gate harness; built only so NixOS VM tests can run adversarial hosted-cell checks. It is exposed as a top-level Nix package for test machines and is not a shipped runtime payload"
        }
        "formats.toml" => {
            "Nix TOML format generator helper; it emits module configuration data and is not an Agent Harbor executable, service, hook, or installable runtime payload"
        }
        "writetext" => {
            "Nix text-file builder helper; generated service config is not an executable payload"
        }
        "writeshellscript" => {
            "Nix shell-script builder helper; the script it writes is a unit's generated start wrapper (service metadata), and the program that wrapper runs is inventoried on its own"
        }
        // A development and CI host maintenance tool (#692), exported only
        // by the Nix flake for a host timer and in no end-user package
        // (operator decision ST2 (B), Zahary Karadjov, 2026-11-23).
        "ah-cargo-target-prune" | "cargo-target-prune" => {
            "development and CI host maintenance tool (#692, specs/Cargo-Target-Lifetime.md); exported by the Nix flake for a host timer and never bundled into an nFPM/Homebrew/Electron/Windows/Portable runtime payload"
        }
        "cacert" => {
            "third-party certificate authority bundle is data-only container support, not an Agent Harbor process or hook"
        }
        _ => return None,
    };

    Some(reason)
}

fn requirement_for(component: &str) -> Option<ComponentRequirement> {
    let name = component
        .trim()
        .trim_end_matches("-portable")
        .trim_end_matches(".exe")
        .to_ascii_lowercase();

    let requirement = match name.as_str() {
        "ah" | "ah-binary" | "ah-musl" | "ah-webui" => ComponentRequirement {
            canonical: "`ah` CLI, daemon, TUI, WebUI host",
            aliases: &["`ah` cli", "webui host"],
        },
        "node" | "nodejs" => ComponentRequirement {
            canonical: "Node.js runtime",
            aliases: &["node.js runtime"],
        },
        "llm-api-proxy" | "llm-api-proxy-musl" | "llm-api-proxy-binary" => ComponentRequirement {
            canonical: "`llm-api-proxy`",
            aliases: &["`llm-api-proxy`"],
        },
        // The built-in SaaS connector server, shipped beside `ah` in every
        // package (decision S, specs/Department-SaaS-Connectors.md).
        "ah-mcp-connector" | "ah-mcp-connector-musl" => ComponentRequirement {
            canonical: "`ah-mcp-connector`",
            aliases: &["`ah-mcp-connector`"],
        },
        // `oq` is pinned with the `ah` it ships beside (operator decision
        // ST1 (A), Zahary Karadjov, 2026-11-23). `-portable` and `.exe` are
        // stripped above, so `oq-portable` and `oq.exe` map through `oq`.
        "oq" | "oq-musl" => ComponentRequirement {
            canonical: "`oq`",
            aliases: &["`oq`"],
        },
        // The polkit action policy the nFPM packages install (operator
        // decision ST3 (A), Zahary Karadjov, 2026-11-23).
        "org.agentharbor.approval.policy" => ComponentRequirement {
            canonical: "polkit action policy (`org.agentharbor.approval.policy`)",
            aliases: &["`org.agentharbor.approval.policy`", "polkit action policy"],
        },
        "ah-lib" | "ah-lib-docker" => ComponentRequirement {
            canonical: "`ah-lib` runtime assets",
            aliases: &["`ah-lib` runtime assets"],
        },
        // `codex-code-mode-host` ships beside `codex` (the macOS app's
        // cli/ payload) because codex spawns it from the directory of its own
        // executable, so it shares the bundled AI tools row (Packaging.md,
        // "macOS App Bundle Structure", "Bundled AI agents").
        "codex" | "codex-acp" | "codex-code-mode-host" => ComponentRequirement {
            canonical: "Bundled AI tools",
            aliases: &["bundled ai tools", "`codex`, `codex-acp`"],
        },
        "claude-code-acp" => ComponentRequirement {
            canonical: "`claude-code-acp` and npm payload",
            aliases: &["`claude-code-acp`"],
        },
        "agentharborfs-fuse" | "agentharborfs-fuse-musl" | "agentharborfs-fuse-host" => {
            ComponentRequirement {
                canonical: "`agentharborfs-fuse` / `agentharborfs-fuse-host`",
                aliases: &["`agentharborfs-fuse`", "`agentharborfs-fuse-host`"],
            }
        }
        "agentharborfs-winfsp-host" => ComponentRequirement {
            canonical: "`agentharborfs-winfsp-host.exe`",
            aliases: &["`agentharborfs-winfsp-host.exe`"],
        },
        "ah_sandbox_interpose_shim.dll" => ComponentRequirement {
            canonical: "`ah_sandbox_interpose_shim.dll`",
            aliases: &["`ah_sandbox_interpose_shim.dll`"],
        },
        "sandbox-tools"
        | "agentharborfs-interpose-shim"
        | "agentharborfs-interpose-shim-binary"
        | "libagentharborfs_interpose_shim.so" => ComponentRequirement {
            canonical: "macOS/Linux interpose shims and sandbox tools",
            aliases: &["interpose shims", "sandbox tools"],
        },
        "ah-fs-snapshots-daemon"
        | "ah-fs-snapshot-daemon-binary"
        | "ah-fs-snapshots-daemon-musl" => ComponentRequirement {
            canonical: "`ah-fs-snapshots-daemon`",
            aliases: &["`ah-fs-snapshots-daemon`"],
        },
        "agentharborfs-daemon" | "agentharborfs-daemon-binary" | "agentharborfs-daemon-musl" => {
            ComponentRequirement {
                canonical: "`agentharborfs-daemon`",
                aliases: &["`agentharborfs-daemon`"],
            }
        }
        "service-metadata" => ComponentRequirement {
            canonical: "systemd and launchd service metadata",
            aliases: &["systemd and launchd service metadata"],
        },
        "agentharborfskitextension.appex" => ComponentRequirement {
            canonical: "macOS FSKit extension",
            aliases: &["macos fskit extension", "fskit extension"],
        },
        "ah-background" => ComponentRequirement {
            canonical: "Background Process (`ah-background`)",
            aliases: &["`ah-background`"],
        },
        "electron" | "agent harbor.app" => ComponentRequirement {
            canonical: "Electron app resources and GUI shell",
            aliases: &["electron app resources", "gui shell"],
        },
        "voice-models" => ComponentRequirement {
            canonical: "Windows voice models and local voice runtime",
            aliases: &["windows voice models", "local voice runtime"],
        },
        "desktop-entry" => ComponentRequirement {
            canonical: "Shell completions, desktop entries, URL handlers",
            aliases: &["desktop entries", "url handlers"],
        },
        // /usr/bin/agent-harbor-gui is the same stable launcher as /usr/bin/ah,
        // which runs the activated payload's Electron app (BPP-M2p).
        "ah-launcher" | "agent-harbor-gui" => ComponentRequirement {
            canonical: "Stable launchers and current pointers",
            aliases: &["stable launchers", "current pointers"],
        },
        // Only the Electron app ships an AppImage. Its stance row says it is
        // not an installed-version activation channel; the portable tarball
        // has a row of its own.
        "appimage" => ComponentRequirement {
            canonical: "Electron Linux AppImage",
            aliases: &["electron linux appimage", "appimage"],
        },
        // Appium ships as a desktop-automation dependency: the nFPM payload
        // stages it under `.../pkg/${VERSION}/{bin,lib}/appium/` and the
        // portable completeness check expects the `appium` binary. Both map to
        // the existing `Desktop automation tools (`sway`, Appium, OCR)` stance
        // row in Packaging.md.
        "appium" | "/usr/lib/agent-harbor/pkg/${version}/lib/appium/" => ComponentRequirement {
            canonical: "Desktop automation tools (`sway`, Appium, OCR)",
            aliases: &["appium", "desktop automation tools"],
        },
        "packaging/nfpm/scripts/postinstall.sh"
        | "packaging/nfpm/scripts/preremove.sh"
        | "packaging/homebrew/agent-harbor.rb"
        | "packaging/homebrew/agent-harbor.rb.cask"
        | "build-resources/installer.nsh"
        | "build-resources/msiwinfsp.cjs"
        | "windows-installer"
        | "install/install-native.sh"
        | "install/install.sh"
        | "electron-app/build-resources/installer.nsh"
        | "electron-app/build-resources/msiwinfsp.cjs" => ComponentRequirement {
            canonical: "Package hooks and installer scripts",
            aliases: &["package hooks and installer scripts"],
        },
        "ah-followerd" | "ah-followerd-binary" => ComponentRequirement {
            canonical: "`ah-followerd` and fleet follower payloads",
            aliases: &["`ah-followerd`", "fleet follower"],
        },
        "ah-rest-server"
        | "ah-admin-api"
        | "ah-admin-api-binary"
        | "ah-access-pointd"
        | "ah-platform-access-point"
        | "ah-billing"
        | "ah-billing-binary" => ComponentRequirement {
            canonical: "`ah-rest-server`, `ah-admin-api`, `ah-access-pointd`, `ah-billing`",
            aliases: &[
                "`ah-rest-server`",
                "`ah-admin-api`",
                "`ah-access-pointd`",
                "`ah-platform-access-point`",
                "`ah-billing`",
            ],
        },
        "ah-migrate" | "ah-migrate-binary" => ComponentRequirement {
            canonical: "`ah-migrate`",
            aliases: &["`ah-migrate`"],
        },
        // The Electron app's AppArmor profile that postinstall.sh copies to
        // /etc/apparmor.d (BPP-M2p). Its stance row awaits the operator's
        // approval; until then this fails closed with "no upgrade stance row".
        "apparmor-profile" => ComponentRequirement {
            canonical: "Electron app AppArmor profile",
            aliases: &["apparmor profile"],
        },
        "onnxruntime" | "onnxruntime-portable" => ComponentRequirement {
            canonical: "ONNX Runtime dylib closure",
            aliases: &["onnx runtime dylib closure", "onnxruntime"],
        },
        _ => return None,
    };

    Some(requirement)
}

fn find_stance_row<'a>(rows: &'a [StanceRow], aliases: &[&str]) -> Option<&'a StanceRow> {
    rows.iter().find(|row| {
        let component = row.component.to_ascii_lowercase();
        aliases.iter().any(|alias| component.contains(&alias.to_ascii_lowercase()))
    })
}

fn channel_is_documented(channel: &str, packaged_in: &str) -> bool {
    let text = packaged_in.to_ascii_lowercase();
    if text.contains("all") {
        return true;
    }

    let aliases: BTreeMap<&str, &[&str]> = BTreeMap::from([
        ("Nix", &["nix", "nixos"][..]),
        ("nFPM", &["nfpm", "native linux", "linux"][..]),
        ("Homebrew", &["homebrew", "cask", "macos"][..]),
        ("Electron", &["electron", "selected bundles", "windows"][..]),
        ("Windows", &["windows", "nsis", "msi", "electron"][..]),
        ("Portable", &["portable", "tarball"][..]),
    ]);

    aliases
        .get(channel)
        .is_some_and(|needles| needles.iter().any(|needle| text.contains(needle)))
}
