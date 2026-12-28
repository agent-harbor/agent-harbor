// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! References a recipe makes outside its checkout, and the copy that never
//! leaves it.
//!
//! A repository recipe that names anything outside its checkout is refused
//! until the user's consent can be given (`specs/Project-VM-Recipes.md`
//! § "Secret + host-file hygiene", applying the rule of
//! `specs/Configuration.md` § "Trust-tiered secret-shielding sources").
//! [`refuse_outside_references`] is the gate: it classifies every path the
//! recipe names without opening any of them. [`open_beneath`] is the copy's
//! own check: it opens a path from the checkout root one component at a time
//! and follows no link, so a path swapped for a link after the gate is
//! refused instead of read.

use std::ffi::OsString;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

use ah_process_output::ReliableOutput;

use crate::host_file::{HostFileSourceError, expand_path};
use crate::schema::{BaseKind, Recipe};

/// What a recipe named outside its checkout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideReference {
    /// The stage that names it; `None` for recipe-level entries.
    pub stage: Option<String>,
    /// The recipe field, such as `host_file` or `secret host_env`.
    pub kind: &'static str,
    /// The reference as the recipe writes it.
    pub written: String,
    /// Where it resolved, when it resolves to a path.
    pub resolved: Option<PathBuf>,
}

/// The refusal: exit status 3 on the CLI, `approval_required` over REST.
#[derive(Debug)]
pub struct OutsideReferencesRefused {
    /// The recipe file.
    pub recipe: PathBuf,
    /// The checkout it belongs to.
    pub checkout: PathBuf,
    /// Everything it names outside that checkout.
    pub references: Vec<OutsideReference>,
}

impl OutsideReferencesRefused {
    /// The CLI's exit status for this refusal.
    pub const EXIT_STATUS: i32 = 3;
    /// The refusal's machine-readable code.
    pub const CODE: &'static str = "approval_required";
}

impl fmt::Display for OutsideReferencesRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let recipe = self.recipe.strip_prefix(&self.checkout).unwrap_or(&self.recipe);
        write!(
            f,
            "{}: the recipe {} in {} would read from outside its checkout: ",
            Self::CODE,
            escape_repository_text(&recipe.display().to_string()),
            escape_repository_text(&self.checkout.display().to_string()),
        )?;
        for (index, reference) in self.references.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            write!(
                f,
                "{} {}",
                reference.kind,
                escape_repository_text(&reference.written)
            )?;
            if let Some(resolved) = &reference.resolved {
                let resolved = resolved.display().to_string();
                write!(f, " (resolves to {})", escape_repository_text(&resolved))?;
            }
            if let Some(stage) = &reference.stage {
                write!(f, " in stage {}", escape_repository_text(stage))?;
            }
        }
        f.write_str(
            ". Building such a recipe needs an approval that this version of Agent Harbor \
             cannot give yet. Remove these references, or point them inside the checkout.",
        )
    }
}

impl std::error::Error for OutsideReferencesRefused {}

/// Render repository-controlled text for a terminal or a log line. Control
/// characters, bidirectional overrides and other format characters become
/// `\u{..}` escapes and a backslash is doubled, so the text cannot move the
/// cursor, reorder what is shown or forge a line. Nothing is shortened.
pub fn escape_repository_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let format_char = matches!(c,
            '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff9}'..='\u{fffb}');
        if c == '\\' {
            out.push_str("\\\\");
        } else if c.is_control() || format_char {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// The checkout a recipe belongs to: the nearest folder at or above the
/// recipe root that holds `.git`, `.hg` or `.jj`, otherwise the recipe root
/// itself. A folder found at or above the home folder does not count (a home
/// kept as a dotfiles checkout must not make all of it inside); the recipe
/// root is used then. Canonical, so prefix tests on resolved paths are
/// meaningful.
pub fn checkout_root(recipe_root: &Path) -> io::Result<PathBuf> {
    let recipe_root = std::fs::canonicalize(recipe_root)?;
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .and_then(|home| std::fs::canonicalize(home).ok());
    let found = recipe_root.ancestors().find(|dir| {
        [".git", ".hg", ".jj"]
            .iter()
            .any(|vcs| std::fs::symlink_metadata(dir.join(vcs)).is_ok())
    });
    Ok(match found {
        Some(dir) if !home.as_deref().is_some_and(|home| home.starts_with(dir)) => {
            dir.to_path_buf()
        }
        _ => recipe_root,
    })
}

/// Refuse a recipe that names anything outside its checkout.
pub fn refuse_outside_references(
    recipe: &Recipe,
    recipe_path: &Path,
    recipe_root: &Path,
) -> Result<(), anyhow::Error> {
    let checkout = checkout_root(recipe_root)?;
    let references = outside_references(recipe, &std::fs::canonicalize(recipe_root)?, &checkout);
    if references.is_empty() {
        return Ok(());
    }
    let recipe_path = std::fs::canonicalize(recipe_path).unwrap_or(recipe_path.to_path_buf());
    Err(OutsideReferencesRefused {
        recipe: recipe_path,
        checkout,
        references,
    }
    .into())
}

/// Every reference of `recipe` outside `checkout`. Opens no file: paths are
/// expanded, normalized and, where they exist, canonicalized.
pub fn outside_references(
    recipe: &Recipe,
    recipe_root: &Path,
    checkout: &Path,
) -> Vec<OutsideReference> {
    let mut found = Vec::new();
    // Kept apart while `check` holds `found`.
    let mut apart = Vec::new();
    let mut inputs: Vec<PathBuf> = Vec::new();
    // `file`: the copy opens this path itself, and follows no link on it.
    let mut check =
        |stage: Option<&str>, kind: &'static str, written: &str, expand: bool, file: bool| {
            let (path, resolved_to_nothing) = match resolve(written, recipe_root, expand) {
                Resolved::Path(path, unset) => (onto_checkout(&path, checkout), unset),
                Resolved::Unresolvable => {
                    // `~` without a home: it names a home, which is outside.
                    found.push(reference(stage, kind, written, None));
                    return None;
                }
                Resolved::Malformed => return None, // the build reports it
            };
            let exists = std::fs::symlink_metadata(&path).is_ok();
            // An unset optional variable that leaves a path to nothing reads
            // nothing; any other path outside is refused by name.
            let outside = if !path.starts_with(checkout) {
                !resolved_to_nothing || exists
            } else {
                exists && std::fs::canonicalize(&path).is_ok_and(|real| !real.starts_with(checkout))
            };
            if outside {
                found.push(reference(stage, kind, written, Some(path)));
                None
            } else if file && exists && link_below(checkout, &path) {
                // Refused now, as the copy would refuse it after the VM exists.
                let written = format!("{written} (through a link)");
                found.push(reference(
                    stage,
                    kind,
                    &written,
                    std::fs::canonicalize(&path).ok(),
                ));
                None
            } else {
                Some(path)
            }
        };
    for stage in recipe.execution_stages() {
        let name = Some(stage.name.as_str());
        let mut scripts = stage.idempotence_script_paths();
        if !scripts.contains(&stage.script.as_str()) {
            scripts.push(stage.script.as_str());
        }
        for script in scripts.into_iter().filter(|s| !s.is_empty()) {
            check(name, "script", script, false, true);
        }
        for input in &stage.cache_key_inputs {
            // A glob's expansion is bounded by the folder before its first
            // glob character, unless a `..` after it climbs out again (the
            // schema rejects `..` in cache inputs too; this does not rely on
            // that).
            let (folder, rest) = match input.find(['*', '?', '[', '{']) {
                Some(at) => {
                    let literal = &input[..at];
                    let folder = literal.rfind('/').map_or("", |slash| &literal[..slash]);
                    (folder, &input[at..])
                }
                None => (input.as_str(), ""),
            };
            if rest.split(['/', '\\']).any(|part| part == "..") {
                apart.push(reference(name, "cache_key_inputs", input, None));
                continue;
            }
            if let Some(path) = check(name, "cache_key_inputs", folder, false, false) {
                inputs.push(path);
            }
        }
        for host_file in &stage.host_files {
            check(name, "host_file", &host_file.source, true, true);
        }
        for secret in &stage.secrets {
            if let Some(variable) = &secret.host_env {
                if std::env::var_os(variable).is_some() {
                    apart.push(reference(name, "secret host_env", variable, None));
                }
            }
            if let Some(file) = &secret.host_file {
                check(name, "secret host_file", file, true, true);
            }
        }
        for share in &stage.shares {
            if let Some(path) = check(name, "share", &share.host, false, false) {
                inputs.push(path);
            }
        }
    }
    if let Some(script) = &recipe.shutdown.finalize_script {
        check(None, "finalize_script", script, false, true);
    }
    if recipe.base.kind == BaseKind::Devcontainer {
        if let Some(dockerfile) = crate::docker::sibling_dockerfile_for_recipe(recipe, recipe_root)
        {
            let written = dockerfile.strip_prefix(recipe_root).unwrap_or(&dockerfile);
            check(
                None,
                "sibling Dockerfile",
                &written.display().to_string(),
                false,
                true,
            );
        }
    }
    found.extend(apart);
    for (link, target) in escaping_links(checkout, recipe_root, &inputs) {
        let written = link.strip_prefix(checkout).unwrap_or(&link).display().to_string();
        found.push(reference(None, "link", &written, Some(target)));
    }
    found
}

/// The optional host files of `recipe` that name nothing that exists, as
/// `(stage, source)`. The build leaves them out without failing; callers
/// say so, since a host binary that is not there is easy to miss.
pub fn absent_optional_host_files(recipe: &Recipe, recipe_root: &Path) -> Vec<(String, String)> {
    let Ok(recipe_root) = std::fs::canonicalize(recipe_root) else {
        return Vec::new();
    };
    let mut absent = Vec::new();
    for stage in recipe.execution_stages() {
        for host_file in stage.host_files.iter().filter(|file| file.optional) {
            if let Resolved::Path(path, _) = resolve(&host_file.source, &recipe_root, true) {
                if std::fs::symlink_metadata(&path).is_err() {
                    absent.push((stage.name.clone(), host_file.source.clone()));
                }
            }
        }
    }
    absent
}

fn reference(
    stage: Option<&str>,
    kind: &'static str,
    written: &str,
    resolved: Option<PathBuf>,
) -> OutsideReference {
    OutsideReference {
        stage: stage.map(str::to_string),
        kind,
        written: written.to_string(),
        resolved,
    }
}

enum Resolved {
    /// The normalized absolute path, and whether an unset variable was
    /// replaced by nothing on the way.
    Path(PathBuf, bool),
    Unresolvable,
    Malformed,
}

fn resolve(written: &str, recipe_root: &Path, expand: bool) -> Resolved {
    if !expand {
        return Resolved::Path(normalize(&recipe_root.join(written)), false);
    }
    // First as the build expands it. Only when that fails on an unset
    // variable without a fallback is the variable read as nothing, which is
    // what the path then names: `${UNSET}/ah` is `/ah`.
    let mut unset = false;
    let mut expanded = expand_path(written, &mut |name: &str| std::env::var_os(name));
    if matches!(&expanded, Err(HostFileSourceError::UnsetVariable { variable, .. }) if variable.as_str() != "HOME")
    {
        unset = true;
        expanded = expand_path(written, &mut |name: &str| {
            std::env::var_os(name).or_else(|| (name != "HOME").then(OsString::new))
        });
    }
    match expanded {
        Ok(path) => Resolved::Path(normalize(&recipe_root.join(path)), unset),
        Err(_) if written.starts_with("~/") || written == "~" => Resolved::Unresolvable,
        Err(_) => Resolved::Malformed,
    }
}

/// A path whose prefix reaches the checkout through a link (a linked home
/// folder, say) is rebased onto the canonical checkout. Only the prefix up
/// to the checkout root is resolved; what lies below stays as written, so a
/// link inside the checkout is never followed here.
pub(crate) fn onto_checkout(path: &Path, checkout: &Path) -> PathBuf {
    if path.starts_with(checkout) {
        return path.to_path_buf();
    }
    let ancestors: Vec<&Path> = path.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        if std::fs::canonicalize(ancestor).is_ok_and(|real| real == checkout) {
            if let Ok(rest) = path.strip_prefix(ancestor) {
                return checkout.join(rest);
            }
        }
    }
    path.to_path_buf()
}

/// Whether a component of `path` below `checkout` is a link.
fn link_below(checkout: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(checkout) else {
        return false;
    };
    let mut at = checkout.to_path_buf();
    relative.components().any(|component| {
        at.push(component);
        std::fs::symlink_metadata(&at).is_ok_and(|meta| meta.file_type().is_symlink())
    })
}

/// Resolve `.` and `..` by the text alone. A `..` that follows a link is
/// thereby read as the link's parent, never its target's; the copy opens the
/// result without following links, so the two readings cannot differ there.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Links whose target leaves `checkout`, among the files the build takes in
/// (everything beneath `inputs`: shares and cache inputs). A link elsewhere in
/// the repository does not count.
fn escaping_links(
    checkout: &Path,
    recipe_root: &Path,
    inputs: &[PathBuf],
) -> Vec<(PathBuf, PathBuf)> {
    if inputs.is_empty() {
        return Vec::new();
    }
    let tracked = tracked_links(checkout);
    let mut links = tracked.clone().unwrap_or_default();
    for input in inputs {
        // The tracked list stands for a whole-checkout input, whose copy
        // takes tracked files only; a narrower input is walked, since its
        // copy carries untracked files too.
        if tracked.is_none() || (input != checkout && input != recipe_root) {
            walk_links(input, &mut links);
        }
    }
    links.sort();
    links.dedup();
    links
        .into_iter()
        .filter(|link| inputs.iter().any(|input| link.starts_with(input)))
        .filter_map(|link| {
            // The real target when it resolves (a link through another link
            // may look inside by its text alone), else the text.
            let target = std::fs::read_link(&link).ok()?;
            let by_text = normalize(&link.parent()?.join(&target));
            let resolved = std::fs::canonicalize(&link).unwrap_or(by_text);
            (!resolved.starts_with(checkout)).then_some((link, resolved))
        })
        .collect()
}

fn tracked_links(checkout: &Path) -> Option<Vec<PathBuf>> {
    std::fs::symlink_metadata(checkout.join(".git")).ok()?;
    // The checkout is not trusted, nor is its `.git/config`: the crate's
    // hardened git ignores the user's and system configuration and turns
    // off hooks and `core.fsmonitor`, the only setting `ls-files` reads that
    // can name a program. It also drops the caller's repository variables,
    // so the command reads this checkout's index and no other.
    let output = crate::docker::hardened_git_command()
        .arg("-C")
        .arg(checkout)
        .args(["ls-files", "-s", "-z", "--recurse-submodules"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .reliable_output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let listing = String::from_utf8_lossy(&output.stdout);
    Some(
        listing
            .split('\0')
            .filter_map(|entry| {
                let (meta, path) = entry.split_once('\t')?;
                meta.starts_with("120000 ").then(|| checkout.join(path))
            })
            .collect(),
    )
}

fn walk_links(path: &Path, links: &mut Vec<PathBuf>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        links.push(path.to_path_buf());
    } else if meta.is_dir() {
        for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
            if entry.file_name() != ".git" {
                walk_links(&entry.path(), links);
            }
        }
    }
}

fn refused(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "refused to read {}: {why}",
            escape_repository_text(&path.display().to_string())
        ),
    )
}

/// Open `path`, a recipe-named file, for reading only if it lies beneath the
/// checkout of `recipe_root` and no component below the checkout is a link.
/// The checkout and the recipe root themselves are trusted, so they are
/// canonicalized and `path` is rebased onto them before the walk.
pub(crate) fn open_beneath(recipe_root: &Path, path: &Path) -> io::Result<File> {
    let real_root = std::fs::canonicalize(recipe_root)?;
    let checkout = checkout_root(&real_root)?;
    let rebased = match path.strip_prefix(recipe_root) {
        Ok(relative) => real_root.join(relative),
        Err(_) => real_root.join(path),
    };
    let path = onto_checkout(&normalize(&rebased), &checkout);
    let relative = path
        .strip_prefix(&checkout)
        .map_err(|_| refused(&path, "it is outside the checkout"))?;
    let file = open_components(&checkout, relative).map_err(|error| {
        let mut at = checkout.clone();
        for component in relative.components() {
            at.push(component);
            if std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
                return refused(&path, &format!("{} is a link", at.display()));
            }
        }
        error
    })?;
    if !file.metadata()?.is_file() {
        return Err(refused(&path, "it is not a regular file"));
    }
    Ok(file)
}

#[cfg(unix)]
fn open_components(checkout: &Path, relative: &Path) -> io::Result<File> {
    use nix::fcntl::{OFlag, openat};
    use nix::sys::stat::Mode;

    let mut dir = File::open(checkout)?;
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let kind = if components.peek().is_none() {
            OFlag::O_NONBLOCK
        } else {
            OFlag::O_DIRECTORY
        };
        let flags = OFlag::O_RDONLY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC | kind;
        dir = openat(&dir, component.as_os_str(), flags, Mode::empty())?.into();
    }
    Ok(dir)
}

/// Without `openat`, each component is checked and the file opened after:
/// the window between the two stays open on these platforms.
#[cfg(not(unix))]
fn open_components(checkout: &Path, relative: &Path) -> io::Result<File> {
    let mut at = checkout.to_path_buf();
    for component in relative.components() {
        at.push(component);
        if std::fs::symlink_metadata(&at)?.file_type().is_symlink() {
            return Err(refused(&at, "it is a link"));
        }
    }
    File::open(at)
}

/// Copy `source` to `dest` through [`open_beneath`], keeping its mode.
pub(crate) fn copy_beneath(recipe_root: &Path, source: &Path, dest: &Path) -> io::Result<()> {
    let mut input = open_beneath(recipe_root, source)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut output = File::create(dest)?;
    io::copy(&mut input, &mut output)?;
    output.set_permissions(input.metadata()?.permissions())?;
    Ok(())
}
