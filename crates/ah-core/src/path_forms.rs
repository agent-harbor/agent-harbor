// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The path forms of every OS the fleet runs, read lexically and on any host.
//!
//! A native session transcript records its working directory in the form of
//! the OS that wrote it, and it is read wherever it is audited, imported or
//! resumed (`specs/Fleet-Session-Archive.md`): a Linux executor reads
//! `C:\Users\…` from a Windows store, a Windows workstation reads `/home/…`.
//! `std::path::Path` parses only the host's form (`Path::is_absolute` says
//! `C:\x` is relative on Linux and `/x` is relative on Windows), so the
//! classification of a *recorded* path cannot use it. Everything here is pure
//! string work: no file system access, no host-dependent parsing, so it gives
//! the same answer for the same transcript on every host.
//!
//! Host file-system operations on such a path (`canonicalize`, `is_dir`)
//! stay host-correct where they are made; this module only says what a path
//! *is*.
//!
//! The Windows forms follow Microsoft's "File path formats on Windows
//! systems" (<https://learn.microsoft.com/en-us/dotnet/standard/io/file-path-formats>)
//! and "Naming Files, Paths, and Namespaces"
//! (<https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file>):
//!
//! - a drive path `C:\dir` (absolute; `C:dir` is relative to the drive's
//!   current directory, `\dir` to the current drive's root);
//! - a UNC path `\\server\share\dir`;
//! - the verbatim (`\\?\C:\dir`, `\\?\UNC\server\share\dir`) and device
//!   (`\\.\C:\dir`) prefixes, which name the same files as the ordinary
//!   forms. `std::fs::canonicalize` returns the verbatim form on Windows.
//!
//! Windows accepts `/` wherever it accepts `\`, and some agents record a
//! Windows working directory that way (OpenCode writes `C:/Users/…`), so both
//! separators are read everywhere.
//!
//! Editors record a workspace as a `file://` URI instead (AntiGravity's
//! conversation database, Cursor's stores); [`file_uri_to_path_any_form`]
//! reads one into the same path forms, again without the host's parser.

use std::borrow::Cow;
use std::ffi::OsStr;

/// Is `c` a path separator in either OS's form?
fn is_separator(c: char) -> bool {
    c == '\\' || c == '/'
}

/// The drive letter `path` starts with (`C:`, any case), if any.
fn drive_letter(path: &str) -> Option<char> {
    let mut chars = path.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), Some(':')) if letter.is_ascii_alphabetic() => Some(letter),
        _ => None,
    }
}

/// `path` without a Windows verbatim (`\\?\`) or device (`\\.\`) prefix,
/// where the rest is an ordinary drive or UNC path:
///
/// - `\\?\C:\dir` and `\\.\C:\dir` become `C:\dir`;
/// - `\\?\UNC\server\share\dir` and `\\.\UNC\server\share\dir` become
///   `\\server\share\dir`.
///
/// Either separator is accepted (`//?/c:/dir` is how a `/`-normalizing
/// reader sees `\\?\C:\dir`), and the separator the prefix was written with
/// is kept for the UNC form. Any other path, including a verbatim one that
/// names no drive or share (`\\?\Volume{…}\dir`, `\\.\PhysicalDrive0`), is
/// returned unchanged: it has no ordinary spelling.
pub fn strip_windows_verbatim_prefix(path: &str) -> Cow<'_, str> {
    let bytes = path.as_bytes();
    let has_prefix = bytes.len() >= 4
        && is_separator(bytes[0] as char)
        && is_separator(bytes[1] as char)
        && matches!(bytes[2], b'?' | b'.')
        && is_separator(bytes[3] as char);
    if !has_prefix {
        return Cow::Borrowed(path);
    }
    // The four prefix bytes are ASCII, so slicing after them is on a
    // character boundary.
    let rest = &path[4..];
    if drive_letter(rest).is_some() {
        return Cow::Borrowed(rest);
    }
    let rest_bytes = rest.as_bytes();
    let unc = rest_bytes.len() > 4
        && rest_bytes[..3].eq_ignore_ascii_case(b"UNC")
        && is_separator(rest_bytes[3] as char);
    if unc {
        // `UNC` and the separator are ASCII: slicing after them is on a
        // character boundary.
        let separator = &path[..1];
        return Cow::Owned(format!("{separator}{separator}{}", &rest[4..]));
    }
    Cow::Borrowed(path)
}

/// Is `path` written in a Windows form? A drive path (`C:\…`, `C:/…`, `C:…`),
/// a path starting with `\` (UNC `\\server\share`, the verbatim and device
/// prefixes, a root-relative `\dir`), or the `/`-separated verbatim and device
/// prefixes (`//?/…`, `//./…`).
///
/// A POSIX path never starts with a drive letter and a colon or with `\` in
/// practice (both are legal file-name bytes, but no tool Agent Harbor reads
/// writes a working directory that way), so these forms are unambiguous.
pub fn is_windows_path_form(path: impl AsRef<OsStr>) -> bool {
    let path = path.as_ref().to_string_lossy();
    drive_letter(&path).is_some()
        || path.starts_with('\\')
        || path.starts_with("//?/")
        || path.starts_with("//./")
}

/// Is `path` absolute in the form of *some* OS, whatever the host?
///
/// - POSIX: it starts with `/`;
/// - Windows: a drive followed by a separator (`C:\`, `C:/`), a UNC path
///   (`\\server\share`), or a verbatim or device path (`\\?\…`, `\\.\…`).
///
/// `C:dir` (relative to drive `C:`'s current directory) and `\dir` (relative
/// to the current drive's root) are relative, as is any path without a root.
/// Use this, never `Path::is_absolute`, for a path read from a transcript.
pub fn is_absolute_in_any_form(path: impl AsRef<OsStr>) -> bool {
    let path = path.as_ref().to_string_lossy();
    if path.starts_with('/') {
        return true;
    }
    if drive_letter(&path).is_some() {
        return path[2..].starts_with(is_separator);
    }
    // `\\` followed by a server name or a `?`/`.` prefix; `\\` alone, or a
    // third separator, names no server.
    let mut chars = path.chars();
    matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some('\\'), Some(first), Some(third)) if is_separator(first) && !is_separator(third)
    )
}

/// The spelling of a working directory that two spellings of one directory
/// share; see [`same_cwd`].
///
/// - A Windows path ([`is_windows_path_form`], or any path when `windows` is
///   set): the verbatim prefix stripped, every `/` read as `\`, repeated
///   separators collapsed (except the leading `\\` of a UNC path), the drive
///   letter upper-cased, and a trailing separator dropped (except a drive
///   root's, since `C:` alone means drive `C:`'s current directory).
/// - Otherwise a POSIX path: repeated `/` collapsed and a trailing `/`
///   dropped (except the root's), as `std::path::Path` compares them.
///
/// Only the drive letter is compared case-insensitively: NTFS directories can
/// be case-sensitive (`fsutil file setCaseSensitiveInfo`), and an agent
/// records the spelling the directory was entered with, so folding the rest
/// could make two directories one.
pub fn cwd_comparison_key(path: impl AsRef<OsStr>, windows: bool) -> String {
    let path = path.as_ref().to_string_lossy();
    if !(windows || is_windows_path_form(path.as_ref())) {
        let mut key = String::with_capacity(path.len());
        for c in path.chars() {
            if !(c == '/' && key.ends_with('/')) {
                key.push(c);
            }
        }
        if key.len() > 1 && key.ends_with('/') {
            key.pop();
        }
        return key;
    }
    let path = strip_windows_verbatim_prefix(&path);
    let mut key = String::with_capacity(path.len());
    let mut previous_separator = false;
    for (index, c) in path.chars().enumerate() {
        if is_separator(c) {
            // Keep `\\` at the start (UNC); collapse every other run.
            if previous_separator && index > 1 {
                continue;
            }
            key.push('\\');
            previous_separator = true;
        } else {
            key.push(if index == 0 && drive_letter(&path).is_some() {
                c.to_ascii_uppercase()
            } else {
                c
            });
            previous_separator = false;
        }
    }
    while key.len() > 1 && key.ends_with('\\') {
        let is_drive_root = key.len() == 3 && drive_letter(&key).is_some();
        if is_drive_root {
            break;
        }
        key.pop();
    }
    key
}

/// Do `a` and `b`, as a session recorded them, name the same working
/// directory? Lexically, without touching the file system, so the answer is
/// the same on every host:
///
/// - when either is in a Windows form ([`is_windows_path_form`]), both are
///   compared as Windows paths: `/` and `\` are one separator, the verbatim
///   prefix is ignored, the drive letter is case-insensitive and a trailing
///   separator does not count (`C:/w/p/` is `\\?\c:\w\p`);
/// - otherwise as POSIX paths, where repeated and trailing `/` do not count.
///
/// Symlinks and other aliases are not resolved: a caller that can reach the
/// directory and needs that compares canonical paths as well.
pub fn same_cwd(a: impl AsRef<OsStr>, b: impl AsRef<OsStr>) -> bool {
    let (a, b) = (a.as_ref(), b.as_ref());
    let windows = is_windows_path_form(a) || is_windows_path_form(b);
    cwd_comparison_key(a, windows) == cwd_comparison_key(b, windows)
}

/// The directory a `file://` URI recorded by an agent names, percent-decoded
/// (RFC 8089, <https://www.rfc-editor.org/rfc/rfc8089>; RFC 3986 §2.1,
/// <https://www.rfc-editor.org/rfc/rfc3986#section-2.1>), in the path form of
/// the OS that wrote the URI, whatever the host reading it; `None` for
/// another scheme, a remote host without a share, or a path that is not
/// UTF-8 once decoded (the editors that write these URIs encode JavaScript
/// strings, which are always valid UTF-8).
///
/// The path is decoded once and then split, so an encoded `/` (`%2F`) is a
/// separator, as `url::Url::to_file_path` reads it: no file name can contain
/// one. `+` is a literal `+` (RFC 3986 gives it no meaning in a path), and an
/// invalid escape (`%ZZ`) is kept as written.
///
/// - `file:///c:/w/p` (and `file:///c%3A/w/p`, as VS Code-based editors
///   encode the colon) is the Windows drive path `c:\w\p`; a bare
///   `file:///c:` is the drive root `c:\`;
/// - `file://server/share/p` is the UNC path `\\server\share\p` (RFC 8089
///   Appendix E.3.1), and `localhost` is the local host;
/// - anything else is a POSIX path, `file:///home/u/p` is `/home/u/p`.
///
/// Empty and `.` segments and a trailing separator are dropped, so
/// `file:///a/b/` and `file:///a/b` name the same directory.
///
/// `url::Url::to_file_path` cannot be used for a URI read from a session
/// store: it parses for the host OS, so a store copied from Windows gives
/// `/c:/w/p` on Linux (and a debug-build panic for `file:///D:`), and one
/// from Linux gives nothing on Windows. Archived sessions are read on any
/// executor (`specs/Fleet-Session-Archive.md`). A URI the host itself just
/// produced for its own file system (a live editor's, a launch argument's)
/// is still best read with `to_file_path`.
pub fn file_uri_to_path_any_form(uri: &str) -> Option<std::path::PathBuf> {
    let url = url::Url::parse(uri.trim()).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let decoded = percent_encoding::percent_decode_str(url.path()).decode_utf8().ok()?;
    let mut segments = decoded
        .split('/')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .peekable();
    let host = url
        .host_str()
        .filter(|host| !host.is_empty() && !host.eq_ignore_ascii_case("localhost"));
    let path = if let Some(host) = host {
        // A UNC path names at least a share.
        let share = segments.next()?;
        join_path_segments(format!(r"\\{host}\{share}"), '\\', segments)
    } else if let Some(drive) =
        segments.next_if(|first| first.len() == 2 && drive_letter(first).is_some())
    {
        join_path_segments(format!(r"{drive}\"), '\\', segments)
    } else {
        join_path_segments("/".to_string(), '/', segments)
    };
    Some(std::path::PathBuf::from(path))
}

/// `head` followed by `segments`, each after one `separator`.
fn join_path_segments<'a>(
    head: String,
    separator: char,
    segments: impl Iterator<Item = &'a str>,
) -> String {
    segments.fold(head, |mut path, segment| {
        if !path.ends_with(separator) {
            path.push(separator);
        }
        path.push_str(segment);
        path
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn verbatim_and_device_prefixes_are_stripped_to_the_ordinary_form() {
        for (path, ordinary) in [
            (r"\\?\C:\Windows\Temp\x", r"C:\Windows\Temp\x"),
            (r"\\.\C:\Windows\Temp", r"C:\Windows\Temp"),
            ("//?/c:/windows/temp/x", "c:/windows/temp/x"),
            (r"\\?\UNC\server\share\dir", r"\\server\share\dir"),
            (r"\\?\unc\server\share", r"\\server\share"),
            (r"\\.\UNC\server\share\dir", r"\\server\share\dir"),
            ("//?/UNC/server/share/dir", "//server/share/dir"),
            // No ordinary spelling, or no prefix: unchanged.
            (r"\\?\Volume{0000}\dir", r"\\?\Volume{0000}\dir"),
            (r"\\.\PhysicalDrive0", r"\\.\PhysicalDrive0"),
            (r"\\?\UNC\", r"\\?\UNC\"),
            (r"\\server\share", r"\\server\share"),
            (r"C:\dir", r"C:\dir"),
            ("/home/u/p", "/home/u/p"),
            ("", ""),
            ("é", "é"),
        ] {
            assert_eq!(strip_windows_verbatim_prefix(path), ordinary, "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_forms_are_recognized_on_every_host() {
        for path in [
            r"C:\w\p",
            "c:/w/p",
            "C:",
            "C:rel",
            r"\\server\share",
            r"\\?\C:\w",
            "//?/C:/w",
            "//./C:/w",
            r"\rooted",
        ] {
            assert!(is_windows_path_form(path), "{path}");
        }
        for path in ["/home/u/p", "//server/share", "rel/p", "", "1:/x", "é:/x"] {
            assert!(!is_windows_path_form(path), "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn absoluteness_is_read_from_the_form_not_from_the_host() {
        for path in [
            "/home/u/p",
            "/",
            "//server/share",
            r"C:\w\p",
            "C:/w/p",
            r"C:\",
            "c:/",
            r"\\server\share\p",
            r"\\?\C:\w\p",
            r"\\?\UNC\server\share",
            r"\\.\C:\w",
            "//?/C:/w",
        ] {
            assert!(is_absolute_in_any_form(path), "{path}");
        }
        for path in [
            "", "rel/p", r"rel\p", ".", "C:", "C:rel", r"\rel", r"\\", r"\\\x", "1:/x",
        ] {
            assert!(!is_absolute_in_any_form(path), "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn windows_spellings_of_one_directory_are_the_same_cwd() {
        for (a, b) in [
            ("C:/w/p", r"C:\w\p"),
            ("c:/w/p/", r"C:\w\p"),
            (r"\\?\C:\w\p", r"c:\w\p\"),
            (r"C:\w\\p", r"C:\w\p"),
            (r"\\?\UNC\server\share\p", "//server/share/p"),
            (r"\\server\share\p\", r"\\server\share\p"),
            (r"C:\", "c:/"),
            ("/home/u/p/", "/home/u/p"),
            ("/home//u///p", "/home/u/p"),
            ("/", "/"),
        ] {
            assert!(same_cwd(a, b), "{a} vs {b}");
            assert!(same_cwd(b, a), "{b} vs {a}");
        }
        for (a, b) in [
            (r"C:\w\p", r"C:\w\q"),
            (r"C:\w\p", r"D:\w\p"),
            // Only the drive letter is case-insensitive.
            (r"C:\W\P", r"C:\w\p"),
            // The drive root is not the drive's current directory.
            (r"C:\", "C:"),
            (r"C:\w\p", "/w/p"),
            (r"C:\w\p", "/c/w/p"),
            ("/home/u/p", "/home/u/P"),
            ("/home/u/p", "/home/u/p/q"),
            ("/home/u/p", "home/u/p"),
        ] {
            assert!(!same_cwd(a, b), "{a} vs {b}");
            assert!(!same_cwd(b, a), "{b} vs {a}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn comparison_keys_are_the_ordinary_spelling() {
        assert_eq!(cwd_comparison_key("c:/w/p/", false), r"C:\w\p");
        assert_eq!(cwd_comparison_key(r"\\?\UNC\s\sh\", false), r"\\s\sh");
        assert_eq!(cwd_comparison_key("/home/u/", false), "/home/u");
        assert_eq!(cwd_comparison_key("///", false), "/");
        assert_eq!(cwd_comparison_key("//a//b//", false), "/a/b");
        assert_eq!(cwd_comparison_key("rel//p/", false), "rel/p");
        assert_eq!(cwd_comparison_key("", false), "");
        assert_eq!(cwd_comparison_key("/w/p/", true), r"\w\p");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn file_uris_are_percent_decoded_to_paths() {
        use std::path::PathBuf;
        let path = |uri: &str| file_uri_to_path_any_form(uri);
        assert_eq!(
            path("file:///Users/me/My%20Project"),
            Some(PathBuf::from("/Users/me/My Project"))
        );
        assert_eq!(
            path("file:///srv/caf%C3%A9/100%25/a%2Bb"),
            Some(PathBuf::from("/srv/café/100%/a+b"))
        );
        assert_eq!(path("file:///a/b/"), Some(PathBuf::from("/a/b")));
        assert_eq!(path(" file:///a/./b "), Some(PathBuf::from("/a/b")));
        assert_eq!(path("file://localhost/a/b"), Some(PathBuf::from("/a/b")));
        assert_eq!(path("file:///"), Some(PathBuf::from("/")));
        // Another host names a UNC share, the same on every host.
        assert_eq!(
            path("file://remote-host/a/b"),
            Some(PathBuf::from(r"\\remote-host\a\b"))
        );
        assert_eq!(path("file://remote-host/"), None);
        assert_eq!(path("file:///srv/%FF"), None);
        // `+` is literal, an encoded `/` separates, an invalid escape stays.
        assert_eq!(path("file:///srv/a+b"), Some(PathBuf::from("/srv/a+b")));
        assert_eq!(path("file:///srv/a%2Fb"), Some(PathBuf::from("/srv/a/b")));
        assert_eq!(
            path("file:///srv/100%ZZ"),
            Some(PathBuf::from("/srv/100%ZZ"))
        );
        assert_eq!(path("vscode-remote://ssh/a/b"), None);
        assert_eq!(path("/not/a/uri"), None);
        assert_eq!(path(""), None);
    }

    /// A session store is read wherever it is imported, so a recorded URI
    /// names the directory in the form of the OS that wrote it, whatever the
    /// host: `url::Url::to_file_path` would give `/c:/w/p` for a Windows URI
    /// on a POSIX host (and panic in a debug build for `file:///D:`), and
    /// nothing for a POSIX URI on Windows.
    #[test]
    #[serial_test::parallel(env)]
    fn file_uris_keep_the_path_form_they_were_written_in() {
        use std::path::PathBuf;
        for (uri, path) in [
            ("file:///c:/w/My%20Project", r"c:\w\My Project"),
            ("file:///C:/w/p/", r"C:\w\p"),
            ("file:///C%3A/w/p", r"C:\w\p"),
            ("file:///D:/", r"D:\"),
            ("file:///D:", r"D:\"),
            ("file://server/share/p", r"\\server\share\p"),
            ("file:///home/u/caf%C3%A9", "/home/u/café"),
            ("file:///home/u/p/", "/home/u/p"),
            ("file://localhost/home/u/p", "/home/u/p"),
            // Not a drive: one letter without the colon, or a longer name.
            ("file:///c/w", "/c/w"),
            ("file:///cd:/w", "/cd:/w"),
        ] {
            assert_eq!(
                file_uri_to_path_any_form(uri),
                Some(PathBuf::from(path)),
                "{uri}"
            );
        }
    }

    /// A lone separator read as a Windows path is the current drive's root ("`\dir` [is
    /// relative] to the current drive's root"), so it keeps its separator in the comparison
    /// key, as the POSIX root keeps its `/`, and is never the same directory as the empty path.
    #[test]
    #[serial_test::parallel(env)]
    fn the_current_drive_root_keeps_its_separator_in_the_comparison_key() {
        assert_eq!(cwd_comparison_key(r"\", false), r"\");
        assert_eq!(cwd_comparison_key("/", true), r"\");
        assert!(!same_cwd(r"\", ""));
        assert!(!same_cwd("", r"\"));
    }

    /// A URI's first segment names a drive only when it is a letter and a colon
    /// ("`file:///c:/w/p` ... is the Windows drive path `c:\w\p`"); any other first segment,
    /// two characters that are not a letter and a colon or a drive letter with more of the
    /// name after it, starts a POSIX path ("anything else is a POSIX path").
    #[test]
    #[serial_test::parallel(env)]
    fn only_a_letter_and_a_colon_make_a_uri_segment_a_drive() {
        for (uri, path) in [
            ("file:///ab/c", "/ab/c"),
            ("file:///1:/w", "/1:/w"),
            ("file:///c:x/w", "/c:x/w"),
        ] {
            assert_eq!(
                file_uri_to_path_any_form(uri),
                Some(std::path::PathBuf::from(path)),
                "{uri}"
            );
        }
    }
}
