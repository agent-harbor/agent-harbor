// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Reprobuild commands the adapter runs, and the documents they print.
//!
//! The adapter never reads a Reprobuild manifest itself: the metadata
//! (projects, repo-sets, repo fragments, snapshots, lock records) is read by
//! `repro`, and this module only runs the command and reads the report it
//! prints. The commands (`reprobuild-pm/spec/CLI/workspace.md`):
//!
//! | Need | Command |
//! |------|---------|
//! | the projects a metadata revision defines | `repro ws projects list --json` in a checkout of the revision |
//! | the repositories of one project | `repro ws projects resolve --at=<commit> --json <name>` in the metadata repository |
//! | a project at its recorded pins | `repro ws restore <metadata> <destination> --projects=<name> --at=<commit> (--snapshot=<name> \| --record=<key>)` |
//!
//! Every command runs with argv only (no shell), no terminal prompts, and a
//! clone pool the preparer owns: the host-wide clones cache and its borrower
//! list are never an argument, an inherited default or a fallback
//! (`REPRO_WORKSPACE_CLONES`,
//! `reprobuild-pm/spec/Workspace-And-Develop-Mode.md` §"Per-invocation
//! clone-object policy"). The preparation commands used here create no
//! workspace membership either: `ws projects list|resolve` only read, and
//! `ws restore` records its membership in the destination it creates.

use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

/// The schema of `repro ws projects resolve --json`.
pub const RESOLVE_SCHEMA: &str = "reprobuild.workspace-set-resolve.v1";
/// The schema of `repro ws projects list --json`.
pub const LIST_SCHEMA: &str = "reprobuild.workspace-sets-list.v1";

/// The first Reprobuild release that has every command the adapter runs
/// (`ws projects resolve --at`, `ws restore`), named in the diagnostic of a
/// `repro` too old to know them.
pub const MINIMUM_REPRO: &str = "0.2.13";

/// Variables that point Git at a repository other than the one named.
pub const REDIRECTING_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// Where a project's pins come from, instead of the tip of each repository's
/// declared branch. Exactly one of `snapshot` and `record` is set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PinSource {
    /// A named pinned state, `snapshots/<name>.toml` of the metadata revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// A lock record: `PROJECT/REPO@SHA`, the record
    /// `locks/<project>/<repo>/<sha>.toml` of a record store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<String>,
    /// Where the record is read from (`--record-store`); by default the
    /// store the metadata checkout names. A record only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_store: Option<String>,
    /// The record store's revision (`--record-store-at`). A record only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_store_at: Option<String>,
}

impl PinSource {
    /// Refuse a source that names no pins, two kinds, or a store without a
    /// record, and any value `repro` could read as an option.
    pub fn validate(&self) -> Result<(), String> {
        match (&self.snapshot, &self.record) {
            (Some(_), None) | (None, Some(_)) => {}
            _ => return Err("name exactly one of `snapshot` and `record`".to_string()),
        }
        if self.record.is_none() && (self.record_store.is_some() || self.record_store_at.is_some())
        {
            return Err("`record-store` and `record-store-at` need a `record`".to_string());
        }
        for (key, value) in [
            ("snapshot", &self.snapshot),
            ("record", &self.record),
            ("record-store", &self.record_store),
            ("record-store-at", &self.record_store_at),
        ] {
            if value.as_deref().is_some_and(|v| v.is_empty() || v.starts_with('-')) {
                return Err(format!("`{key}` must be non-empty and not start with '-'"));
            }
        }
        Ok(())
    }

    /// The `repro ws restore` flags that select this source.
    fn restore_flags(&self) -> Vec<String> {
        let mut flags = Vec::new();
        if let Some(snapshot) = &self.snapshot {
            flags.push(format!("--snapshot={snapshot}"));
        }
        if let Some(record) = &self.record {
            flags.push(format!("--record={record}"));
        }
        if let Some(store) = &self.record_store {
            flags.push(format!("--record-store={store}"));
        }
        if let Some(at) = &self.record_store_at {
            flags.push(format!("--record-store-at={at}"));
        }
        flags
    }
}

/// One repository of a resolved project, as `repro ws projects resolve`
/// reports it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReportedRepository {
    /// The fragment's name.
    pub name: String,
    /// Its checkout path, relative to the workspace root.
    pub path: String,
    /// What it is fetched from.
    pub fetch_url: String,
    /// What it sits on: the pin the fragment declares, else its branch.
    pub revision: String,
    /// The branch the fragment declares (its mainline); empty when the report
    /// carries none.
    #[serde(default)]
    pub branch: String,
    /// `git` or `hg`.
    pub vcs: String,
}

#[derive(Deserialize)]
struct SetReport {
    schema: String,
    status: String,
    #[serde(default)]
    repos: Vec<ReportedRepository>,
    #[serde(default)]
    conflict: Option<serde_json::Value>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct SetsList {
    schema: String,
    sets: Vec<ListedSet>,
}

#[derive(Deserialize)]
struct ListedSet {
    name: String,
    #[serde(default)]
    defined: bool,
}

/// The repositories of a project, in Reprobuild's union order, from the
/// report `repro ws projects resolve --json` prints (also on a refusal, which
/// is data: exit status 1 with the report).
pub fn parse_resolve_report(name: &str, stdout: &str) -> Result<Vec<ReportedRepository>, String> {
    let report: SetReport = serde_json::from_str(stdout)
        .map_err(|e| format!("the resolve report of {name} is not JSON of its schema: {e}"))?;
    if report.schema != RESOLVE_SCHEMA {
        return Err(format!(
            "the resolve report of {name} has schema {}, expected {RESOLVE_SCHEMA}",
            report.schema
        ));
    }
    match report.status.as_str() {
        "resolved" => {}
        "conflict" => {
            return Err(format!(
                "project {name} has a conflicting declaration: {}",
                report
                    .conflict
                    .as_ref()
                    .and_then(|c| c.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("no diagnostic")
            ));
        }
        other => {
            return Err(format!(
                "project {name} does not resolve ({other}): {}",
                report.error.as_deref().unwrap_or("no diagnostic")
            ));
        }
    }
    for repo in &report.repos {
        if repo.vcs != "git" {
            return Err(format!(
                "repository {} of project {name} uses {}, and only git is supported",
                repo.name, repo.vcs
            ));
        }
        relative_path(&repo.path)
            .map_err(|e| format!("repository {} of project {name}: {e}", repo.name))?;
    }
    Ok(report.repos)
}

/// The defined project names of the report `repro ws projects list --json`
/// prints, sorted.
pub fn parse_catalog(stdout: &str) -> Result<Vec<String>, String> {
    let list: SetsList = serde_json::from_str(stdout)
        .map_err(|e| format!("the project listing is not JSON of its schema: {e}"))?;
    if list.schema != LIST_SCHEMA {
        return Err(format!(
            "the project listing has schema {}, expected {LIST_SCHEMA}",
            list.schema
        ));
    }
    let mut names: Vec<String> =
        list.sets.into_iter().filter(|set| set.defined).map(|set| set.name).collect();
    names.sort();
    names.dedup();
    Ok(names)
}

/// `path` as a relative path without `..`, `.` or root components (a
/// checkout root `.` alone is allowed). The adapter reads inside a restored
/// workspace by these paths, so a hostile fragment must not steer it out.
pub fn relative_path(path: &str) -> Result<PathBuf, String> {
    if path == "." {
        return Ok(PathBuf::new());
    }
    let candidate = Path::new(path);
    if path.is_empty() || candidate.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(format!("the path {path:?} is not a plain relative path"));
    }
    Ok(candidate.to_path_buf())
}

/// A configured `repro`: the program, and the clone pool its children use.
#[derive(Clone, Debug)]
pub struct Repro {
    program: String,
    pool: PathBuf,
}

impl Repro {
    /// `program` is an absolute path or a bare name looked up on `PATH`,
    /// never a path relative to the working directory, which a checkout could
    /// supply. `pool` is the directory of the clone pool the commands may use
    /// (`REPRO_WORKSPACE_CLONES`): a preparer-owned one, never the host's.
    pub fn new(program: &str, pool: &Path) -> Result<Self, String> {
        let is_path = program.contains('/') || program.contains('\\');
        if program.is_empty()
            || program.starts_with('-')
            || (is_path && !Path::new(program).is_absolute())
        {
            return Err(format!(
                "repro {program:?} must be an absolute path or a bare program name"
            ));
        }
        if !pool.is_absolute() {
            return Err("the clone pool must be an absolute path".to_string());
        }
        Ok(Self {
            program: program.to_string(),
            pool: pool.to_path_buf(),
        })
    }

    fn run(&self, cwd: &Path, args: &[String]) -> Result<std::process::Output, String> {
        std::fs::create_dir_all(&self.pool)
            .map_err(|e| format!("cannot create the clone pool {}: {e}", self.pool.display()))?;
        let mut command = Command::new(&self.program);
        command.current_dir(cwd).args(args);
        for variable in REDIRECTING_VARIABLES {
            command.env_remove(variable);
        }
        command
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("REPRO_WORKSPACE_CLONES", &self.pool)
            .stdin(Stdio::null());
        command.reliable_output().map_err(|e| {
            format!(
                "cannot run {}: {e} (is Reprobuild {MINIMUM_REPRO} or newer installed?)",
                self.program
            )
        })
    }

    /// Run a command that must succeed and return its stdout.
    fn run_ok(&self, cwd: &Path, args: &[String]) -> Result<String, String> {
        let output = self.run(cwd, args)?;
        if !output.status.success() {
            return Err(failure(&self.program, args, &output));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The defined projects of the metadata checked out at `checkout`.
    pub fn catalog(&self, checkout: &Path) -> Result<Vec<String>, String> {
        let args = ["ws", "projects", "list", "--json"].map(str::to_string);
        parse_catalog(&self.run_ok(checkout, &args)?)
    }

    /// The repositories of project `name` at `commit` of the metadata
    /// repository `metadata` (a bare or ordinary repository: the revision is
    /// read from its object store, never from a working tree).
    pub fn resolve_set(
        &self,
        metadata: &Path,
        commit: &str,
        name: &str,
    ) -> Result<Vec<ReportedRepository>, String> {
        // `repro` has no `--` separator before positional names in every
        // release, so a name that would be read as an option is refused.
        if name.starts_with('-') {
            return Err(format!("the project name {name:?} starts with '-'"));
        }
        let args = vec![
            "ws".to_string(),
            "projects".to_string(),
            "resolve".to_string(),
            format!("--at={commit}"),
            "--json".to_string(),
            name.to_string(),
        ];
        let output = self.run(metadata, &args)?;
        // A refusal is exit status 1 with the report on stdout; anything
        // else without a report is the command failing.
        let stdout = String::from_utf8_lossy(&output.stdout);
        if stdout.trim().is_empty() {
            return Err(failure(&self.program, &args, &output));
        }
        parse_resolve_report(name, &stdout)
    }

    /// Restore project `name` of the metadata `checkout` (at `commit`) at the
    /// pins `source` names, into the absent or empty directory `destination`.
    pub fn restore(
        &self,
        checkout: &Path,
        commit: &str,
        name: &str,
        source: &PinSource,
        destination: &Path,
    ) -> Result<(), String> {
        let mut args = vec![
            "ws".to_string(),
            "restore".to_string(),
            checkout.display().to_string(),
            destination.display().to_string(),
            format!("--projects={name}"),
            format!("--at={commit}"),
        ];
        args.extend(source.restore_flags());
        self.run_ok(checkout, &args).map(|_| ())
    }
}

/// A failed command's diagnostic: its argv, status and stderr, and a hint
/// when `repro` did not know the command or flag at all.
fn failure(program: &str, args: &[String], output: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let hint = if stderr.contains("unknown flag") || stderr.contains("unknown command") {
        format!(
            " (this repro predates the commands the adapter needs: Reprobuild {MINIMUM_REPRO} or newer)"
        )
    } else {
        String::new()
    };
    format!(
        "{program} {} failed ({}): {}{hint}",
        args.join(" "),
        output.status,
        stderr.trim()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pin_source_names_exactly_one_kind() {
        let snapshot = PinSource {
            snapshot: Some("rel".into()),
            ..PinSource::default()
        };
        assert!(snapshot.validate().is_ok());
        assert_eq!(snapshot.restore_flags(), ["--snapshot=rel"]);
        assert!(PinSource::default().validate().is_err());
        let both = PinSource {
            record: Some("p/r@abc".into()),
            ..snapshot.clone()
        };
        assert!(both.validate().is_err());
        let store_alone = PinSource {
            snapshot: Some("rel".into()),
            record_store: Some("/x".into()),
            ..PinSource::default()
        };
        assert!(store_alone.validate().is_err());
        let record = PinSource {
            record: Some("p/r@abc".into()),
            record_store: Some("/store".into()),
            record_store_at: Some("main".into()),
            ..PinSource::default()
        };
        assert!(record.validate().is_ok());
        assert_eq!(
            record.restore_flags(),
            [
                "--record=p/r@abc",
                "--record-store=/store",
                "--record-store-at=main"
            ]
        );
        let option_like = PinSource {
            snapshot: Some("--x".into()),
            ..PinSource::default()
        };
        assert!(option_like.validate().is_err());
    }

    #[test]
    fn the_resolve_report_is_read_and_refusals_are_errors() {
        let resolved = r#"{"schema":"reprobuild.workspace-set-resolve.v1","status":"resolved",
            "repos":[{"name":"lib","path":"libs/lib","remote":"l","fetchUrl":"file:///x/lib",
            "revision":"main","branch":"main","vcs":"git"}],"conflict":null,"error":null}"#;
        let repos = parse_resolve_report("web", resolved).expect("resolved");
        assert_eq!(repos[0].branch, "main");
        assert_eq!(repos[0].fetch_url, "file:///x/lib");

        // A report that carries no branch reads as the empty branch.
        let no_branch = resolved.replace(r#""branch":"main","#, "");
        assert_eq!(
            parse_resolve_report("web", &no_branch).expect("resolved")[0].branch,
            ""
        );

        let conflict = r#"{"schema":"reprobuild.workspace-set-resolve.v1","status":"conflict",
            "repos":[],"conflict":{"message":"two declarations of lib"},"error":null}"#;
        assert!(parse_resolve_report("web", conflict).unwrap_err().contains("two declarations"));
        let error = r#"{"schema":"reprobuild.workspace-set-resolve.v1","status":"error",
            "repos":[],"conflict":null,"error":"unknown set"}"#;
        assert!(parse_resolve_report("web", error).unwrap_err().contains("unknown set"));
        let other_schema = resolved.replace("set-resolve.v1", "set-resolve.v2");
        assert!(parse_resolve_report("web", &other_schema).is_err());
        let hg = resolved.replace(r#""vcs":"git""#, r#""vcs":"hg""#);
        assert!(parse_resolve_report("web", &hg).unwrap_err().contains("only git"));
        let traversal = resolved.replace("libs/lib", "../lib");
        assert!(parse_resolve_report("web", &traversal).is_err());
        assert!(parse_resolve_report("web", "not json").is_err());
    }

    #[test]
    fn the_catalog_lists_defined_projects_sorted() {
        let listing = r#"{"schema":"reprobuild.workspace-sets-list.v1","sets":[
            {"name":"web","enabled":false,"defined":true},
            {"name":"common","enabled":true,"defined":true},
            {"name":"ghost","enabled":true,"defined":false}]}"#;
        assert_eq!(parse_catalog(listing).expect("catalog"), ["common", "web"]);
        assert!(parse_catalog(&listing.replace("sets-list.v1", "sets-list.v9")).is_err());
    }

    #[test]
    fn paths_stay_inside_the_workspace() {
        assert!(relative_path("libs/lib").is_ok());
        assert_eq!(relative_path(".").expect("root"), PathBuf::new());
        for bad in ["", "/abs", "../up", "a/../b", "./a"] {
            assert!(relative_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_repro_program_is_absolute_or_a_bare_name() {
        let pool = Path::new("/pool");
        assert!(Repro::new("repro", pool).is_ok());
        assert!(Repro::new("/nix/store/x/bin/repro", pool).is_ok());
        for bad in ["", "-x", "./repro", "bin/repro"] {
            assert!(Repro::new(bad, pool).is_err(), "{bad:?}");
        }
        assert!(Repro::new("repro", Path::new("pool")).is_err());
    }
}
