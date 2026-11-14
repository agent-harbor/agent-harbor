// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the command-trace shim's built artifact is called, on each platform.
//!
//! Four consumers have to agree on this: the CLI launcher
//! (`ah_cli::agent_launchers`), `llm-api-proxy`'s own `--shim` fallback
//! resolution, the PTY agent runner (`ah_agents::pty_running_agent`), and the
//! ACP client. When each of them hand-rolled the test they did not agree, and
//! the way they disagreed was silent: a `lib`-prefixed `.so`/`.dylib` pattern
//! can never match a Windows cdylib, which Cargo names
//! `ah_command_trace_shim.dll` — no `lib` prefix, `.dll` extension. Native
//! redirect therefore failed closed on Windows even though the shim builds
//! there, and it looked like "the shim is not built" rather than "nobody is
//! looking for the right file".
//!
//! Naming lives here, once, so a consumer cannot be wrong on its own.
//!
//! So does the answer to "which shim does this process already run under"
//! ([`loaded_in_process`]): every launcher that injects the shim into a child
//! asks it after its explicit setting and before searching the build and
//! install paths, so that a launcher started under a session's shim gives its
//! child that same file and the child loads one copy
//! (`specs/Command-Execution-Tracing.md`, "Several copies of the shim").
//! It lives in this crate because it is the lowest one every launcher
//! (`ah-cli`, `ah-tui`, `ah-agents`, `llm-api-proxy`) already depends on, and
//! the shim itself depends on it, so no launcher gains a dependency edge.

use std::path::{Path, PathBuf};

/// The `[lib] name` Cargo builds the shim under. `ah-command-trace-shim`'s
/// crate name with the hyphens Cargo replaces.
pub const SHIM_LIB_NAME: &str = "ah_command_trace_shim";

/// The artifact name on this platform, as Cargo writes it into the target
/// directory: `ah_command_trace_shim.dll` on Windows, otherwise
/// `libah_command_trace_shim.{dylib,so}`.
pub fn canonical_file_name() -> String {
    format!(
        "{}{SHIM_LIB_NAME}{}",
        std::env::consts::DLL_PREFIX,
        std::env::consts::DLL_SUFFIX
    )
}

/// Whether `name` is a command-trace shim artifact for **any** platform.
///
/// Deliberately not just [`canonical_file_name`]: a cross-built target
/// directory, a packaged runtime root, or a devcontainer image can carry an
/// artifact for a platform other than the one doing the scanning, and refusing
/// to recognise it would reintroduce the failure this module exists to remove.
///
/// It must NOT match the SBI-M1 static-injection shim, which shares the stem —
/// hence an exact match on each platform's full spelling rather than a
/// `starts_with` on the stem.
pub fn is_shim_file_name(name: &str) -> bool {
    matches!(
        name,
        "ah_command_trace_shim.dll"
            | "libah_command_trace_shim.so"
            | "libah_command_trace_shim.dylib"
            | "ah_command_trace_shim.so"
            | "ah_command_trace_shim.dylib"
    )
}

/// The shim artifact directly inside `dir`, if one is there.
///
/// Not recursive, and files only: callers pass a specific candidate directory
/// (`target/<profile>`, its `deps/`, a packaged runtime root) and want to know
/// whether the artifact is in *that* one, so that the search order stays the
/// caller's decision rather than this function's.
pub fn find_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let matches =
            path.file_name().and_then(|name| name.to_str()).is_some_and(is_shim_file_name);
        if matches {
            return Some(path);
        }
    }
    None
}

/// The command-trace shim loaded into this process, by the file the loader
/// loaded it from, or `None` when no shim is loaded (or the platform offers
/// no list of loaded images: Windows and others).
///
/// A process started under an Agent Harbor session runs under the session's
/// shim, which propagates itself onto every process this one starts. A
/// launcher that gave its child a shim found by searching instead (cargo's
/// `deps/` artifact while the session preloaded the copy one level up, or a
/// development build under an installed shim) gave the child two copies: on
/// Linux each copy then runs its hooks, so every command is reported twice
/// (`specs/Command-Execution-Tracing.md`, "Several copies of the shim").
/// Handing the child this file instead lets propagation find it already named,
/// so the child loads one copy.
///
/// Every loaded image is looked at, not only the first one that exports the
/// stackable-hooks propagation registry: another library built on
/// stackable-hooks (the AgentHarborFS interpose shim) loaded ahead of the
/// command-trace shim exports the same registry, and a `dlsym` of it would
/// name that library and miss the shim. See [`loaded_shim_among`].
pub fn loaded_in_process() -> Option<PathBuf> {
    loaded_shim_among(loaded_image_paths())
}

/// The first of `images` (files of loaded images, in load order) that is a
/// command-trace shim: its file name is a shim artifact name
/// ([`is_shim_file_name`]) and the file is still there, so a child can load
/// it. Split from [`loaded_in_process`] so the selection can be tested with
/// image lists a test process cannot produce for itself.
pub fn loaded_shim_among<I>(images: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = PathBuf>,
{
    images.into_iter().find(|path| {
        path.file_name().and_then(|name| name.to_str()).is_some_and(is_shim_file_name)
            && path.is_file()
    })
}

/// The files of the images the dynamic loader has loaded into this process,
/// in load order (`_dyld_image_count` / `_dyld_get_image_name`,
/// <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/dyld.3.html>).
#[cfg(target_os = "macos")]
pub fn loaded_image_paths() -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // `<mach-o/dyld.h>`, declared here: these are stable dyld API, and the
    // `libc` crate deprecates its own declarations of them in favour of
    // another crate (`stackable-hooks` declares them the same way).
    unsafe extern "C" {
        fn _dyld_image_count() -> u32;
        fn _dyld_get_image_name(image_index: u32) -> *const std::ffi::c_char;
    }
    // SAFETY: `_dyld_get_image_name` returns null for an index past the end
    // (an image unloaded since the count was taken) or a NUL-terminated path
    // the loader owns while the image stays loaded; it is copied out at once.
    unsafe {
        (0.._dyld_image_count())
            .filter_map(|index| {
                let name = _dyld_get_image_name(index);
                (!name.is_null()).then(|| {
                    PathBuf::from(std::ffi::OsStr::from_bytes(
                        std::ffi::CStr::from_ptr(name).to_bytes(),
                    ))
                })
            })
            .collect()
    }
}

/// The files of the objects the dynamic linker has loaded into this process,
/// in load order (`dl_iterate_phdr(3)`,
/// <https://man7.org/linux/man-pages/man3/dl_iterate_phdr.3.html>). The main
/// program is reported with an empty name and so is left out.
#[cfg(target_os = "linux")]
pub fn loaded_image_paths() -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" fn collect(
        info: *mut libc::dl_phdr_info,
        _size: libc::size_t,
        paths: *mut libc::c_void,
    ) -> libc::c_int {
        // SAFETY: `dl_iterate_phdr` passes a valid `info` for the duration of
        // the call, and `paths` is the `Vec` handed to it below.
        unsafe {
            let paths = &mut *(paths as *mut Vec<PathBuf>);
            let name = (*info).dlpi_name;
            if !name.is_null() {
                let bytes = std::ffi::CStr::from_ptr(name).to_bytes();
                if !bytes.is_empty() {
                    paths.push(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)));
                }
            }
        }
        0
    }

    let mut paths: Vec<PathBuf> = Vec::new();
    // SAFETY: the callback only reads the `info` it is given and appends to
    // `paths`, which outlives the call; it never unwinds.
    unsafe {
        libc::dl_iterate_phdr(
            Some(collect),
            &mut paths as *mut Vec<PathBuf> as *mut libc::c_void,
        );
    }
    paths
}

/// Not looked for where the loader offers this crate no list of loaded
/// images (Windows, and other systems): a launcher's search then goes
/// straight from its explicit setting to the build and install paths.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn loaded_image_paths() -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_canonical_name_is_what_cargo_writes_on_this_platform() {
        let name = canonical_file_name();
        assert!(
            is_shim_file_name(&name),
            "this platform's own artifact must be recognised: {name}"
        );
        #[cfg(windows)]
        assert_eq!(name, "ah_command_trace_shim.dll");
        #[cfg(target_os = "linux")]
        assert_eq!(name, "libah_command_trace_shim.so");
        #[cfg(target_os = "macos")]
        assert_eq!(name, "libah_command_trace_shim.dylib");
    }

    // The regression this module exists for: a `lib`-prefixed `.so`/`.dylib`
    // test can never match the Windows cdylib, so every consumer that rolled
    // its own predicate silently failed closed there.
    #[test]
    fn every_platforms_artifact_is_recognised_from_any_platform() {
        for name in [
            "ah_command_trace_shim.dll",
            "libah_command_trace_shim.so",
            "libah_command_trace_shim.dylib",
        ] {
            assert!(is_shim_file_name(name), "{name}");
        }
    }

    // Shares the stem, is a different artifact. Matching it would redirect an
    // agent through the wrong shim.
    #[test]
    fn the_static_injection_shim_is_not_mistaken_for_this_one() {
        for name in [
            "libah_static_inject.so",
            "ah_command_trace_shim.d",
            "ah_command_trace_shim.pdb",
            "ah_command_trace_shim.dll.lib",
            "ah_command_trace_shim",
        ] {
            assert!(!is_shim_file_name(name), "{name}");
        }
    }

    #[test]
    fn find_in_dir_returns_the_artifact_and_ignores_everything_else() {
        let dir = tempfile::tempdir().expect("tmpdir");
        std::fs::write(dir.path().join("unrelated.txt"), b"x").expect("write");
        std::fs::write(dir.path().join("ah_command_trace_shim.pdb"), b"x").expect("write");
        assert_eq!(find_in_dir(dir.path()), None);

        let artifact = dir.path().join(canonical_file_name());
        std::fs::write(&artifact, b"x").expect("write");
        assert_eq!(find_in_dir(dir.path()), Some(artifact));
    }

    #[test]
    fn find_in_dir_on_a_missing_directory_is_none_not_an_error() {
        assert_eq!(find_in_dir(Path::new("no-such-directory-xyz")), None);
    }

    /// The list [`loaded_in_process`] searches is the loader's own: it names
    /// the C library this test binary runs with, by an absolute path (on
    /// Linux to an existing file; on macOS the shared cache keeps no file
    /// for it, so only the name is checked there).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn loaded_image_paths_lists_the_c_library() {
        let paths = loaded_image_paths();
        let libc_image = paths.iter().find(|path| {
            path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
                name == "libSystem.B.dylib"
                    || name.starts_with("libc.so")
                    || name.starts_with("libc.musl")
            })
        });
        let Some(libc_image) = libc_image else {
            panic!("the loaded images must include the C library: {paths:?}");
        };
        assert!(libc_image.is_absolute(), "{libc_image:?}");
        #[cfg(target_os = "linux")]
        assert!(libc_image.is_file(), "{libc_image:?}");
    }

    /// The loaded shim is the one the loader was told to insert: none for a
    /// test binary run plainly, and the shim's file when the binary is run
    /// with `DYLD_INSERT_LIBRARIES` / `LD_PRELOAD` naming it (as under an
    /// Agent Harbor session, or run by hand that way to check the positive
    /// case against the real loader).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn loaded_shim_is_the_one_the_loader_inserted() {
        let variable = if cfg!(target_os = "macos") {
            "DYLD_INSERT_LIBRARIES"
        } else {
            "LD_PRELOAD"
        };
        let canonical = |path: &Path| std::fs::canonicalize(path).ok();
        let inserted = std::env::var(variable).unwrap_or_default();
        let expected = loaded_shim_among(inserted.split([':', ' ']).map(PathBuf::from))
            .and_then(|path| canonical(&path));
        let found = loaded_in_process().as_deref().and_then(canonical);
        // A shim told to hide its preload entry (`AH_CMDTRACE_HIDE_PRELOAD_ENV`,
        // set by some session launchers) removes the variable this compares
        // against, while it stays loaded.
        if expected.is_none() && std::env::var_os("AH_CMDTRACE_HIDE_PRELOAD_ENV").is_some() {
            return;
        }
        assert_eq!(found, expected, "{variable}={inserted:?}");
    }

    /// Loaded images with a fake on-disk file each, named as `names` in a
    /// fresh directory: the image list a launcher under a session sees.
    fn image_list(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| {
                let sub = dir.join(format!("image-{}", name.replace('.', "_")));
                std::fs::create_dir_all(&sub).expect("image dir");
                let path = sub.join(name);
                std::fs::write(&path, b"x").expect("image file");
                path
            })
            .collect()
    }

    #[test]
    fn a_loaded_shim_is_found_among_the_images() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let images = image_list(
            dir.path(),
            &["libc.so.6", &canonical_file_name(), "libm.so.6"],
        );
        assert_eq!(loaded_shim_among(images.clone()), Some(images[1].clone()));
    }

    #[test]
    fn no_shim_among_the_images_is_none() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let images = image_list(
            dir.path(),
            &[
                "libc.so.6",
                "libah_command_trace_shim_static.so",
                "libah_static_inject.so",
            ],
        );
        assert_eq!(loaded_shim_among(images), None);
        assert_eq!(loaded_shim_among(Vec::new()), None);
    }

    /// Another stackable-hooks library loaded ahead of the command-trace shim
    /// (the AgentHarborFS interpose shim, which exports the same propagation
    /// registry) does not hide the shim: the lookup goes by file name, past
    /// the first registry exporter.
    #[test]
    fn a_filesystem_shim_loaded_first_does_not_hide_the_command_trace_shim() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let images = image_list(
            dir.path(),
            &[
                "libagentharborfs_interpose_shim.dylib",
                "libagentharborfs_interpose_shim.so",
                &canonical_file_name(),
            ],
        );
        assert_eq!(loaded_shim_among(images.clone()), Some(images[2].clone()));
    }

    /// A shim image whose file is gone (deleted after it was loaded, or a
    /// name the loader reports for a file the child could not open) is not
    /// handed to a child; a later image that is still on disk is.
    #[test]
    fn a_loaded_shim_whose_file_is_gone_is_skipped() {
        let dir = tempfile::tempdir().expect("tmpdir");
        let gone = dir.path().join("gone").join(canonical_file_name());
        let present = image_list(dir.path(), &["libah_command_trace_shim.so"]);
        assert_eq!(loaded_shim_among([gone.clone()]), None);
        assert_eq!(
            loaded_shim_among([gone, present[0].clone()]),
            Some(present[0].clone())
        );
    }
}
