// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 8.3 short-name resolution for the path classifier — only where it can
//! change a classification, and never through the § 5.8 device map.
//!
//! # What this replaces, and why
//!
//! The shim decides the § 5.2 path class of every path a hook sees
//! (`specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 5.2): workspace,
//! overlay cache, read-only passthrough, carve-out, blacklisted.  Those
//! decisions are prefix tests against a handful of **roots**, and a prefix
//! test is only sound if the path is spelled the way the roots are.  NTFS
//! and FAT give most names a second, DOS ("8.3") spelling — `PROGRA~1`,
//! `AGENT-~1`, `ZAHARY~1` — that names the same object and shares no
//! prefix with the long one, so an unresolved short spelling of a
//! blacklisted directory would not be recognised as blacklisted, and a
//! short spelling of the workspace would be classified as *outside* it
//! (§ 5.6: "8.3 short names where enabled … must canonicalize these
//! consistently before policy lookup").
//!
//! The classifier used to discharge that by calling `GetLongPathNameW`
//! (twice: a size query, then the fill) on **every** path it classified.
//! `GetLongPathNameW` opens and enumerates the parents of the path's
//! components to find their long names, and because the shim runs inside
//! the sandbox those directory walks went through the § 5.8 per-process
//! device map into the AgentHarborFS WinFsp adapter — unlogged, under the
//! hooks' re-entrancy guard.  The escape
//! census measured the bill (`docs/AgentHarborFS-Overhead-Research-Log.md`,
//! 2026-09-23): ~90 % of a `gcc` compile's adapter operations and ~95 % of a
//! whole Nim bootstrap's, on the interpose transport **and** on the shipping
//! WinFsp transport, which injects the same shim.  It was also not a sound
//! canonicaliser: it resolved nothing when any component did not exist yet
//! (every fresh create), and through the adapter its exact-name directory
//! lookups missed entries of large pass-through directories.  And the
//! blacklist, carve-out and overlay tests never used it at all — they
//! compared the caller's raw spelling — so a short spelling of a
//! blacklisted path was simply not blacklisted.
//!
//! # The rule this module implements
//!
//! A path component `c` at position `i` can change a classification only if
//! the components before it name the same directories as the first `i`
//! components of some root `R`, `c` differs from `R[i]`, and `c` is
//! nevertheless another name of the object `R[i]`.  Names are unique across
//! the long and DOS namespaces of one directory (NTFS refuses a name that
//! collides with either), so "another name of `R[i]`" means exactly: `c` is
//! `R[i]`'s DOS alias.  Therefore:
//!
//!  * components that already agree with a root (the overwhelming majority)
//!    cost nothing;
//!  * a component where the path leaves every root cannot alter the class
//!    unless it is **shaped like an 8.3 name** (≤ 8 characters, optional
//!    dot and ≤ 3-character extension) — a long name is never a DOS alias;
//!  * when it is, the question "what is `R[i]`'s DOS alias?" is asked of the
//!    file system **once per root prefix per process** and cached.  That
//!    covers auto-generated names (`~` — every NTFS/FAT-generated alias has
//!    one) and administrator-assigned custom ones (`SetFileShortNameW`,
//!    which needs `SeRestorePrivilege` and so cannot be done from inside
//!    the sandbox) alike;
//!  * the question is asked of the **host volume**, never through the
//!    device map: a redirected drive is respelled to its pre-redirect
//!    volume-GUID name (`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`, the same
//!    identity § 5.10 uses), which misses the private device-map directory
//!    and resolves in `\GLOBAL??`.  Roots — the workspace, blacklist,
//!    carve-out and overlay entries — are host objects the sandbox cannot
//!    rename, so the host is the authority on their names.
//!
//! Two refinements keep the rule exact rather than approximately right:
//!
//!  * **A root component that did not exist when it was asked about** (a
//!    blacklisted `%USERPROFILE%\.aws` created later by a host process) is
//!    asked about again whenever an auto-generated-looking (`~`) spelling
//!    reaches its position, because an alias assigned since then would
//!    contain `~`.
//!  * **A root component whose parent cannot be listed** (the lookup needs
//!    `FILE_LIST_DIRECTORY` on the parent; traversal alone does not) is
//!    compared by **identity** instead: both spellings are opened on the host
//!    volume, without following reparse points, and their file IDs compared.
//!
//! Inside a daemon-mediated root (the workspace, an overlay cache, the
//! backstore) a remaining `~` component is resolved too, per call and
//! uncached, so that `ws\LONGFI~1.TXT` and `ws\longfilename.txt` reach the
//! daemon as one key and a write through one spelling cannot copy up beside
//! the other.  That is a consistency property, not a security one: both
//! spellings are inside the workspace either way.
//!
//! # What stays out of scope, stated so nobody assumes otherwise
//!
//! Only 8.3 aliasing is resolved.  Junctions, symbolic links, hard links and
//! Win32's trailing-dot/space stripping are *other* aliasing mechanisms that
//! the classifier did not resolve before this module either
//! (`GetLongPathNameW` does not follow reparse points); resolving them is a
//! separate decision.

use std::collections::HashMap;
use std::sync::Mutex;

/// What the host file system says about one directory entry, named by its
/// full path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    /// The entry exists.  `long` is its long (Win32-namespace) name; `short`
    /// its DOS alias, or `None` when it has none (an 8.3-compliant long name,
    /// a volume with 8.3 generation disabled, ReFS, exFAT).
    Found { long: String, short: Option<String> },
    /// No such entry (`ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND`).
    Missing,
    /// The question could not be answered — typically `ERROR_ACCESS_DENIED`
    /// listing the parent.  Never treated as "no alias": the caller falls
    /// back to comparing object identity.
    Unknown,
}

/// The file-system questions the resolver asks.  A trait so the decision
/// logic — which is where the security property lives — can be tested
/// deterministically against a fake namespace, independent of whether the
/// test host's volumes generate 8.3 names.
pub(crate) trait NameOracle {
    /// Look up the last component of `path` (an absolute path in
    /// drive-letter or UNC form) in its parent directory.
    fn lookup(&self, path: &str) -> Lookup;

    /// Do `a` and `b` name the same object?  `None` when either cannot be
    /// opened.  Must not follow a reparse point at the final component.
    fn same_object(&self, a: &str, b: &str) -> Option<bool>;
}

/// Which § 5.2 class a root belongs to.  Only the distinction "mediated or
/// not" changes the resolver's behaviour (see the module docs), but keeping
/// the class makes the root table self-describing in logs and tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RootKind {
    Workspace,
    Backstore,
    Overlay,
    Blacklist,
    Carveout,
}

impl RootKind {
    /// Paths under these roots are handed to the daemon, so their spelling
    /// becomes a daemon key.
    fn is_mediated(self) -> bool {
        matches!(self, Self::Workspace | Self::Backstore | Self::Overlay)
    }
}

/// One classification root, pre-split into components.
#[derive(Clone, Debug)]
pub(crate) struct Root {
    pub(crate) kind: RootKind,
    /// `X:` or `\\server\share`, as spelled.
    prefix: String,
    prefix_lc: String,
    /// Components below the prefix, in their long spelling where the host
    /// could resolve them.
    comps: Vec<String>,
    comps_lc: Vec<String>,
}

impl Root {
    /// Build a root from any spelling the launcher may have published
    /// (`\\?\`/`\??\` prefixes, forward slashes, trailing separators).
    /// Components written as 8.3 aliases are resolved to their long names
    /// through `oracle`, so a root published as `C:\Users\LONGUS~1\secret`
    /// still matches the long spelling of a path.  Returns `None` for a
    /// spelling that is not an absolute drive-letter or UNC path.
    pub(crate) fn new(kind: RootKind, raw: &str, oracle: &dyn NameOracle) -> Option<Self> {
        let cleaned = strip_namespace(raw).replace('/', "\\");
        let (prefix, parts) = split_absolute(cleaned.trim_end_matches('\\'))?;
        let mut comps: Vec<String> = Vec::with_capacity(parts.len());
        let mut resolving = true;
        for part in parts {
            let mut comp = part.to_string();
            if resolving && part.contains('~') && could_be_dos_name(part) {
                match oracle.lookup(&join(prefix, comps.iter().map(String::as_str), Some(part))) {
                    Lookup::Found { long, .. } => comp = long,
                    // Nothing below a missing component exists either.
                    Lookup::Missing => resolving = false,
                    Lookup::Unknown => {}
                }
            }
            comps.push(comp);
        }
        let comps_lc = comps.iter().map(|c| c.to_lowercase()).collect();
        Some(Self {
            kind,
            prefix: prefix.to_string(),
            prefix_lc: prefix.to_lowercase(),
            comps,
            comps_lc,
        })
    }

    /// The whole root, long spelling (`X:\a\b`, `\\server\share\a`).
    pub(crate) fn long_spelling(&self) -> String {
        join(&self.prefix, self.comps.iter().map(String::as_str), None)
    }

    /// The root's path through component `i` inclusive, long spelling.
    fn path_through(&self, i: usize) -> String {
        join(
            &self.prefix,
            self.comps[..=i].iter().map(String::as_str),
            None,
        )
    }
}

/// Per-process memo of [`NameOracle::lookup`] answers for **root prefixes**
/// — the only lookups that are both frequent and stable (roots are host
/// objects outside the sandbox's reach).  Keyed by the lower-cased path.
#[derive(Default)]
pub(crate) struct AliasCache {
    entries: Mutex<HashMap<String, Lookup>>,
}

impl AliasCache {
    fn get_or_lookup(&self, path: &str, oracle: &dyn NameOracle) -> Lookup {
        let key = path.to_lowercase();
        if let Some(hit) = self.entries.lock().ok().and_then(|m| m.get(&key).cloned()) {
            return hit;
        }
        // Not holding the lock across the file-system call: a slow lookup on
        // one thread must not stall every other thread's classification.
        let answer = oracle.lookup(path);
        self.store(key, answer.clone());
        answer
    }

    fn refresh(&self, path: &str, oracle: &dyn NameOracle) -> Lookup {
        let answer = oracle.lookup(path);
        self.store(path.to_lowercase(), answer.clone());
        answer
    }

    fn store(&self, key: String, answer: Lookup) {
        if let Ok(mut map) = self.entries.lock() {
            map.insert(key, answer);
        }
    }
}

/// Could `name` be an 8.3 (DOS-namespace) name?  Over-inclusive by design —
/// a false "yes" costs one cached lookup, a false "no" would be a
/// classification bypass.  Counts characters rather than OEM bytes (a
/// double-byte character is two bytes but one `char`, so the count can only
/// be lower), and does not insist on the FAT character set.  Names carrying
/// a DOS wildcard are excluded: no object is named that, and handing one to
/// `FindFirstFileW` would turn a lookup into a pattern match.
pub(crate) fn could_be_dos_name(name: &str) -> bool {
    if name.is_empty() || name.contains(['*', '?', '<', '>', '"']) {
        return false;
    }
    let mut dots = name.match_indices('.');
    let (base, ext) = match (dots.next(), dots.next()) {
        (None, _) => (name, ""),
        (Some((i, _)), None) => (&name[..i], &name[i + 1..]),
        // Two dots can never be an 8.3 name.
        (Some(_), Some(_)) => return false,
    };
    let base_len = base.chars().count();
    (1..=8).contains(&base_len) && ext.chars().count() <= 3
}

/// Resolve the 8.3 aliases in `path` that can affect how it classifies
/// against `roots` (see the module docs for the rule), and return the path
/// in the spelling the roots use.  Returns `path` unchanged — same string,
/// same case, same separators — whenever nothing was rewritten, so a path
/// with no short-name component is never perturbed.
///
/// `path` is expected in the shape `canonicalize_for_daemon` produces after
/// lexical normalisation: absolute, drive-letter or UNC, `.`/`..` collapsed.
/// Anything else is returned unchanged.
pub(crate) fn resolve_short_names(
    path: &str,
    roots: &[Root],
    oracle: &dyn NameOracle,
    cache: &AliasCache,
) -> String {
    if roots.is_empty() {
        return path.to_string();
    }
    let Some((prefix, parts)) = split_absolute(path) else {
        return path.to_string();
    };
    let prefix_lc = prefix.to_lowercase();
    let on_this_volume: Vec<&Root> = roots.iter().filter(|r| r.prefix_lc == prefix_lc).collect();
    if on_this_volume.is_empty() {
        return path.to_string();
    }

    let mut out: Vec<String> = Vec::with_capacity(parts.len());
    let mut out_lc: Vec<String> = Vec::with_capacity(parts.len());
    let mut changed = false;
    let mut tail_start = parts.len();

    for (i, part) in parts.iter().enumerate() {
        let part_lc = part.to_lowercase();
        // Roots that `out` is still a proper prefix of.
        let candidates: Vec<&Root> = on_this_volume
            .iter()
            .copied()
            .filter(|r| r.comps.len() > i && r.comps_lc[..i] == out_lc[..])
            .collect();
        if candidates.is_empty() {
            tail_start = i;
            break;
        }
        let aliased = if candidates.iter().any(|r| r.comps_lc[i] == part_lc) {
            None
        } else if could_be_dos_name(part) {
            alias_of_candidate(prefix, &out, part, &candidates, i, oracle, cache)
        } else {
            None
        };
        match aliased {
            Some(long) => {
                changed = true;
                out_lc.push(long.to_lowercase());
                out.push(long);
            }
            None => {
                out.push((*part).to_string());
                out_lc.push(part_lc);
            }
        }
    }

    // Below a daemon-mediated root, resolve what is left so one object has
    // one daemon key.  Uncached: these are ordinary workspace entries the
    // sandbox itself may create, rename and delete.
    let under_mediated = on_this_volume.iter().any(|r| {
        r.kind.is_mediated()
            && r.comps.len() <= out_lc.len()
            && out_lc[..r.comps.len()] == r.comps_lc[..]
    });
    let mut resolving = under_mediated;
    for part in &parts[tail_start..] {
        let mut comp = (*part).to_string();
        if resolving && part.contains('~') && could_be_dos_name(part) {
            match oracle.lookup(&join(prefix, out.iter().map(String::as_str), Some(part))) {
                Lookup::Found { long, .. } => {
                    changed |= long != *part;
                    comp = long;
                }
                Lookup::Missing => resolving = false,
                Lookup::Unknown => {}
            }
        }
        out.push(comp);
    }

    if !changed {
        return path.to_string();
    }
    join(prefix, out.iter().map(String::as_str), None)
}

/// Is `part` — at position `i`, below the already-matched `out` — another
/// name of some candidate root's component `i`?  Returns that component's
/// long spelling if so.
fn alias_of_candidate(
    prefix: &str,
    out: &[String],
    part: &str,
    candidates: &[&Root],
    i: usize,
    oracle: &dyn NameOracle,
    cache: &AliasCache,
) -> Option<String> {
    let part_lc = part.to_lowercase();
    // Either name of the entry: the long one (a root published in its DOS
    // spelling that could not be resolved when the table was built) or the
    // DOS alias itself.
    let names = |lookup: &Lookup| match lookup {
        Lookup::Found { long, short } => {
            long.to_lowercase() == part_lc
                || short.as_deref().is_some_and(|s| s.to_lowercase() == part_lc)
        }
        _ => false,
    };
    let mut asked: Vec<String> = Vec::new();
    for root in candidates {
        let root_path = root.path_through(i);
        let key = root_path.to_lowercase();
        if asked.contains(&key) {
            continue;
        }
        asked.push(key);
        let mut answer = cache.get_or_lookup(&root_path, oracle);
        if answer == Lookup::Missing && part.contains('~') {
            // The root component did not exist when first asked about.  An
            // alias generated for it since then contains `~`, so a `~`
            // spelling is the one case worth asking again.
            answer = cache.refresh(&root_path, oracle);
        }
        match answer {
            ref found @ Lookup::Found { .. } if names(found) => {
                return Some(root.comps[i].clone());
            }
            Lookup::Unknown => {
                let candidate = join(prefix, out.iter().map(String::as_str), Some(part));
                if oracle.same_object(&candidate, &root_path) == Some(true) {
                    return Some(root.comps[i].clone());
                }
            }
            _ => {}
        }
    }
    None
}

fn strip_namespace(path: &str) -> &str {
    path.strip_prefix(r"\\?\")
        .or_else(|| path.strip_prefix(r"\??\"))
        .unwrap_or(path)
}

/// Split an absolute backslash path into its volume prefix (`X:` or
/// `\\server\share`) and the non-empty components below it.
fn split_absolute(path: &str) -> Option<(&str, Vec<&str>)> {
    let bytes = path.as_bytes();
    if let Some(rest) = path.strip_prefix(r"\\") {
        // UNC: `\\server\share\…`.  `\\?\` / `\\.\` are device paths, not
        // UNC, and `canonicalize_for_daemon` has already rewritten the
        // `\\?\UNC\` form to this one.
        if rest.starts_with(['?', '.']) {
            return None;
        }
        let mut it = rest.splitn(3, '\\');
        let server = it.next().filter(|s| !s.is_empty())?;
        let share = it.next().filter(|s| !s.is_empty())?;
        let prefix_len = 2 + server.len() + 1 + share.len();
        let comps = it.next().map(split_components).unwrap_or_default();
        return Some((&path[..prefix_len], comps));
    }
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = &path[2..];
        // `X:rel` is drive-relative, not absolute.
        if !(rest.is_empty() || rest.starts_with('\\')) {
            return None;
        }
        return Some((&path[..2], split_components(rest)));
    }
    None
}

fn split_components(rest: &str) -> Vec<&str> {
    rest.split('\\').filter(|c| !c.is_empty()).collect()
}

fn join<'a>(prefix: &str, comps: impl Iterator<Item = &'a str>, last: Option<&'a str>) -> String {
    let mut s = String::from(prefix);
    for c in comps.chain(last) {
        s.push('\\');
        s.push_str(c);
    }
    if s.len() == prefix.len() && prefix.ends_with(':') {
        s.push('\\');
    }
    s
}

// ─── The live oracle: the host volume, bypassing the device map ────────────

/// Answers [`NameOracle`] questions from the **host** volume.
///
/// Every call is made under a [`stackable_hooks::HookGuard`], so the Win32
/// functions it uses (`FindFirstFileW`, `CreateFileW`, …) reach the real
/// implementations whatever context the classifier was called from — the
/// shim's own hooks would otherwise re-classify the lookup and recurse.
pub(crate) struct HostOracle<'a> {
    /// Pre-redirect volume identity of each drive the launcher redirected.
    pub(crate) redirected: &'a [ah_win_device_map::DriveVolumeIdentity],
}

/// Hook name under which each lookup is logged.  The lookups reach the
/// host volume, not the adapter, whenever the drive's identity is known;
/// logging them keeps the escape census able to attribute the rare case
/// where it is not (`bench/escape_census.py`, `SHIM_CANONICALIZE_HOOKS`).
pub(crate) const LOOKUP_LOG_HOOK: &str = "shim:short-name-lookup";

impl HostOracle<'_> {
    /// The `\\?\` spelling of `path` that resolves on the host: a redirected
    /// drive letter becomes its pre-redirect volume-GUID name, which misses
    /// the process's private device-map directory and resolves in
    /// `\GLOBAL??` (`Local-Sandboxing-on-Windows.md` § 5.10).
    pub(crate) fn host_spelling(&self, path: &str) -> String {
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let letter = (bytes[0] as char).to_ascii_uppercase();
            let rest = &path[2..];
            if let Some(identity) =
                self.redirected.iter().find(|i| i.drive_letter.to_ascii_uppercase() == letter)
            {
                let guid = strip_namespace(&identity.guid_form).trim_end_matches('\\');
                if guid.to_ascii_lowercase().starts_with("volume{") && guid.ends_with('}') {
                    return format!(r"\\?\{guid}{rest}");
                }
            }
            return format!(r"\\?\{letter}:{rest}");
        }
        if let Some(unc) = path.strip_prefix(r"\\") {
            return format!(r"\\?\UNC\{unc}");
        }
        path.to_string()
    }
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide_nul(buf: &[u16]) -> String {
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

impl NameOracle for HostOracle<'_> {
    fn lookup(&self, path: &str) -> Lookup {
        use windows_sys::Win32::Foundation::{
            ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GetLastError, INVALID_HANDLE_VALUE,
        };
        use windows_sys::Win32::Storage::FileSystem::{
            FindClose, FindFirstFileW, WIN32_FIND_DATAW,
        };

        let query = self.host_spelling(path);
        let wide = to_wide(&query);
        let guard = stackable_hooks::HookGuard::new();
        // SAFETY: `wide` is NUL-terminated and outlives the call; `data` is a
        // plain-old-data out-parameter the call fully initialises on success.
        let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
        let answer = if handle == INVALID_HANDLE_VALUE {
            let err = unsafe { GetLastError() };
            if err == ERROR_FILE_NOT_FOUND || err == ERROR_PATH_NOT_FOUND {
                Lookup::Missing
            } else {
                Lookup::Unknown
            }
        } else {
            // SAFETY: `handle` is the valid search handle just returned.
            unsafe { FindClose(handle) };
            let long = from_wide_nul(&data.cFileName);
            let short = from_wide_nul(&data.cAlternateFileName);
            Lookup::Found {
                long,
                short: (!short.is_empty()).then_some(short),
            }
        };
        // Released before logging: the log sink writes a file, and that
        // write is none of this lookup's business.
        drop(guard);
        let (resolved, outcome) = match &answer {
            Lookup::Found { long, short } => (
                format!("{long}|{}", short.as_deref().unwrap_or("-")),
                super::log::Outcome::Ok,
            ),
            Lookup::Missing => (
                "-".to_string(),
                super::log::Outcome::Error(ERROR_FILE_NOT_FOUND),
            ),
            Lookup::Unknown => ("-".to_string(), super::log::Outcome::Error(0)),
        };
        super::log::log_hook_str(
            LOOKUP_LOG_HOOK,
            Some(&query),
            Some(&resolved),
            "lookup",
            outcome,
        );
        answer
    }

    fn same_object(&self, a: &str, b: &str) -> Option<bool> {
        let first = file_identity(&self.host_spelling(a))?;
        let second = file_identity(&self.host_spelling(b))?;
        let same = first == second;
        super::log::log_hook_str(
            LOOKUP_LOG_HOOK,
            Some(a),
            Some(b),
            if same {
                "same-object"
            } else {
                "different-object"
            },
            super::log::Outcome::Ok,
        );
        Some(same)
    }
}

/// `(volume serial, file index)` of the object `path` names, opened without
/// following a reparse point at the final component and with attribute
/// access only.
fn file_identity(path: &str) -> Option<(u32, u32, u32)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GetFileInformationByHandle, OPEN_EXISTING,
    };
    let wide = to_wide(path);
    let _guard = stackable_hooks::HookGuard::new();
    // SAFETY: `wide` is NUL-terminated; every other argument is a constant
    // or null, which `CreateFileW` documents as valid.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: `handle` is valid and `info` is a POD out-parameter.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) } != 0;
    unsafe { CloseHandle(handle) };
    ok.then_some((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A fake namespace: each entry is a full long path plus an optional DOS
    /// alias for its last component.  Lookups match either spelling of the
    /// last component, case-insensitively, below an already-long parent —
    /// the way NTFS resolves one component.
    #[derive(Default)]
    struct FakeFs {
        entries: Vec<(String, Option<&'static str>)>,
        unlistable_parents: Vec<String>,
        lookups: RefCell<Vec<String>>,
    }

    impl FakeFs {
        fn with(mut self, long_path: &str, short: Option<&'static str>) -> Self {
            self.entries.push((long_path.to_string(), short));
            self
        }
        fn find(&self, path: &str) -> Option<&(String, Option<&'static str>)> {
            let (parent, name) = path.rsplit_once('\\')?;
            self.entries.iter().find(|(long, short)| {
                let Some((lp, ln)) = long.rsplit_once('\\') else {
                    return false;
                };
                lp.eq_ignore_ascii_case(parent)
                    && (ln.eq_ignore_ascii_case(name)
                        || short.is_some_and(|s| s.eq_ignore_ascii_case(name)))
            })
        }
    }

    impl NameOracle for FakeFs {
        fn lookup(&self, path: &str) -> Lookup {
            self.lookups.borrow_mut().push(path.to_string());
            if let Some((parent, _)) = path.rsplit_once('\\') {
                if self.unlistable_parents.iter().any(|p| p.eq_ignore_ascii_case(parent)) {
                    return Lookup::Unknown;
                }
            }
            match self.find(path) {
                Some((long, short)) => Lookup::Found {
                    long: long.rsplit_once('\\').map(|(_, n)| n.to_string()).unwrap_or_default(),
                    short: short.map(str::to_string),
                },
                None => Lookup::Missing,
            }
        }
        fn same_object(&self, a: &str, b: &str) -> Option<bool> {
            // Identity = the long path the spelling resolves to, component
            // by component (parents here are listable in the fake).
            let resolve = |p: &str| -> Option<String> {
                let (prefix, parts) = split_absolute(p)?;
                let mut cur = prefix.to_string();
                for part in parts {
                    let probe = format!("{cur}\\{part}");
                    let (long, _) = self.find(&probe)?;
                    cur = long.clone();
                }
                Some(cur.to_lowercase())
            };
            Some(resolve(a)? == resolve(b)?)
        }
    }

    /// Each call gets a fresh cache, so tests cannot observe one another.
    fn resolve(path: &str, roots: &[Root], fs: &FakeFs) -> String {
        resolve_short_names(path, roots, fs, &AliasCache::default())
    }

    fn host() -> FakeFs {
        FakeFs::default()
            .with(r"C:\Users", None)
            .with(r"C:\Users\longusername", Some("LONGUS~1"))
            .with(r"C:\Users\longusername\secret-keys", Some("SECRET~1"))
            .with(r"C:\Users\longusername\secret-keys\id_rsa", None)
            .with(r"C:\Users\longusername\secret-other", Some("SECRET~2"))
            .with(r"C:\Users\longusername\AppData", None)
            .with(r"C:\work", None)
            .with(r"C:\work\agent-harbor", Some("AGENT-~1"))
            .with(
                r"C:\work\agent-harbor\longfilename.txt",
                Some("LONGFI~1.TXT"),
            )
            .with(r"C:\work\agent-harbor-public", Some("AGENT-~2"))
            .with(r"C:\Program Files", Some("PROGRA~1"))
            .with(r"C:\Program Files\tool.exe", None)
    }

    fn roots(fs: &FakeFs) -> Vec<Root> {
        vec![
            Root::new(RootKind::Workspace, r"c:\work\agent-harbor", fs).unwrap(),
            Root::new(
                RootKind::Blacklist,
                r"C:\Users\longusername\secret-keys",
                fs,
            )
            .unwrap(),
        ]
    }

    /// The security property: a short spelling of a workspace path, of a
    /// blacklisted path and of an out-of-workspace path resolves to the
    /// spelling its long form has, so every prefix test that follows sees
    /// the same thing for both.
    #[test]
    fn short_spellings_of_root_paths_resolve_to_the_root_spelling() {
        let fs = host();
        let roots = roots(&fs);
        for (short, long) in [
            (
                r"C:\work\AGENT-~1\src\main.rs",
                r"C:\work\agent-harbor\src\main.rs",
            ),
            (r"C:\work\AGENT-~1", r"C:\work\agent-harbor"),
            (
                r"C:\Users\LONGUS~1\SECRET~1\id_rsa",
                r"C:\Users\longusername\secret-keys\id_rsa",
            ),
            (
                r"C:\Users\longusername\SECRET~1",
                r"C:\Users\longusername\secret-keys",
            ),
            // A file the sandbox is about to CREATE under a short-spelled
            // blacklisted directory: the leaf does not exist, which is
            // exactly where `GetLongPathNameW` used to give up.
            (
                r"C:\Users\LONGUS~1\SECRET~1\new-file.txt",
                r"C:\Users\longusername\secret-keys\new-file.txt",
            ),
        ] {
            assert_eq!(
                resolve(short, &roots, &fs).to_lowercase(),
                long.to_lowercase(),
                "{short} must resolve to the spelling of {long}"
            );
        }
    }

    /// The other direction: a short name that belongs to a *sibling* of a
    /// root must not be pulled into the root.
    #[test]
    fn short_names_of_siblings_stay_outside_the_root() {
        let fs = host();
        let roots = roots(&fs);
        for path in [
            r"C:\work\AGENT-~2\file.txt",
            r"C:\Users\longusername\SECRET~2\x",
            r"C:\Users\LONGUS~1\AppData\Local\Temp\cc1.s",
        ] {
            let out = resolve(path, &roots, &fs).to_lowercase();
            assert!(
                !out.starts_with(r"c:\work\agent-harbor\")
                    && !out.starts_with(r"c:\users\longusername\secret-keys"),
                "{path} names a sibling of a root, not the root; resolved to {out}"
            );
        }
    }

    /// The cost property that motivated the rewrite: a path that shares no
    /// root prefix, or leaves every root at a component that cannot be a DOS
    /// name, is returned untouched with **no** file-system query at all.
    #[test]
    fn paths_that_cannot_alias_a_root_cost_no_lookup() {
        let fs = host();
        let roots = roots(&fs);
        fs.lookups.borrow_mut().clear();
        for path in [
            r"D:\blocksense-dev-deps\mingw-gcc\bin\gcc.exe",
            r"C:\work\agent-harbor\src\deeply\nested\file.rs",
            r"C:\Users\longusername\a-long-directory-name\x",
            r"\\server\share\x",
        ] {
            assert_eq!(resolve(path, &roots, &fs), path);
        }
        assert!(
            fs.lookups.borrow().is_empty(),
            "no lookup may be needed for these paths, got {:?}",
            fs.lookups.borrow()
        );
    }

    /// Root-prefix answers are cached: repeated classification below the
    /// same divergence point asks the file system once.
    #[test]
    fn root_prefix_lookups_are_cached() {
        let fs = host();
        let roots = roots(&fs);
        let cache = AliasCache::default();
        fs.lookups.borrow_mut().clear();
        for _ in 0..50 {
            resolve_short_names(r"C:\Users\longusername\AppData\x", &roots, &fs, &cache);
        }
        assert_eq!(fs.lookups.borrow().len(), 1, "{:?}", fs.lookups.borrow());
    }

    /// Custom (administrator-assigned) short names need not contain `~`.
    #[test]
    fn a_custom_short_name_without_a_tilde_is_still_an_alias() {
        let fs = FakeFs::default()
            .with(r"C:\data", None)
            .with(r"C:\data\very-secret", Some("VS"));
        let roots = vec![Root::new(RootKind::Blacklist, r"C:\data\very-secret", &fs).unwrap()];
        assert_eq!(
            resolve(r"C:\data\vs\key", &roots, &fs),
            r"C:\data\very-secret\key"
        );
    }

    /// A root component that did not exist when first asked about is asked
    /// again for a `~` spelling — the alias it acquired meanwhile has one.
    #[test]
    fn a_root_component_created_later_is_re_asked_for_tilde_spellings() {
        let empty = FakeFs::default().with(r"C:\home", None);
        let roots =
            vec![Root::new(RootKind::Blacklist, r"C:\home\.aws-credentials", &empty).unwrap()];
        let cache = AliasCache::default();
        assert_eq!(
            resolve_short_names(r"C:\home\AWSCRE~1\x", &roots, &empty, &cache),
            r"C:\home\AWSCRE~1\x"
        );
        let later = FakeFs::default()
            .with(r"C:\home", None)
            .with(r"C:\home\.aws-credentials", Some("AWSCRE~1"));
        assert_eq!(
            resolve_short_names(r"C:\home\AWSCRE~1\x", &roots, &later, &cache),
            r"C:\home\.aws-credentials\x"
        );
    }

    /// When the root's parent cannot be listed the DOS alias is unknowable,
    /// so identity decides.
    #[test]
    fn an_unlistable_parent_falls_back_to_object_identity() {
        let mut fs = FakeFs::default()
            .with(r"C:\locked", None)
            .with(r"C:\locked\secret-long", Some("SECRET~1"))
            .with(r"C:\locked\other-long", Some("OTHER-~1"));
        let roots = vec![Root::new(RootKind::Blacklist, r"C:\locked\secret-long", &fs).unwrap()];
        fs.unlistable_parents.push(r"C:\locked".to_string());
        assert_eq!(
            resolve(r"C:\locked\SECRET~1\k", &roots, &fs),
            r"C:\locked\secret-long\k"
        );
        assert_eq!(
            resolve(r"C:\locked\OTHER-~1\k", &roots, &fs),
            r"C:\locked\OTHER-~1\k"
        );
    }

    /// Roots published in their short spelling match long-spelled paths.
    #[test]
    fn a_root_published_in_short_form_is_resolved_once() {
        let fs = host();
        let roots =
            vec![Root::new(RootKind::Blacklist, r"\\?\C:\Users\LONGUS~1\SECRET~1\", &fs).unwrap()];
        assert_eq!(
            roots[0].path_through(2),
            r"C:\Users\longusername\secret-keys"
        );
        assert_eq!(
            resolve(r"C:\Users\longusername\secret-keys\id_rsa", &roots, &fs),
            r"C:\Users\longusername\secret-keys\id_rsa"
        );
    }

    /// Below a mediated root, remaining `~` components are resolved so one
    /// object has one daemon key; below a non-mediated one they are left for
    /// the real API.
    #[test]
    fn inside_the_workspace_short_leaves_resolve_to_one_daemon_key() {
        let fs = host();
        let roots = roots(&fs);
        assert_eq!(
            resolve(r"C:\work\agent-harbor\LONGFI~1.TXT", &roots, &fs),
            r"C:\work\agent-harbor\longfilename.txt"
        );
        // A `~` name the sandbox may have created itself: nothing on the host
        // answers to it, so it stays literal.
        assert_eq!(
            resolve(r"C:\work\agent-harbor\sh-thd.~1", &roots, &fs),
            r"C:\work\agent-harbor\sh-thd.~1"
        );
    }

    #[test]
    fn dos_name_shape() {
        for yes in [
            "PROGRA~1",
            "AGENT-~1",
            "stdio.h",
            "a",
            "LONGFI~1.TXT",
            "VS",
            "x.abc",
        ] {
            assert!(could_be_dos_name(yes), "{yes}");
        }
        for no in [
            "agent-harbor",
            "longfilename.txt",
            ".ssh",
            "a.b.c",
            "x.abcd",
            "",
            "A*",
            "a?",
            "nine-char",
        ] {
            assert!(!could_be_dos_name(no), "{no}");
        }
    }

    #[test]
    fn host_spelling_bypasses_a_redirected_drive() {
        let ids = vec![ah_win_device_map::DriveVolumeIdentity {
            drive_letter: 'D',
            guid_form: r"\\?\Volume{0000-1111}\".to_string(),
            nt_form: r"\Device\HarddiskVolume9".to_string(),
        }];
        let oracle = HostOracle { redirected: &ids };
        assert_eq!(
            oracle.host_spelling(r"d:\ah\x"),
            r"\\?\Volume{0000-1111}\ah\x"
        );
        assert_eq!(oracle.host_spelling(r"C:\x"), r"\\?\C:\x");
        assert_eq!(
            oracle.host_spelling(r"\\srv\share\x"),
            r"\\?\UNC\srv\share\x"
        );
    }

    /// `GetShortPathNameW` of an existing path — the test's independent
    /// source of truth for what the volume actually generated.
    fn short_path_of(path: &std::path::Path) -> Option<String> {
        use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
        let wide = to_wide(&path.to_string_lossy());
        let mut buf = vec![0u16; 1024];
        // SAFETY: `wide` is NUL-terminated; `buf` is writable for its length.
        let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        (len > 0 && (len as usize) < buf.len()).then(|| from_wide_nul(&buf))
    }

    /// A scratch directory on a volume that generates 8.3 names, with one
    /// long-named subdirectory in it; `None` when no candidate volume does
    /// (ReFS, or NTFS with generation disabled — this host's `D:`).
    fn scratch_on_a_short_name_volume() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
        let mut candidates = vec![std::env::temp_dir()];
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            candidates.push(std::path::PathBuf::from(local).join("Temp"));
        }
        let unique = format!(
            "ah-short-name-oracle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        for base in candidates {
            let scratch = base.join(&unique);
            let long = scratch.join("a-long-directory-name-for-8dot3");
            if std::fs::create_dir_all(&long).is_err() {
                continue;
            }
            let generated = short_path_of(&long)
                .is_some_and(|s| !s.eq_ignore_ascii_case(&long.to_string_lossy()));
            if generated {
                return Some((scratch, long));
            }
            let _ = std::fs::remove_dir_all(&scratch);
        }
        None
    }

    /// The live oracle against a real volume: the short spelling the volume
    /// itself generated — for a directory that exists and for a leaf that
    /// does not yet, the create case — resolves to the long spelling, and a
    /// root published in its short spelling matches long-spelled paths.
    #[test]
    fn the_host_oracle_resolves_short_names_the_volume_generated() {
        let Some((scratch, long)) = scratch_on_a_short_name_volume() else {
            #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
            {
                eprintln!(
                    "[skip] no temp volume on this host generates 8.3 names; the fake-oracle \
                     tests above still pin the decision logic"
                );
            }
            return;
        };
        let long_str = long.to_string_lossy().to_string();
        let short_str = short_path_of(&long).expect("generated above");
        let oracle = HostOracle { redirected: &[] };
        let cache = AliasCache::default();

        let roots = vec![Root::new(RootKind::Blacklist, &long_str, &oracle).expect("absolute")];
        for (spelled, expected) in [
            (short_str.clone(), long_str.clone()),
            (
                format!(r"{short_str}\not-created-yet.txt"),
                format!(r"{long_str}\not-created-yet.txt"),
            ),
        ] {
            assert_eq!(
                resolve_short_names(&spelled, &roots, &oracle, &cache).to_lowercase(),
                expected.to_lowercase(),
                "{spelled} is the volume's own short spelling of {expected}"
            );
        }

        let short_root = Root::new(RootKind::Blacklist, &short_str, &oracle).expect("absolute");
        assert_eq!(
            short_root.long_spelling().to_lowercase(),
            long_str.to_lowercase()
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }
}
