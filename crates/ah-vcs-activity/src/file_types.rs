// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `file_type` label: a closed set mapped from a changed file's path by
//! a versioned table (`specs/VCS-Activity-Metrics.md` § "File types" and
//! § "Generated, vendored and lock files").
//!
//! The match order is: the three reserved classes (`vendored`, `generated`,
//! `lockfile`), then the `documentation` class, then an exact file name, then
//! the lowercased last extension, else `other`. A change to any table here
//! changes what a commit is counted as, so it bumps
//! [`FILE_TYPE_MAP_VERSION`], which recounts every cached commit.

/// The version of the map, exported as
/// `ah_vcs_activity_info{file_type_map="2"}` and recorded with every cached
/// commit. Version 2 (VAM-M6, Q2) added `*.snap` and `*.designer.cs` to the
/// generated names and the `documentation` class.
pub const FILE_TYPE_MAP_VERSION: i64 = 2;

/// Every `file_type` value, in the spec's table order (58 values).
pub const FILE_TYPES: [&str; 58] = [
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
    DOCUMENTATION,
    OTHER,
];

/// The class of vendored and third-party trees.
pub const VENDORED: &str = "vendored";
/// The class of generated files.
pub const GENERATED: &str = "generated";
/// The class of dependency lock files.
pub const LOCKFILE: &str = "lockfile";
/// The class of paths the repository marks `linguist-documentation`.
pub const DOCUMENTATION: &str = "documentation";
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
/// `.snap` is a test-snapshot file, which the test runner writes (Jest's
/// `__snapshots__/*.snap`); `.designer.cs` is the code the Visual Studio
/// designers write (`Form1.Designer.cs`, `Resources.Designer.cs`).
pub const GENERATED_SUFFIXES: [&str; 7] = [
    ".min.js",
    ".min.css",
    ".pb.go",
    "_pb2.py",
    ".g.dart",
    ".snap",
    ".designer.cs",
];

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

/// The attributes [`PathAttributes`] reads, in the order `check-attr` is
/// asked for them (and prints them, per path).
pub const LINGUIST_ATTRIBUTES: [&str; 3] = [
    "linguist-generated",
    "linguist-vendored",
    "linguist-documentation",
];

/// What the repository's own attributes say of a path at a commit
/// (`git check-attr --source=<commit> linguist-generated linguist-vendored
/// linguist-documentation`,
/// <https://github.com/github-linguist/linguist/blob/main/docs/overrides.md>).
/// Each is `true` only when the attribute is set (`set` or `true`); unset,
/// `false` and unspecified are all `false`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PathAttributes {
    /// `linguist-generated` is set.
    pub generated: bool,
    /// `linguist-vendored` is set.
    pub vendored: bool,
    /// `linguist-documentation` is set.
    pub documentation: bool,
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
    // After the three reserved classes: a generated, vendored or lock file
    // the repository also calls documentation stays in its class, so the
    // dashboards' `file_type!~"generated|vendored|lockfile"` keeps excluding
    // exactly what it excluded before. Linguist itself applies the three
    // attributes independently (each only removes a file from the language
    // statistics), so the order is this label's. Only the attribute marks a
    // path documentation: the map has no documentation path rules, so an
    // unset or `false` attribute has nothing to undo.
    if attributes.documentation {
        return DOCUMENTATION;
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
        documentation: false,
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
            ("web/__snapshots__/app.test.js.snap", GENERATED),
            ("src/snapshots/crate__case.snap", GENERATED),
            ("ui/Form1.Designer.cs", GENERATED),
            ("Properties/Resources.designer.cs", GENERATED),
            ("ui/Form1.cs", "csharp"),
            ("snap", OTHER),
        ] {
            assert_eq!(file_type(path, NONE), want, "{path}");
        }
        let generated = PathAttributes {
            generated: true,
            ..NONE
        };
        assert_eq!(file_type("src/schema.rs", generated), GENERATED);
        let vendored = PathAttributes {
            generated: true,
            vendored: true,
            ..NONE
        };
        assert_eq!(file_type("src/schema.rs", vendored), VENDORED);
    }

    #[test]
    fn documentation_comes_after_the_reserved_classes() {
        let documentation = PathAttributes {
            documentation: true,
            ..NONE
        };
        for (path, want) in [
            ("docs/guide.md", DOCUMENTATION),
            ("docs/example.rs", DOCUMENTATION),
            ("docs/Makefile", DOCUMENTATION),
            ("docs/api.min.js", GENERATED),
            ("docs/vendor/upstream.md", VENDORED),
            ("docs/Cargo.lock", LOCKFILE),
        ] {
            assert_eq!(file_type(path, documentation), want, "{path}");
        }
        let both = PathAttributes {
            generated: true,
            documentation: true,
            ..NONE
        };
        assert_eq!(file_type("docs/reference.md", both), GENERATED);
        assert_eq!(file_type("docs/guide.md", NONE), "markdown");
    }
}
