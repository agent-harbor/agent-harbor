# `ah-cli` does not compile on Windows with its default features: `ZfsProvider::mounted_dataset_mountpoint` is missing from the Windows stub

|             |                                                                                                                                                |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                           |
| Recorded    | 2026-10-03                                                                                                                                     |
| Observed in | agent-harbor @ 7c7bae3b4 (`agents`); unchanged at d92ee7e60                                                                                    |
| Area        | `crates/ah-cli/src/rest_branch_cmd.rs` (the ZFS mount check of `ah branch exec` / `ah branch enter`), `crates/ah-fs-snapshots/src/zfs_stub.rs` |

## Observed

```text
$ cargo build --locked -p ah-cli --bins      # Windows, default features
error[E0599]: no function or associated item named `mounted_dataset_mountpoint` found for struct `ZfsProvider` in the current scope
    --> crates\ah-cli\src\rest_branch_cmd.rs:2192:51
     |
2192 |                     ah_fs_snapshots::ZfsProvider::mounted_dataset_mountpoint(dataset)
     |                                                   ^^^^^^^^^^^^^^^^^^^^^^^^^^ function or associated item not found in `ZfsProvider`
     |
note: if you're trying to build a new `ZfsProvider`, consider using `ZfsProvider::new` which returns `ZfsProvider`
    --> crates\ah-fs-snapshots\src\zfs_stub.rs:51:5
error: could not compile `ah-cli` (lib) due to 1 previous error
```

The call is under `#[cfg(feature = "zfs")]`, and `zfs` is one of `ah-cli`'s
default features. `ah-fs-snapshots` compiles `zfs.rs` only for
`all(feature = "zfs", unix)` and `zfs_stub.rs` for `all(feature = "zfs",
not(unix))`; `mounted_dataset_mountpoint` exists only in `zfs.rs`. The call
arrived with 14022f0e4 ("feat(cli): add `ah branch exec` and `ah branch
enter`", 2026-09-30).

`--no-default-features --features btrfs,embeddings` compiles.

## Expected

Not specified. Proposed: the default build compiles on every platform the
product ships on. `ah-cli`'s `Cargo.toml` says of the default feature set
that "All snapshot providers enabled by default. Runtime availability checks
determine which providers can actually be used on each platform", and the
Windows release recipe (`just build-cli-windows-x64`) builds `ah-cli` with
its default features.

## Evidence

`cargo build --locked -p ah-cli --bins` in the dev env (`repro exec`) on
Windows 11, `CARGO_TARGET_DIR` fresh, while recording milestone M1 of
`milestones/AgentHarborFS/Windows-Sandbox-Transparency.milestones.org`.

## Suggested direction

Either give `zfs_stub.rs` a `mounted_dataset_mountpoint` that returns
`Ok(None)` (or the stub's usual "ZFS is unavailable" error), or narrow the
call site to `#[cfg(all(feature = "zfs", unix))]`. The first keeps the stub a
complete mirror of the provider's surface; the second states at the call site
that the check is meaningless where ZFS cannot exist.

## Related

- 14022f0e4 (`ah branch exec` / `ah branch enter`).
