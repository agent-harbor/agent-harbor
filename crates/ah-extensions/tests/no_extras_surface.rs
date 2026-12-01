// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! No "extras" surface is left (M9g of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`).
//!
//! "Extras" is the old name of the Extensions system. The operator's decision
//! of 2026-11-27 replaced it "with no aliases unless an existing client needs
//! one" (REST-Service/API.md § Extensions; CLI/extensions.md). This test scans
//! every file tracked in the repository and reports what the rename must not
//! leave behind:
//!
//! * a route under the old name: `/api/v1/extras`, `/api/v1/plugin/extras` or
//!   `/api/v1/marketplace/extras`, registered by a server (`.route("…")`),
//!   called by a TypeScript client, or documented in a spec;
//! * an `ah extras` command alias (a clap `alias`, `aliases`, `visible_alias`
//!   or `name` of `"extras"`);
//! * an `ah-extra.json` reader (a string literal naming the retired manifest);
//! * a public `Extra*` type (Rust `pub struct|enum|trait|type`, TypeScript
//!   `export interface|type|class|enum`).
//!
//! Recorded history is not reported: milestone and issue files, the
//! third-party clones, and a spec line that carries a date (a dated note says
//! what the name was, which is the point of it).
//!
//! [`ALLOWED`] holds the only alias the manager approved (2026-12-01): the
//! Marketplace browse route's old path, kept for the deployed agent-harbor.com
//! website until the build that calls the new path is deployed. Each entry
//! must still match, so a removed alias cannot linger here.
//!
//! No mocks: the scan reads the real tracked files through `git ls-files`.
//! The rules are also run over planted sources, so each one is shown able to
//! fail (the vacuity guard plants an `/api/v1/extras` route) and the history
//! exemptions are shown to hold (the negative control).

use std::path::{Path, PathBuf};
use std::process::Command;

// `Command::output` is disallowed here (#681); this reads the output reliably.
use ah_process_output::ReliableOutput;

/// What kind of old-name surface a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Route,
    CliAlias,
    ManifestReader,
    PublicType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Finding {
    path: String,
    line: usize,
    kind: Kind,
    text: String,
}

/// The approved aliases: `(path, kind, text the line contains, reason)`.
const ALLOWED: &[(&str, Kind, &str, &str)] = &[
    (
        "crates/ah-rest-server/src/server.rs",
        Kind::Route,
        "\"/marketplace/extras\"",
        "temporary: the deployed agent-harbor.com website calls it until its \
         build that calls /api/v1/marketplace/extensions is deployed (manager, \
         2026-12-01; M9g deliverable 3)",
    ),
    (
        "specs/REST-Service/API.md",
        Kind::Route,
        "/api/v1/marketplace/extras",
        "the spec's record of that temporary alias and its removal",
    ),
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root exists")
}

/// This file plants the old names in its fixtures, so it is not scanned.
const SELF: &str = "crates/ah-extensions/tests/no_extras_surface.rs";

/// Recorded history, which keeps the old name on purpose.
fn is_history(path: &str) -> bool {
    path.starts_with("milestones/")
        || path.starts_with("issues/")
        || path.starts_with("third-party/")
        || path.ends_with(".org")
        || path == SELF
}

/// A `YYYY-MM-DD` date anywhere in the line: a dated note.
fn has_date(line: &str) -> bool {
    let b = line.as_bytes();
    b.windows(10).any(|w| {
        w[..4].iter().all(u8::is_ascii_digit)
            && w[4] == b'-'
            && w[5..7].iter().all(u8::is_ascii_digit)
            && w[7] == b'-'
            && w[8..].iter().all(u8::is_ascii_digit)
    })
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'-'
}

/// Whether `s` (a route literal) is an old-name route: an optional
/// `/api/v1`, an optional `/plugin` or `/marketplace`, then `/extras` ending
/// the path or followed by `/`, `?` or `{`.
fn is_extras_route(s: &str) -> bool {
    let s = s.strip_prefix("/api/v1").unwrap_or(s);
    let s = s
        .strip_prefix("/plugin")
        .or_else(|| s.strip_prefix("/marketplace"))
        .unwrap_or(s);
    match s.strip_prefix("/extras") {
        Some(rest) => rest.bytes().next().is_none_or(|c| matches!(c, b'/' | b'?' | b'{')),
        None => false,
    }
}

/// The double-quoted string literals of a line (no escapes inside matter here).
fn string_literals(line: &str) -> Vec<&str> {
    line.split('"').skip(1).step_by(2).collect()
}

/// The `(line number, literal)` of the first string literal after each
/// `.route(` in a Rust source, which may sit on the next line.
fn rust_route_paths(content: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut pending: Option<usize> = None;
    for (i, line) in content.lines().enumerate() {
        let mut rest = line;
        loop {
            if pending.is_some() {
                if let Some(lit) = string_literals(rest).first() {
                    out.push((i + 1, (*lit).to_string()));
                    pending = None;
                } else if !rest.trim().is_empty() {
                    pending = None;
                }
            }
            match rest.find(".route(") {
                Some(at) => {
                    pending = Some(i);
                    rest = &rest[at + ".route(".len()..];
                }
                None => break,
            }
        }
    }
    out
}

/// TypeScript client paths: `/extras` opening a literal (`'/extras'`,
/// `` `/api/v1/extras` ``), or `/marketplace/extras` or `/plugin/extras`
/// after a base-URL interpolation (`${apiBaseUrl()}/marketplace/extras`).
fn ts_route_in(line: &str) -> bool {
    let b = line.as_bytes();
    let mut from = 0;
    while let Some(at) = line[from..].find("/extras") {
        let at = from + at;
        from = at + 1;
        if b.get(at + "/extras".len()).is_some_and(|c| is_ident(*c)) {
            continue;
        }
        let head = &line[..at];
        let (head, scoped) =
            match head.strip_suffix("/marketplace").or_else(|| head.strip_suffix("/plugin")) {
                Some(h) => (h, true),
                None => (head, false),
            };
        let head = head.strip_suffix("/api/v1").unwrap_or(head);
        match head.bytes().last() {
            Some(b'\'' | b'"' | b'`') => return true,
            Some(b'}') if scoped => return true,
            _ => {}
        }
    }
    false
}

/// `pub struct|enum|trait|type Extra<Upper>` / `export interface|type|class|enum Extra<Upper>`.
fn declares_extra_type(line: &str, keywords: &[&str], visibility: &str) -> bool {
    let t = line.trim_start();
    let Some(t) = t.strip_prefix(visibility) else {
        return false;
    };
    keywords.iter().any(|kw| {
        t.strip_prefix(kw)
            .and_then(|r| r.strip_prefix("Extra"))
            .and_then(|r| r.bytes().next())
            .is_some_and(|c| c.is_ascii_uppercase())
    })
}

/// A clap attribute naming `"extras"` as the command's name or an alias.
fn is_cli_alias(line: &str) -> bool {
    let t = line.trim_start();
    (t.starts_with("#[command(") || t.starts_with("#[clap("))
        && [
            "alias",
            "aliases",
            "visible_alias",
            "visible_aliases",
            "name",
        ]
        .iter()
        .any(|key| {
            t.match_indices(key).any(|(at, _)| {
                let after = t[at + key.len()..].trim_start();
                after.strip_prefix('=').is_some_and(|v| {
                    let v = v.trim_start().trim_start_matches('[');
                    v.split(']').next().unwrap_or("").contains("\"extras\"")
                })
            })
        })
}

/// The findings in one file. `path` is repository-relative.
fn scan(path: &str, content: &str) -> Vec<Finding> {
    if is_history(path) {
        return Vec::new();
    }
    let ext = path.rsplit('.').next().unwrap_or("");
    let mut out = Vec::new();
    let mut push = |line: usize, kind: Kind, text: &str| {
        out.push(Finding {
            path: path.to_string(),
            line,
            kind,
            text: text.trim().to_string(),
        })
    };
    let lines: Vec<&str> = content.lines().collect();
    match ext {
        "rs" => {
            for (n, lit) in rust_route_paths(content) {
                if is_extras_route(&lit) {
                    push(n, Kind::Route, lines[n - 1]);
                }
            }
            for (i, line) in lines.iter().enumerate() {
                if is_cli_alias(line) {
                    push(i + 1, Kind::CliAlias, line);
                }
                if string_literals(line).iter().any(|s| s.contains("ah-extra.json")) {
                    push(i + 1, Kind::ManifestReader, line);
                }
                if declares_extra_type(line, &["struct ", "enum ", "trait ", "type "], "pub ") {
                    push(i + 1, Kind::PublicType, line);
                }
            }
        }
        "ts" | "tsx" | "js" | "mjs" | "cjs" => {
            for (i, line) in lines.iter().enumerate() {
                let code = line.trim_start();
                let comment =
                    code.starts_with("//") || code.starts_with('*') || code.starts_with("/*");
                if !comment && ts_route_in(line) {
                    push(i + 1, Kind::Route, line);
                }
                if !comment
                    && ["'", "\"", "`"].iter().any(|q| line.contains(&format!("ah-extra.json{q}")))
                {
                    push(i + 1, Kind::ManifestReader, line);
                }
                if declares_extra_type(line, &["interface ", "type ", "class ", "enum "], "export ")
                {
                    push(i + 1, Kind::PublicType, line);
                }
            }
        }
        "py" | "sh" => {
            for (i, line) in lines.iter().enumerate() {
                if !line.trim_start().starts_with('#')
                    && ["'", "\""].iter().any(|q| line.contains(&format!("ah-extra.json{q}")))
                {
                    push(i + 1, Kind::ManifestReader, line);
                }
            }
        }
        "md" => {
            for (i, line) in lines.iter().enumerate() {
                if has_date(line) {
                    continue;
                }
                let mut from = 0;
                while let Some(at) = line[from..].find("/api/v1/") {
                    let at = from + at;
                    from = at + 1;
                    let path_text: String = line[at..]
                        .chars()
                        .take_while(|c| !c.is_whitespace() && !matches!(c, '`' | ')' | '"' | ','))
                        .collect();
                    if is_extras_route(&path_text) {
                        push(i + 1, Kind::Route, line);
                        break;
                    }
                }
            }
        }
        _ => {}
    }
    out
}

fn tracked_files(root: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .reliable_output()
        .expect("git ls-files runs");
    assert!(
        out.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .expect("tracked paths are UTF-8")
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect()
}

/// Every finding in the tracked files, plus the planted `(path, content)` ones.
fn scan_repository(planted: &[(&str, &str)]) -> Vec<Finding> {
    let root = repo_root();
    let mut found = Vec::new();
    for path in tracked_files(&root) {
        // A deleted-but-tracked path, a submodule or a binary file has no text to scan.
        let Ok(content) = std::fs::read_to_string(root.join(&path)) else {
            continue;
        };
        found.extend(scan(&path, &content));
    }
    for (path, content) in planted {
        found.extend(scan(path, content));
    }
    found
}

fn allowed(f: &Finding) -> bool {
    ALLOWED
        .iter()
        .any(|(path, kind, text, _)| f.path == *path && f.kind == *kind && f.text.contains(text))
}

fn report(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|f| format!("  {}:{} {:?}: {}", f.path, f.line, f.kind, f.text))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn no_extras_surface_is_left() {
    let found = scan_repository(&[]);
    let left: Vec<Finding> = found.iter().filter(|f| !allowed(f)).cloned().collect();
    assert!(
        left.is_empty(),
        "the old \"extras\" name is still a surface (rename it, or record history with a date):\n{}",
        report(&left)
    );
    for (path, kind, text, reason) in ALLOWED {
        let hits = found
            .iter()
            .filter(|f| f.path == *path && f.kind == *kind && f.text.contains(text))
            .count();
        assert_eq!(
            hits, 1,
            "the approved alias {path} {kind:?} {text:?} ({reason}) must match exactly one line; \
             remove it from ALLOWED once the alias is gone"
        );
    }
}

/// Vacuity guard: a planted `/api/v1/extras` route is found, in the repository scan too.
#[test]
fn the_check_finds_a_planted_extras_route() {
    let server = "let app = Router::new()\n    .route(\n        \"/api/v1/extras\",\n        get(list),\n    );\n";
    let planted = scan("crates/ah-rest-server/src/planted.rs", server);
    assert_eq!(planted.len(), 1, "{planted:?}");
    assert_eq!((planted[0].kind, planted[0].line), (Kind::Route, 3));

    let without = scan_repository(&[]).into_iter().filter(|f| !allowed(f)).count();
    let with = scan_repository(&[("crates/ah-rest-server/src/planted.rs", server)])
        .into_iter()
        .filter(|f| !allowed(f))
        .count();
    assert_eq!(
        with,
        without + 1,
        "the planted route is reported by the repository scan"
    );
}

/// Each rule fires on its own planted surface, and passes the new name.
#[test]
fn each_rule_fires_on_the_old_name_and_not_the_new() {
    let cases: &[(&str, &str, Option<Kind>)] = &[
        (
            "a.rs",
            ".route(\"/plugin/extras\", get(x))",
            Some(Kind::Route),
        ),
        (
            "a.rs",
            ".route(\"/extras/{name}\", get(x))",
            Some(Kind::Route),
        ),
        ("a.rs", ".route(\"/extensions/{name}\", get(x))", None),
        ("a.rs", ".route(\"/catalog/extras\", get(x))", None),
        (
            "a.rs",
            "#[command(name = \"extensions\", alias = \"extras\")]",
            Some(Kind::CliAlias),
        ),
        (
            "a.rs",
            "#[command(visible_aliases = [\"ext\", \"extras\"])]",
            Some(Kind::CliAlias),
        ),
        ("a.rs", "#[serde(default, alias = \"extras\")]", None),
        (
            "a.rs",
            "let p = dir.join(\"ah-extra.json\");",
            Some(Kind::ManifestReader),
        ),
        ("a.rs", "/// the retired `ah-extra.json` envelope", None),
        ("a.rs", "pub struct ExtraManifest {", Some(Kind::PublicType)),
        ("a.rs", "struct ExtraLocal {", None),
        ("a.rs", "pub struct Extraordinary {", None),
        (
            "a.ts",
            "export interface ExtraSku {",
            Some(Kind::PublicType),
        ),
        ("a.ts", "export type ExtensionSku = {", None),
        ("a.ts", "return this.request('/extras');", Some(Kind::Route)),
        (
            "a.ts",
            "fetch(`${apiBaseUrl()}/marketplace/extras`)",
            Some(Kind::Route),
        ),
        (
            "a.ts",
            "fetch(`${apiBaseUrl()}/marketplace/extensions`)",
            None,
        ),
        ("a.ts", "`/orgs/${org}/extras/${sku}/checkout`", None),
        ("a.ts", "// GET /api/v1/extras was renamed", None),
        (
            "specs/A.md",
            "- `GET /api/v1/extras` lists them",
            Some(Kind::Route),
        ),
        ("specs/A.md", "- `GET /api/v1/extensions` lists them", None),
    ];
    for (path, line, want) in cases {
        let got: Vec<Kind> = scan(path, line).iter().map(|f| f.kind).collect();
        assert_eq!(
            got,
            want.iter().copied().collect::<Vec<_>>(),
            "{path}: {line}"
        );
    }
}

/// Negative control: history in milestones and dated spec notes is not reported.
#[test]
fn history_notes_are_not_reported() {
    let milestone = "- [x] =/api/v1/extras= is =/api/v1/extensions=\n.route(\"/api/v1/extras\")\n";
    assert!(
        scan(
            "milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org",
            milestone
        )
        .is_empty()
    );
    assert!(scan("issues/2026-11-28-x.org", milestone).is_empty());
    let spec = "*2026-11-27:* `GET /api/v1/extras` was renamed `GET /api/v1/extensions`.\n";
    assert!(scan("specs/REST-Service/API.md", spec).is_empty());
    // The same line without its date is reported: the exemption is the date.
    let undated = "`GET /api/v1/extras` was renamed `GET /api/v1/extensions`.\n";
    assert_eq!(scan("specs/REST-Service/API.md", undated).len(), 1);
}
