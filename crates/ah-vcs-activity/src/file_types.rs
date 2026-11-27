// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `file_type` label: a closed set mapped from a changed file's path by
//! a versioned table (`specs/VCS-Activity-Metrics.md` § "File types" and
//! § "Generated, vendored and lock files").
//!
//! The match order is: the three reserved classes (`vendored`, `generated`,
//! `lockfile`), then an exact file name, then the lowercased last extension,
//! else `other`. A change to any table here changes what a commit is counted
//! as, so it bumps [`FILE_TYPE_MAP_VERSION`], which recounts every cached
//! commit.

/// The version of the map, exported as
/// `ah_vcs_activity_info{file_type_map="1"}` and recorded with every cached
/// commit.
pub const FILE_TYPE_MAP_VERSION: i64 = 1;

/// Every `file_type` value, in the spec's table order (57 values).
pub const FILE_TYPES: [&str; 57] = [
    "rust",
    "c",
    "cpp",
    "csharp",
    "go",
    "java",
    "kotlin",
    "scala",
    "swift",
    "objective_c",
    "python",
    "ruby",
    "php",
    "javascript",
    "typescript",
    "nim",
    "zig",
    "haskell",
    "ocaml",
    "elixir",
    "erlang",
    "lua",
    "dart",
    "r",
    "julia",
    "solidity",
    "shell",
    "powershell",
    "sql",
    "nix",
    "html",
    "css",
    "vue",
    "svelte",
    "json",
    "yaml",
    "toml",
    "xml",
    "ini",
    "protobuf",
    "graphql",
    "terraform",
    "csv",
    "build",
    "dockerfile",
    "markdown",
    "org",
    "rst",
    "asciidoc",
    "tex",
    "text",
    "notebook",
    "svg",
    VENDORED,
    GENERATED,
    LOCKFILE,
    OTHER,
];

/// The class of vendored and third-party trees.
pub const VENDORED: &str = "vendored";
/// The class of generated files.
pub const GENERATED: &str = "generated";
/// The class of dependency lock files.
pub const LOCKFILE: &str = "lockfile";
/// Everything the map does not name.
pub const OTHER: &str = "other";

/// Directory components that make a path vendored: the badges' vendored
/// list (`ah_badge_attribution::paths::VENDORED_EXCLUDE_PATHSPECS`,
/// `specs/Public-Telemetry-Badges.md` §1, `SessionRepoInventorySample`).
pub const VENDORED_COMPONENTS: [&str; 5] = [
    "vendor",
    "third_party",
    "third-party",
    "node_modules",
    ".yarn",
];

/// File-name endings that make a file generated (compared lowercased).
pub const GENERATED_SUFFIXES: [&str; 5] = [".min.js", ".min.css", ".pb.go", "_pb2.py", ".g.dart"];

/// Dependency lock files, by exact name.
pub const LOCKFILE_NAMES: [&str; 15] = [
    "Cargo.lock",
    "package-lock.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lockb",
    "flake.lock",
    "poetry.lock",
    "uv.lock",
    "Pipfile.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
    "mix.lock",
    "pubspec.lock",
    "Podfile.lock",
];

/// File types by exact file name. Exact names win over extensions
/// (`build.gradle.kts` is `build`, not `kotlin`). Names are compared without
/// regard to ASCII case, so `Justfile` and `makefile`, which their tools
/// accept, are `build` like `justfile` and `Makefile`.
const EXACT_NAMES: [(&str, &str); 13] = [
    ("Makefile", "build"),
    ("GNUmakefile", "build"),
    ("CMakeLists.txt", "build"),
    ("justfile", "build"),
    ("BUILD", "build"),
    ("BUILD.bazel", "build"),
    ("WORKSPACE", "build"),
    ("meson.build", "build"),
    ("build.gradle", "build"),
    ("build.gradle.kts", "build"),
    ("repro.nim", "build"),
    ("Dockerfile", "dockerfile"),
    ("Containerfile", "dockerfile"),
];

/// File types by lowercased last extension.
const EXTENSIONS: [(&str, &str); 102] = [
    ("rs", "rust"),
    ("c", "c"),
    ("h", "c"),
    ("cc", "cpp"),
    ("cpp", "cpp"),
    ("cxx", "cpp"),
    ("hh", "cpp"),
    ("hpp", "cpp"),
    ("hxx", "cpp"),
    ("ipp", "cpp"),
    ("cs", "csharp"),
    ("go", "go"),
    ("java", "java"),
    ("kt", "kotlin"),
    ("kts", "kotlin"),
    ("scala", "scala"),
    ("sc", "scala"),
    ("swift", "swift"),
    ("m", "objective_c"),
    ("mm", "objective_c"),
    ("py", "python"),
    ("pyi", "python"),
    ("rb", "ruby"),
    ("php", "php"),
    ("js", "javascript"),
    ("mjs", "javascript"),
    ("cjs", "javascript"),
    ("jsx", "javascript"),
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("mts", "typescript"),
    ("cts", "typescript"),
    ("nim", "nim"),
    ("nims", "nim"),
    ("nimble", "nim"),
    ("zig", "zig"),
    ("hs", "haskell"),
    ("ml", "ocaml"),
    ("mli", "ocaml"),
    ("ex", "elixir"),
    ("exs", "elixir"),
    ("erl", "erlang"),
    ("hrl", "erlang"),
    ("lua", "lua"),
    ("dart", "dart"),
    ("r", "r"),
    ("jl", "julia"),
    ("sol", "solidity"),
    ("sh", "shell"),
    ("bash", "shell"),
    ("zsh", "shell"),
    ("fish", "shell"),
    ("ps1", "powershell"),
    ("psm1", "powershell"),
    ("sql", "sql"),
    ("nix", "nix"),
    ("html", "html"),
    ("htm", "html"),
    ("css", "css"),
    ("scss", "css"),
    ("sass", "css"),
    ("less", "css"),
    ("vue", "vue"),
    ("svelte", "svelte"),
    ("json", "json"),
    ("jsonc", "json"),
    ("json5", "json"),
    ("yml", "yaml"),
    ("yaml", "yaml"),
    ("toml", "toml"),
    ("xml", "xml"),
    ("xsd", "xml"),
    ("xsl", "xml"),
    ("plist", "xml"),
    ("ini", "ini"),
    ("cfg", "ini"),
    ("conf", "ini"),
    ("properties", "ini"),
    ("env", "ini"),
    ("proto", "protobuf"),
    ("graphql", "graphql"),
    ("gql", "graphql"),
    ("tf", "terraform"),
    ("tfvars", "terraform"),
    ("hcl", "terraform"),
    ("csv", "csv"),
    ("tsv", "csv"),
    ("mk", "build"),
    ("cmake", "build"),
    ("bzl", "build"),
    ("dockerfile", "dockerfile"),
    ("md", "markdown"),
    ("markdown", "markdown"),
    ("mdx", "markdown"),
    ("org", "org"),
    ("rst", "rst"),
    ("adoc", "asciidoc"),
    ("asciidoc", "asciidoc"),
    ("tex", "tex"),
    ("txt", "text"),
    ("ipynb", "notebook"),
    ("svg", "svg"),
];

/// What the repository's own attributes say of a path at a commit
/// (`git check-attr --source=<commit> linguist-generated linguist-vendored`,
/// <https://github.com/github-linguist/linguist/blob/main/docs/overrides.md>).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PathAttributes {
    /// `linguist-generated` is set.
    pub generated: bool,
    /// `linguist-vendored` is set.
    pub vendored: bool,
}

/// The `file_type` of `path` (a repository path with `/` separators),
/// given its attributes.
pub fn file_type(path: &str, attributes: PathAttributes) -> &'static str {
    let mut components: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let name = components.pop().unwrap_or_default();
    if attributes.vendored || components.iter().any(|part| VENDORED_COMPONENTS.contains(part)) {
        return VENDORED;
    }
    let lowered = name.to_ascii_lowercase();
    if attributes.generated || GENERATED_SUFFIXES.iter().any(|suffix| lowered.ends_with(suffix)) {
        return GENERATED;
    }
    if LOCKFILE_NAMES.contains(&name) {
        return LOCKFILE;
    }
    if let Some((_, kind)) = EXACT_NAMES.iter().find(|(exact, _)| exact.eq_ignore_ascii_case(name))
    {
        return kind;
    }
    if let Some((_, extension)) = lowered.rsplit_once('.') {
        if let Some((_, kind)) = EXTENSIONS.iter().find(|(known, _)| *known == extension) {
            return kind;
        }
    }
    OTHER
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: PathAttributes = PathAttributes {
        generated: false,
        vendored: false,
    };

    #[test]
    fn the_map_names_only_the_closed_set() {
        let mut seen = std::collections::BTreeSet::new();
        for value in FILE_TYPES {
            assert!(seen.insert(value), "{value} twice");
        }
        for (_, kind) in EXACT_NAMES.iter().chain(EXTENSIONS.iter()) {
            assert!(FILE_TYPES.contains(kind), "{kind} is not a file type");
        }
    }

    #[test]
    fn classes_then_names_then_extensions() {
        for (path, want) in [
            ("src/lib.rs", "rust"),
            ("README.md", "markdown"),
            ("vendor/github.com/x/y.go", VENDORED),
            ("web/node_modules/a/index.js", VENDORED),
            ("Cargo.lock", LOCKFILE),
            ("sub/Cargo.lock", LOCKFILE),
            ("dist/app.min.js", GENERATED),
            ("api/v1/x.pb.go", GENERATED),
            ("build.gradle.kts", "build"),
            ("Justfile", "build"),
            ("Makefile", "build"),
            ("app/Dockerfile", "dockerfile"),
            ("analysis.R", "r"),
            (".env", "ini"),
            ("notes", OTHER),
            ("image.png", OTHER),
            ("CMakeLists.txt", "build"),
            ("docs/notes.txt", "text"),
            ("vendor", OTHER),
        ] {
            assert_eq!(file_type(path, NONE), want, "{path}");
        }
        let generated = PathAttributes {
            generated: true,
            vendored: false,
        };
        assert_eq!(file_type("src/schema.rs", generated), GENERATED);
        let vendored = PathAttributes {
            generated: true,
            vendored: true,
        };
        assert_eq!(file_type("src/schema.rs", vendored), VENDORED);
    }
}
