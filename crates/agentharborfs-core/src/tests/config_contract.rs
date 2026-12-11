// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What `config` promises the hosts that build an [`FsConfig`]: the defaults
//! a FUSE host and an interpose daemon start from, the stable tokens a
//! backstore placement is reported with, and the directory name a
//! workspace's backstore gets.

use crate::config::{
    BackstorePlacementReason, CachePolicy, FsConfig, InterposeConfig, backstore_leaf_for_workspace,
};
use std::path::Path;

/// FUSE passthrough is negotiated unless a caller turns it off: the
/// `Default` impl, an empty JSON config and a `cache` section that leaves
/// the field out all ask for it (`CachePolicy::enable_passthrough`:
/// "defaulting on is safe across all currently-supported backstores";
/// `AGENTHARBORFS_FUSE_PASSTHROUGH=0` is the kill switch, not the default).
///
/// Kills `config.rs: replace default_enable_passthrough -> bool with false`.
#[test]
fn passthrough_is_on_unless_a_config_turns_it_off() {
    assert!(CachePolicy::default().enable_passthrough);

    let empty: FsConfig = serde_json::from_str("{}").expect("empty config parses");
    assert!(empty.cache.enable_passthrough);

    let partial: FsConfig = serde_json::from_str(
        r#"{"cache": {"attr_ttl_ms": 5, "entry_ttl_ms": 5, "negative_ttl_ms": 5,
            "enable_readdir_plus": false, "auto_cache": false, "writeback_cache": false}}"#,
    )
    .expect("a cache section without enable_passthrough parses");
    assert_eq!(partial.cache.attr_ttl_ms, 5, "the section itself was read");
    assert!(
        partial.cache.enable_passthrough,
        "a cache section that omits enable_passthrough must keep passthrough on"
    );

    let off: FsConfig = serde_json::from_str(
        r#"{"cache": {"attr_ttl_ms": 5, "entry_ttl_ms": 5, "negative_ttl_ms": 5,
            "enable_readdir_plus": false, "auto_cache": false, "writeback_cache": false,
            "enable_passthrough": false}}"#,
    )
    .expect("a cache section that turns passthrough off parses");
    assert!(!off.cache.enable_passthrough);
}

/// Each placement reason has its own short, stable token ("for logs and test
/// assertions"): the one `backstore_placement_for_workspace` logs is the
/// only record of why a backstore cannot clone.
///
/// Kills `config.rs: replace BackstorePlacementReason::as_str -> &'static str
/// with "xyzzy"`.
#[test]
fn placement_reasons_have_distinct_stable_tokens() {
    let tokens = [
        (BackstorePlacementReason::EnvOverride, "env-override"),
        (
            BackstorePlacementReason::WorkspaceVolumeSupportsCloning,
            "workspace-volume-supports-cloning",
        ),
        (
            BackstorePlacementReason::WorkspaceVolumeCannotClone,
            "workspace-volume-cannot-clone",
        ),
        (
            BackstorePlacementReason::WorkspaceVolumeUnusable,
            "workspace-volume-unusable",
        ),
        (
            BackstorePlacementReason::NoVolumeIdentified,
            "no-volume-identified",
        ),
    ];
    for (reason, token) in tokens {
        assert_eq!(reason.as_str(), token, "token of {reason:?}");
    }
}

/// The readable half of a backstore directory name is the workspace's own
/// directory name, kept greppable (letters, digits, `-`, `_` and `.` stay as
/// they are) and filesystem-safe (anything else becomes `_`), followed by
/// `-` and the hash (`default_backstore_root`: "`<base>/<workspace-dir-name>-<hash>`").
///
/// Kills `config.rs: replace == with != in backstore_leaf_for_workspace`
/// (the `c == '.'` arm of the filter).
#[test]
fn backstore_leaf_keeps_a_readable_and_filesystem_safe_workspace_name() {
    let dotted = backstore_leaf_for_workspace(Path::new("/srv/nim.bootstrap-v2_x"));
    assert!(
        dotted.starts_with("nim.bootstrap-v2_x-"),
        "letters, digits, '.', '-' and '_' are kept as they are: {dotted}"
    );

    let unsafe_name = backstore_leaf_for_workspace(Path::new("/srv/my repo:*?"));
    assert!(
        unsafe_name.starts_with("my_repo___-"),
        "other characters become '_': {unsafe_name}"
    );
    assert!(
        unsafe_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')),
        "a backstore leaf is filesystem-safe: {unsafe_name}"
    );
}

/// The configuration an interpose-serving daemon is built with has interpose
/// turned on — that is the whole point of `for_interpose_session` — and
/// otherwise starts from the defaults.
///
/// Kills `config.rs: delete field enabled from struct Self expression in
/// InterposeConfig::for_interpose_session`.
#[test]
fn interpose_session_config_enables_interpose() {
    let session = InterposeConfig::for_interpose_session();
    assert!(
        session.enabled,
        "an interpose session must have interpose enabled"
    );
    assert!(
        !InterposeConfig::default().enabled,
        "the plain default stays off"
    );
}
