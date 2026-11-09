// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Print every command-trace shim file loaded into this process, one
//! `shim=<path>` line each, then exit 0. Its arguments are ignored: a test
//! passes a marker so it can find this process's `CommandStart` reports.
//!
//! On Linux the files are read from `/proc/self/maps`, the kernel's own
//! record of what is mapped (independent of the loader list the code under
//! test reads); on macOS from dyld's image list
//! (`ah_command_trace_proto::shim_artifact::loaded_image_paths`), the only
//! list there is. A file is a shim when its name is a shim artifact name.

use std::collections::BTreeSet;
use std::path::PathBuf;

fn main() {
    for path in loaded_shim_files() {
        println!("shim={}", path.display());
    }
}

/// The distinct shim files mapped into this process, sorted.
fn loaded_shim_files() -> BTreeSet<PathBuf> {
    images()
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(ah_command_trace_proto::shim_artifact::is_shim_file_name)
        })
        .collect()
}

/// The pathname column of `/proc/self/maps` (proc(5)): every file mapping,
/// one entry per mapped region, so a library appears several times. The
/// columns before it (address range, permissions, offset, device, inode)
/// hold no `/`, so a file's path is the rest of the line from its first `/`.
#[cfg(target_os = "linux")]
fn images() -> Vec<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").expect("read /proc/self/maps");
    maps.lines()
        .filter_map(|line| line.find('/').map(|start| PathBuf::from(&line[start..])))
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn images() -> Vec<PathBuf> {
    ah_command_trace_proto::shim_artifact::loaded_image_paths()
}
