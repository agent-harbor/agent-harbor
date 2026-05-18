// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Path translation engine for the sandbox interpose shim.
//!
//! Rewrites host filesystem paths to overlay drive paths:
//! ```text
//! C:\Users\user\project\foo.txt  →  S:\C\Users\user\project\foo.txt
//! D:\data\file.txt               →  S:\D\data\file.txt
//! \\?\C:\Users\foo               →  \\?\S:\C\Users\foo
//! \??\C:\Users\foo               →  \??\S:\C\Users\foo  (NT native)
//! ```

use std::cell::Cell;

// Per-thread bypass counter to prevent re-entrance during the DLL's own I/O.
// Uses a counter instead of a bool to support nested bypass guards.
thread_local! {
    static BYPASS_REWRITE: Cell<u32> = const { Cell::new(0) };
}

/// RAII guard that disables path rewriting for the current thread.
///
/// Supports nesting: multiple guards can be active simultaneously. Bypass mode
/// remains active until all guards are dropped.
pub struct RewriteBypass;

impl RewriteBypass {
    /// Enter bypass mode. While this guard is alive, `rewrite_path` returns `None`.
    /// Multiple guards can be nested; bypass stays active until all are dropped.
    pub fn enter() -> Self {
        BYPASS_REWRITE.with(|c| c.set(c.get() + 1));
        RewriteBypass
    }

    /// Check if we are currently bypassing.
    pub fn is_active() -> bool {
        BYPASS_REWRITE.with(|c| c.get() > 0)
    }
}

impl Drop for RewriteBypass {
    fn drop(&mut self) {
        BYPASS_REWRITE.with(|c| {
            let val = c.get();
            debug_assert!(val > 0, "RewriteBypass counter underflow");
            c.set(val.saturating_sub(1));
        });
    }
}

/// Path rewriter that translates host paths to overlay drive paths.
#[derive(Debug, Clone)]
pub struct PathRewriter {
    /// The overlay drive letter prefix (e.g., `S:`).
    overlay_drive: String,
    /// The overlay drive letter as a single uppercase char (e.g., `S`).
    overlay_letter: char,
}

impl PathRewriter {
    /// Create a new path rewriter.
    ///
    /// `overlay_drive` should be like `S:` (with colon, no trailing backslash).
    pub fn new(overlay_drive: &str) -> Self {
        let overlay_letter = overlay_drive.chars().next().unwrap_or('S').to_ascii_uppercase();
        Self {
            overlay_drive: overlay_drive.to_string(),
            overlay_letter,
        }
    }

    /// Rewrite a path from host to overlay. Returns `None` if:
    /// - The path is already on the overlay drive
    /// - The path doesn't have a drive letter
    /// - The bypass flag is set
    /// - The path is a UNC network path (`\\server\share`)
    pub fn rewrite_path(&self, path: &str) -> Option<String> {
        if RewriteBypass::is_active() {
            return None;
        }

        if path.is_empty() {
            return None;
        }

        // Handle \\?\ extended-length prefix
        if let Some(rest) = path.strip_prefix(r"\\?\") {
            return self.rewrite_drive_path(rest).map(|rewritten| format!(r"\\?\{rewritten}"));
        }

        // Handle \??\ NT native prefix
        if let Some(rest) = path.strip_prefix(r"\??\") {
            return self.rewrite_drive_path(rest).map(|rewritten| format!(r"\??\{rewritten}"));
        }

        // Handle UNC paths (\\server\share) — don't rewrite
        if path.starts_with(r"\\") {
            return None;
        }

        // Handle NT device paths (\Device\...) — don't rewrite
        if path.starts_with(r"\Device\") {
            return None;
        }

        // Handle regular drive-letter paths
        self.rewrite_drive_path(path)
    }

    /// Return `true` if `path` refers to a user-visible filesystem location
    /// that the sandbox must mediate (i.e., a drive-letter path under any
    /// supported prefix: bare `C:\…`, extended-length `\\?\C:\…`, or NT
    /// native `\??\C:\…`).
    ///
    /// Returns `false` for NT object paths (`\Device\…`, named pipes,
    /// `\??\PIPE\…`, etc.) and UNC network paths. The OS uses these paths
    /// during process startup (e.g. `\Device\KsecDD` for the kernel's
    /// security support provider) and during DLL loading — denying them
    /// would crash the sandboxed process before `main()` runs.
    ///
    /// Hooks should only consult the supervisor for paths where this
    /// returns `true`. Everything else falls through to the real syscall
    /// unchanged.
    pub fn is_sandboxed_path(&self, path: &str) -> bool {
        if path.is_empty() {
            return false;
        }

        // Strip any path prefix we recognize, then check whether what
        // remains is a drive-letter path. Paths under \\?\ and \??\ that
        // are NOT drive-letter paths (e.g., `\??\PIPE\foo`,
        // `\??\GLOBAL??\...`) are NT object names and must not be gated.
        let candidate = if let Some(rest) = path.strip_prefix(r"\\?\") {
            rest
        } else if let Some(rest) = path.strip_prefix(r"\??\") {
            rest
        } else if path.starts_with(r"\\") {
            // UNC: \\server\share — not a sandboxed path
            return false;
        } else if path.starts_with(r"\Device\") {
            // NT device path — not a sandboxed path
            return false;
        } else if path.starts_with('\\') {
            // Any other leading-backslash NT object path
            // (\??\..., \BaseNamedObjects, etc.)
            return false;
        } else {
            path
        };

        // After prefix stripping, we expect "X:..." for a sandboxed drive
        let bytes = candidate.as_bytes();
        if bytes.len() < 2 {
            return false;
        }
        if !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
            return false;
        }

        // Don't gate paths already on the overlay drive (those represent
        // our own rewritten I/O and would re-enter the supervisor check).
        let letter = (bytes[0] as char).to_ascii_uppercase();
        if letter == self.overlay_letter {
            return false;
        }

        true
    }

    /// Rewrite a path that starts with a drive letter (e.g., `C:\...`).
    fn rewrite_drive_path(&self, path: &str) -> Option<String> {
        let bytes = path.as_bytes();
        if bytes.len() < 2 {
            return None;
        }

        let letter = bytes[0];
        if bytes[1] != b':' {
            return None;
        }

        // Must be an ASCII letter
        if !letter.is_ascii_alphabetic() {
            return None;
        }

        let drive_letter = (letter as char).to_ascii_uppercase();

        // Already on the overlay drive — don't rewrite
        if drive_letter == self.overlay_letter {
            return None;
        }

        // Build: <overlay_drive>\<original_drive>\<rest>
        let rest = &path[2..]; // everything after "C:"
        Some(format!(
            "{drive}\\{letter}{rest}",
            drive = self.overlay_drive,
            letter = drive_letter,
        ))
    }

    /// Reverse-translate an overlay path back to the host path.
    ///
    /// ```text
    /// S:\C\Users\user\foo.txt  →  C:\Users\user\foo.txt
    /// \\?\S:\D\data\file.txt   →  \\?\D:\data\file.txt
    /// ```
    pub fn reverse_path(&self, path: &str) -> Option<String> {
        if path.is_empty() {
            return None;
        }

        // Handle \\?\ extended-length prefix
        if let Some(rest) = path.strip_prefix(r"\\?\") {
            return self.reverse_drive_path(rest).map(|reversed| format!(r"\\?\{reversed}"));
        }

        // Handle \??\ NT native prefix
        if let Some(rest) = path.strip_prefix(r"\??\") {
            return self.reverse_drive_path(rest).map(|reversed| format!(r"\??\{reversed}"));
        }

        self.reverse_drive_path(path)
    }

    /// Reverse a path that starts with the overlay drive letter.
    fn reverse_drive_path(&self, path: &str) -> Option<String> {
        let bytes = path.as_bytes();
        if bytes.len() < 2 {
            return None;
        }

        let letter = bytes[0];
        if bytes[1] != b':' {
            return None;
        }

        let drive_letter = (letter as char).to_ascii_uppercase();
        if drive_letter != self.overlay_letter {
            return None;
        }

        // After "S:" we expect "\<original_drive_letter><rest>"
        let after_drive = &path[2..]; // e.g., "\C\Users\..."
        if after_drive.len() < 2 {
            return None;
        }

        let after_bytes = after_drive.as_bytes();
        if after_bytes[0] != b'\\' {
            return None;
        }

        let original_letter = after_bytes[1];
        if !original_letter.is_ascii_alphabetic() {
            return None;
        }

        let original_drive = (original_letter as char).to_ascii_uppercase();
        let rest = &after_drive[2..]; // e.g., "\Users\..."

        Some(format!("{original_drive}:{rest}"))
    }
}

/// Rewrite a wide string (UTF-16) path in-place or return a new wide string.
///
/// Returns `Some(Vec<u16>)` with the rewritten path (null-terminated) if rewriting
/// occurred, or `None` if the path should not be rewritten.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // Null-checked before dereference
pub fn rewrite_wide_path(rewriter: &PathRewriter, wide_path: *const u16) -> Option<Vec<u16>> {
    if wide_path.is_null() {
        return None;
    }

    let path_str = unsafe { wide_ptr_to_string(wide_path) }?;
    let rewritten = rewriter.rewrite_path(&path_str)?;

    // Convert to null-terminated UTF-16
    let mut wide: Vec<u16> = rewritten.encode_utf16().collect();
    wide.push(0);
    Some(wide)
}

/// Reverse-translate a wide string path from overlay to host.
#[allow(clippy::not_unsafe_ptr_arg_deref)] // Null-checked before dereference
pub fn reverse_wide_path(rewriter: &PathRewriter, wide_path: *const u16) -> Option<Vec<u16>> {
    if wide_path.is_null() {
        return None;
    }

    let path_str = unsafe { wide_ptr_to_string(wide_path) }?;
    let reversed = rewriter.reverse_path(&path_str)?;

    let mut wide: Vec<u16> = reversed.encode_utf16().collect();
    wide.push(0);
    Some(wide)
}

/// Convert a null-terminated UTF-16 pointer to a Rust String.
///
/// # Safety
///
/// `ptr` must point to a valid null-terminated UTF-16 string.
pub unsafe fn wide_ptr_to_string(ptr: *const u16) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    let slice = std::slice::from_raw_parts(ptr, len);
    Some(String::from_utf16_lossy(slice))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rewriter() -> PathRewriter {
        PathRewriter::new("S:")
    }

    #[test]
    fn test_basic_drive_rewrite() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"C:\Users\user\project\foo.txt"),
            Some(r"S:\C\Users\user\project\foo.txt".to_string())
        );
    }

    #[test]
    fn test_different_drive_letter() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"D:\data\file.txt"),
            Some(r"S:\D\data\file.txt".to_string())
        );
    }

    #[test]
    fn test_extended_length_prefix() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"\\?\C:\Users\foo"),
            Some(r"\\?\S:\C\Users\foo".to_string())
        );
    }

    #[test]
    fn test_nt_native_prefix() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"\??\C:\Users\foo"),
            Some(r"\??\S:\C\Users\foo".to_string())
        );
    }

    #[test]
    fn test_overlay_drive_bypass() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"S:\some\path"), None);
    }

    #[test]
    fn test_unc_path_bypass() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"\\server\share\file"), None);
    }

    #[test]
    fn test_empty_path() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(""), None);
    }

    #[test]
    fn test_no_drive_letter() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"\relative\path"), None);
    }

    #[test]
    fn test_lowercase_drive() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"c:\Users\test"),
            Some(r"S:\C\Users\test".to_string())
        );
    }

    #[test]
    fn test_drive_root() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"C:\"), Some(r"S:\C\".to_string()));
    }

    #[test]
    fn test_drive_only() {
        let r = rewriter();
        assert_eq!(r.rewrite_path("C:"), Some(r"S:\C".to_string()));
    }

    #[test]
    fn test_reverse_basic() {
        let r = rewriter();
        assert_eq!(
            r.reverse_path(r"S:\C\Users\user\foo.txt"),
            Some(r"C:\Users\user\foo.txt".to_string())
        );
    }

    #[test]
    fn test_reverse_extended_length() {
        let r = rewriter();
        assert_eq!(
            r.reverse_path(r"\\?\S:\D\data\file.txt"),
            Some(r"\\?\D:\data\file.txt".to_string())
        );
    }

    #[test]
    fn test_reverse_non_overlay() {
        let r = rewriter();
        assert_eq!(r.reverse_path(r"C:\Users\test"), None);
    }

    #[test]
    fn test_bypass_guard() {
        let r = rewriter();
        assert!(r.rewrite_path(r"C:\test").is_some());

        {
            let _bypass = RewriteBypass::enter();
            assert!(r.rewrite_path(r"C:\test").is_none());
            assert!(RewriteBypass::is_active());
        }

        assert!(!RewriteBypass::is_active());
        assert!(r.rewrite_path(r"C:\test").is_some());
    }

    #[test]
    fn test_bypass_guard_nesting() {
        let r = rewriter();
        assert!(!RewriteBypass::is_active());

        {
            let _outer = RewriteBypass::enter();
            assert!(RewriteBypass::is_active());
            assert!(r.rewrite_path(r"C:\test").is_none());

            {
                let _inner = RewriteBypass::enter();
                assert!(RewriteBypass::is_active());
                assert!(r.rewrite_path(r"C:\test").is_none());
            }

            // Inner guard dropped, but outer still active
            assert!(RewriteBypass::is_active());
            assert!(r.rewrite_path(r"C:\test").is_none());
        }

        // All guards dropped
        assert!(!RewriteBypass::is_active());
        assert!(r.rewrite_path(r"C:\test").is_some());
    }

    #[test]
    fn test_device_path_bypass() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"\Device\HarddiskVolume1\foo"), None);
    }

    #[test]
    fn test_roundtrip() {
        let r = rewriter();
        let original = r"C:\Users\user\project\src\main.rs";
        let rewritten = r.rewrite_path(original).unwrap();
        let reversed = r.reverse_path(&rewritten).unwrap();
        assert_eq!(reversed, original);
    }

    // ── M7 Regression tests: path bypass attempt coverage ───────────────

    /// Dot-dot traversal: `C:\Users\..\admin` is still rewritten (the rewriter
    /// does not resolve `..\` components — that is the OS's job). The rewrite
    /// must fire so the OS resolves the `..` within the overlay, not on the host.
    #[test]
    fn test_dot_dot_traversal_rewrite() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"C:\Users\..\admin\secret.txt"),
            Some(r"S:\C\Users\..\admin\secret.txt".to_string())
        );
    }

    /// Case variant: mixed-case drive letter must still be rewritten.
    /// `c:\USERS\test` should produce `S:\C\USERS\test` (uppercase drive letter
    /// in output, rest preserved).
    #[test]
    fn test_case_variant_rewrite() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"c:\USERS\test"),
            Some(r"S:\C\USERS\test".to_string())
        );
    }

    /// Forward slash path: `C:/Users/test` must be rewritten. The Windows API
    /// accepts forward slashes, so the rewriter must handle them.
    #[test]
    fn test_forward_slash_rewrite() {
        let r = rewriter();
        // Forward slashes after the drive letter are preserved as-is during
        // rewrite (the OS will normalize them). The rewriter only looks at
        // the first two bytes for the drive letter.
        assert_eq!(
            r.rewrite_path("C:/Users/test"),
            Some("S:\\C/Users/test".to_string())
        );
    }

    /// Trailing backslash: `C:\path\` must still be rewritten.
    #[test]
    fn test_trailing_backslash_rewrite() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"C:\path\"), Some(r"S:\C\path\".to_string()));
    }

    /// Double backslash in mid-path: `C:\path\\file` must still be rewritten.
    /// (Not to be confused with UNC path `\\server\share`.)
    #[test]
    fn test_double_backslash_mid_path_rewrite() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"C:\path\\file"),
            Some(r"S:\C\path\\file".to_string())
        );
    }

    /// Extended length with dot-dot: `\\?\C:\Users\..\admin` is rewritten.
    #[test]
    fn test_extended_length_dot_dot_rewrite() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"\\?\C:\Users\..\admin"),
            Some(r"\\?\S:\C\Users\..\admin".to_string())
        );
    }

    /// NT native prefix with different drive letter: `\??\D:\data`.
    #[test]
    fn test_nt_native_different_drive() {
        let r = rewriter();
        assert_eq!(
            r.rewrite_path(r"\??\D:\data"),
            Some(r"\??\S:\D\data".to_string())
        );
    }

    /// UNC path with dollar share (admin share) must NOT be rewritten.
    #[test]
    fn test_unc_admin_share_bypass() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"\\server\C$\Windows"), None);
    }

    /// Device path with named device must NOT be rewritten.
    #[test]
    fn test_device_named_path_bypass() {
        let r = rewriter();
        assert_eq!(r.rewrite_path(r"\Device\Mup\server\share"), None);
    }

    /// Single-character path after drive: `C:x` (no backslash) — still rewritten
    /// because it has a drive letter and colon.
    #[test]
    fn test_drive_relative_path_rewrite() {
        let r = rewriter();
        assert_eq!(r.rewrite_path("C:foo"), Some(r"S:\Cfoo".to_string()));
    }

    /// Reverse roundtrip with dot-dot: rewrite then reverse yields original.
    #[test]
    fn test_roundtrip_dot_dot() {
        let r = rewriter();
        let original = r"C:\Users\..\admin\secret.txt";
        let rewritten = r.rewrite_path(original).unwrap();
        let reversed = r.reverse_path(&rewritten).unwrap();
        assert_eq!(reversed, original);
    }

    /// Reverse roundtrip with extended-length prefix.
    #[test]
    fn test_roundtrip_extended_length() {
        let r = rewriter();
        let original = r"\\?\C:\Users\foo\bar.txt";
        let rewritten = r.rewrite_path(original).unwrap();
        let reversed = r.reverse_path(&rewritten).unwrap();
        assert_eq!(reversed, original);
    }

    /// Reverse roundtrip with NT native prefix.
    #[test]
    fn test_roundtrip_nt_native() {
        let r = rewriter();
        let original = r"\??\D:\data\file.txt";
        let rewritten = r.rewrite_path(original).unwrap();
        let reversed = r.reverse_path(&rewritten).unwrap();
        assert_eq!(reversed, original);
    }

    // ── is_sandboxed_path tests ──────────────────────────────────────────

    /// Drive-letter paths are sandboxed.
    #[test]
    fn test_is_sandboxed_drive_letter() {
        let r = rewriter();
        assert!(r.is_sandboxed_path(r"C:\Users\test\file.txt"));
        assert!(r.is_sandboxed_path(r"D:\data"));
        assert!(r.is_sandboxed_path("c:\\windows"));
        assert!(r.is_sandboxed_path("C:"));
    }

    /// Drive-letter paths with extended-length and NT native prefixes are
    /// sandboxed.
    #[test]
    fn test_is_sandboxed_drive_with_prefix() {
        let r = rewriter();
        assert!(r.is_sandboxed_path(r"\\?\C:\Users\foo"));
        assert!(r.is_sandboxed_path(r"\??\D:\data\file.txt"));
    }

    /// NT device paths (used by the kernel for system services) are NOT
    /// sandboxed; gating them would crash the helper at process init.
    #[test]
    fn test_is_sandboxed_device_paths() {
        let r = rewriter();
        assert!(!r.is_sandboxed_path(r"\Device\KsecDD"));
        assert!(!r.is_sandboxed_path(r"\Device\HarddiskVolume3\foo"));
        assert!(!r.is_sandboxed_path(r"\Device\Afd"));
    }

    /// UNC paths are NOT sandboxed.
    #[test]
    fn test_is_sandboxed_unc_paths() {
        let r = rewriter();
        assert!(!r.is_sandboxed_path(r"\\server\share\file"));
        assert!(!r.is_sandboxed_path(r"\\.\pipe\foo"));
        assert!(!r.is_sandboxed_path(r"\\server\C$\Windows"));
    }

    /// NT object paths that are not drive-letter paths are NOT sandboxed.
    /// These include `\??\PIPE\…`, `\??\GLOBALROOT\…`, etc.
    #[test]
    fn test_is_sandboxed_nt_object_paths() {
        let r = rewriter();
        assert!(!r.is_sandboxed_path(r"\??\PIPE\foo"));
        assert!(!r.is_sandboxed_path(r"\??\GLOBALROOT\Device\NamedPipe"));
        assert!(!r.is_sandboxed_path(r"\BaseNamedObjects\foo"));
    }

    /// Paths already on the overlay drive are NOT sandboxed (those
    /// represent the shim's own rewritten I/O).
    #[test]
    fn test_is_sandboxed_overlay_drive_bypass() {
        let r = rewriter();
        assert!(!r.is_sandboxed_path(r"S:\C\Users\test"));
        assert!(!r.is_sandboxed_path(r"\\?\S:\C\Windows"));
        assert!(!r.is_sandboxed_path(r"\??\S:\D\data"));
    }

    /// Empty / malformed paths are NOT sandboxed.
    #[test]
    fn test_is_sandboxed_empty_or_malformed() {
        let r = rewriter();
        assert!(!r.is_sandboxed_path(""));
        assert!(!r.is_sandboxed_path("notapath"));
        assert!(!r.is_sandboxed_path(r"\relative\path"));
        assert!(!r.is_sandboxed_path("1:"));
    }
}
