// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Audit SEC-720: every child the daemon spawns carries the `pre_exec` hook
//! that marks the descriptors it would inherit above stdio close-on-exec.
//!
//! The hook is installed in one place, `daemon_std_command` in
//! `src/supervisor_process.rs` (`daemon_command` is its tokio form). This
//! source scan fails when any file under `src/` starts a process another
//! way, so a new helper spawn cannot bypass the hook. A justified exception
//! must be named in [`ALLOWED`]. The scan rejects:
//!
//! - a process command constructed with `Command::new` or `Command::from`,
//!   whether called or named as a function (`.map(Command::new)`), and a
//!   qualified path to `Command` (`<Command>::new`, after any expression or
//!   keyword: `return <Command>::new(…)`);
//! - a second name for `Command`, which would hide a later `X::new` from the
//!   scan: an import alias (`Command as X`) or a type alias
//!   (`type X = Command`);
//! - a function that forks or starts a process without a `Command`: those
//!   of [`SPAWN_FUNCTIONS`] wherever they are called, named or imported,
//!   those of [`SYSTEM_SPAWN_FUNCTIONS`] as members of `libc` or `nix`, and
//!   a glob or renamed import whose path names `libc` or `nix` anywhere
//!   (`use libc::*`, `use {libc as sys}`, `use crate::libc as sys`), which
//!   would let a bare `system(…)` or a `sys::system(…)` reach `libc`'s;
//! - a foreign declaration of one of those functions
//!   (`extern "C" { fn system(…); }`), and a foreign function renamed with
//!   `#[link_name]`, which could bind any of them under another name.
//!
//! The scan reads each file as Rust tokens (`proc-macro2`), not as text:
//! comments and literals are not code, a construction split over lines is
//! still one construction, and `FuseCommand::new` is not `Command::new`.
//! [`contain_fd_the_scan_rejects_every_spelling_of_a_spawn`] runs it over a
//! fixture of each rejected spelling, and
//! [`contain_fd_the_scan_passes_code_that_starts_no_process`] over code that
//! resembles one and starts no process.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};

/// The only allowed constructions (file under `src/`, trimmed line): the
/// helper itself. Each must occur exactly once.
const ALLOWED: &[(&str, &str)] = &[
    (
        "supervisor_process.rs",
        "let mut command = std::process::Command::new(program);",
    ),
    (
        "supervisor_process.rs",
        "Command::from(daemon_std_command(program))",
    ),
];

/// Functions that fork or start a process without a `Command`, under
/// names nothing else uses. Each is rejected wherever it is called
/// (`fork()`), named in a path (`libc::fork`, `.map(libc::popen)`), renamed
/// (`fork as f`) or imported (`use nix::unistd::{fork, ForkResult}`). A
/// method or field of the same name (`x.fork()`) and a binding
/// (`let fork = …`) are not rejected.
const SPAWN_FUNCTIONS: &[&str] = &[
    "fork",
    "vfork",
    "forkpty",
    "posix_spawn",
    "posix_spawnp",
    "popen",
    // The raw system calls behind a fork: `libc::syscall(libc::SYS_clone3, …)`.
    "SYS_fork",
    "SYS_vfork",
    "SYS_clone",
    "SYS_clone3",
];

/// Functions that start a process or fork under names too common to reject
/// on their own (`InstallLayout::system()`, `Arc::clone`, a `daemon`
/// binding): rejected as a member of one of [`SYSTEM_MODULES`]
/// (`libc::system`, `nix::sched::clone`, `nix::unistd::daemon`), in an
/// import that names one of [`SYSTEM_CRATES`], and in a foreign declaration.
/// A bare call or another path can reach `libc`'s only through such an
/// import or declaration, or through a glob or renamed import that names
/// those crates, which the scan rejects too.
const SYSTEM_SPAWN_FUNCTIONS: &[&str] = &["system", "clone", "clone3", "daemon"];

/// The modules a [`SYSTEM_SPAWN_FUNCTIONS`] name is rejected in.
const SYSTEM_MODULES: &[&str] = &["libc", "unistd", "sched"];

/// The crates whose name, anywhere in an import's path, makes the import
/// of a [`SYSTEM_SPAWN_FUNCTIONS`] name, a glob import and a renamed import
/// rejected.
const SYSTEM_CRATES: &[&str] = &["libc", "nix"];

/// Rust's keywords, but for those that begin a path (`crate`, `self`,
/// `Self`, `super`): a `<` after one opens a qualified path
/// (`return <Command>::new(…)`), not a list of generic arguments.
const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "dyn", "else", "enum", "extern", "false",
    "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "static", "struct", "trait", "true", "type", "unsafe", "use", "where",
    "while", "abstract", "become", "box", "do", "final", "macro", "override", "priv", "try",
    "typeof", "unsized", "virtual", "yield",
];

/// Spellings that start a process without the hooked helper, one fixture
/// each: the scan must reject every one, even in the file that holds the
/// allowed constructions.
const REJECTED: &[(&str, &str)] = &[
    (
        "std constructor called",
        "fn f() { let _ = std::process::Command::new(\"git\"); }",
    ),
    (
        "tokio constructor called",
        "fn f() { let _ = tokio::process::Command::new(\"git\"); }",
    ),
    (
        "constructor named as a function",
        "fn f(names: &[&str]) {\n    let _: Vec<_> = names.iter().map(std::process::Command::new).collect();\n}",
    ),
    (
        "imported constructor named as a function",
        "use std::process::Command;\nfn f(names: &[&str]) {\n    let _: Vec<_> = names.iter().map(Command::new).collect();\n}",
    ),
    (
        "constructor split over lines",
        "fn f() {\n    let _ = std::process::Command\n        ::new(\"git\");\n}",
    ),
    (
        "conversion named as a function",
        "fn f(c: Vec<std::process::Command>) {\n    let _: Vec<tokio::process::Command> = c.into_iter().map(tokio::process::Command::from).collect();\n}",
    ),
    (
        "qualified path",
        "fn f() { let _ = <std::process::Command>::new(\"git\"); }",
    ),
    (
        "qualified path after return",
        "fn f() -> std::process::Command { return <std::process::Command>::new(\"git\"); }",
    ),
    (
        "qualified path after if",
        "fn f() { if <std::process::Command>::new(\"git\").spawn().is_ok() {} }",
    ),
    (
        "import alias",
        "use std::process::Command as Spawner;\nfn f() { let _ = Spawner::new(\"git\"); }",
    ),
    (
        "import alias in a group",
        "use std::process::{\n    Command as Spawner,\n    Stdio,\n};",
    ),
    (
        "type alias",
        "type Spawner = std::process::Command;\nfn f() { let _ = Spawner::new(\"git\"); }",
    ),
    (
        "type alias split over lines",
        "pub(crate) type Spawner =\n    tokio::process::Command;",
    ),
    (
        "libc fork",
        "fn f() { let _pid = unsafe { libc::fork() }; }",
    ),
    (
        "nix fork",
        "fn f() { let _ = unsafe { nix::unistd::fork() }; }",
    ),
    (
        "imported fork",
        "use nix::unistd::{ForkResult, fork};\nfn f() { let _ = unsafe { fork() }; }",
    ),
    ("renamed fork", "use nix::unistd::{fork as split};"),
    ("vfork", "fn f() { let _ = unsafe { libc::vfork() }; }"),
    (
        "forkpty",
        "fn f() { let _ = unsafe { nix::pty::forkpty(None, None) }; }",
    ),
    (
        "posix_spawn",
        "fn f() { unsafe { libc::posix_spawn(pid, path, actions, attrs, argv, envp) }; }",
    ),
    (
        "posix_spawnp",
        "fn f() { unsafe { libc::posix_spawnp(pid, file, actions, attrs, argv, envp) }; }",
    ),
    (
        "system",
        "fn f() { unsafe { libc::system(c\"id\".as_ptr()) }; }",
    ),
    (
        "system named as a function",
        "fn f() -> unsafe extern \"C\" fn(*const libc::c_char) -> libc::c_int { libc::system }",
    ),
    (
        "imported system",
        "use libc::{c_int, system};\nfn f() { unsafe { system(c\"id\".as_ptr()) }; }",
    ),
    (
        "glob import from libc",
        "use libc::*;\nfn f() { unsafe { system(c\"id\".as_ptr()) }; }",
    ),
    ("glob import from a nix module", "use nix::unistd::*;"),
    (
        "renamed libc",
        "use libc as sys;\nfn f() { unsafe { sys::system(c\"id\".as_ptr()) }; }",
    ),
    (
        "renamed import through a crate-local path to libc",
        "use crate::libc as sys;\nfn f() { unsafe { sys::system(c\"id\".as_ptr()) }; }",
    ),
    (
        "brace-rooted glob import from libc",
        "use {libc::*};\nfn f() { unsafe { system(c\"id\".as_ptr()) }; }",
    ),
    ("brace-rooted renamed import of libc", "use {libc as sys};"),
    (
        "brace-rooted glob import from nix, from the global path",
        "use ::{nix::unistd::*};",
    ),
    (
        "foreign declaration of system",
        "unsafe extern \"C\" {\n    fn system(command: *const libc::c_char) -> libc::c_int;\n}\nfn f() { unsafe { system(c\"id\".as_ptr()) }; }",
    ),
    (
        "foreign declaration of fork",
        "extern \"C\" {\n    pub fn fork() -> i32;\n}",
    ),
    (
        "foreign function renamed with link_name",
        "extern \"C\" {\n    #[link_name = \"system\"]\n    fn run(command: *const libc::c_char) -> libc::c_int;\n}",
    ),
    (
        "renamed nix module",
        "use nix::unistd::{self as process};\nfn f() { let _ = process::daemon(false, false); }",
    ),
    ("renamed extern crate", "extern crate libc as sys;"),
    (
        "popen",
        "fn f() { let _ = unsafe { libc::popen(command.as_ptr(), c\"r\".as_ptr()) }; }",
    ),
    (
        "raw clone system call",
        "fn f() { unsafe { libc::syscall(libc::SYS_clone3, args, size) }; }",
    ),
    (
        "libc clone",
        "fn f() { unsafe { libc::clone(child, stack, flags, arg) }; }",
    ),
    ("imported nix clone", "use nix::sched::{CloneFlags, clone};"),
    (
        "daemon",
        "fn f() { let _ = nix::unistd::daemon(false, false); }",
    ),
];

/// Code that resembles a spawn and starts no process: the scan must pass
/// every one.
const ACCEPTED: &[(&str, &str)] = &[
    (
        "the hooked helper",
        "fn f() { let _ = daemon_std_command(\"git\"); let _ = daemon_command(\"git\"); }",
    ),
    (
        "comments",
        "// std::process::Command::new(\"git\")\n/* libc::fork() /* nested */ Command::new */\n/// `type X = Command;` and `libc::system`\nfn f() {}",
    ),
    (
        "literals",
        "fn f() {\n    let _ = (\"Command::new(\", r#\"libc::system(\"x\")\"#, b\"fork()\", c\"popen\");\n    let _ = ('\"', b'\\'', \"Command as X\");\n}",
    ),
    (
        "other types and variants",
        "fn f() {\n    let _ = FuseCommand::new();\n    let _ = Command::Start;\n    let _ = Vec::<std::process::Command>::new();\n}",
    ),
    (
        "signatures and generics",
        "fn f(_: &mut std::process::Command) -> Option<tokio::process::Command> { None }",
    ),
    (
        "imports without a rename",
        "use std::process::{Command, Stdio};\nuse tokio::process::Child;",
    ),
    (
        "methods, fields and bindings with those names",
        "fn f(x: X) {\n    let system = x.system();\n    let _ = x.fork;\n    let _ = Arc::clone(&state);\n    let _ = state.clone();\n    let daemon = root.daemon_dir();\n}",
    ),
    ("a definition with one of those names", "fn system() {}"),
    (
        "associated functions with those names",
        "fn f() { let _ = InstallLayout::system(); let _ = Self::daemon(); let _ = std::sync::Arc::clone(&state); }",
    ),
    (
        "glob imports from other crates",
        "use super::*;\nuse crate::types::*;",
    ),
    (
        "lifetimes and labels",
        "fn f<'fork>(x: &'fork str) { 'system: loop { break 'system; } }",
    ),
    (
        "identifiers containing those names",
        "fn f() { forked(); is_system_wide(); popen_mode(); let _: libc::posix_spawn_file_actions_t; }",
    ),
    (
        "a foreign declaration of another function",
        "#[cfg(target_os = \"macos\")]\nunsafe extern \"C\" {\n    /// A doc comment.\n    fn csops(pid: libc::pid_t, ops: u32) -> libc::c_int;\n}",
    ),
    (
        "a C function defined here, with one of those names",
        "extern \"C\" fn system() {}\nunsafe extern \"C\" fn fork_handler() {}",
    ),
    (
        "a nix module other than the spawning ones",
        "use nix::unistd::{Pid, setsid};\nfn f() { let _ = nix::sys::signal::kill(pid, None); }",
    ),
];

fn log_path(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the crate's manifest directory has a repository root")
        .join("target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&dir).expect("create test log directory");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn rust_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| entry.expect("read directory entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// One token of a file, flattened out of the token tree: an identifier
/// (keywords included, without a raw identifier's `r#`), a punctuation mark
/// (`::` is one mark; a group's delimiters are marks too) or a literal.
#[derive(Debug)]
enum Token {
    Ident(String),
    Punct(&'static str),
    Literal,
}

/// A token and the 1-based line it starts on.
#[derive(Debug)]
struct Located {
    token: Token,
    line: usize,
}

/// The tokens of `source` in order. Comments are dropped (a doc comment is
/// an attribute whose text is a literal), so is the inside of literals.
fn tokens_of(source: &str) -> Result<Vec<Located>, String> {
    let stream: TokenStream = source.parse().map_err(|error| format!("{error:?}"))?;
    let mut out = Vec::new();
    flatten(stream, &mut out);
    Ok(out)
}

fn flatten(stream: TokenStream, out: &mut Vec<Located>) {
    let mut trees = stream.into_iter().peekable();
    while let Some(tree) = trees.next() {
        let line = tree.span().start().line;
        match tree {
            TokenTree::Ident(ident) => {
                let name = ident.to_string();
                let name = name.strip_prefix("r#").map(str::to_owned).unwrap_or(name);
                out.push(Located {
                    token: Token::Ident(name),
                    line,
                });
            }
            TokenTree::Punct(punct) => {
                let joined_colon = punct.as_char() == ':'
                    && punct.spacing() == Spacing::Joint
                    && matches!(trees.peek(), Some(TokenTree::Punct(next)) if next.as_char() == ':');
                if joined_colon {
                    trees.next();
                    out.push(Located {
                        token: Token::Punct("::"),
                        line,
                    });
                } else {
                    out.push(Located {
                        token: Token::Punct(punct_text(punct.as_char())),
                        line,
                    });
                }
            }
            TokenTree::Literal(_) => out.push(Located {
                token: Token::Literal,
                line,
            }),
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::None => ("", ""),
                };
                if !open.is_empty() {
                    out.push(Located {
                        token: Token::Punct(open),
                        line,
                    });
                }
                flatten(group.stream(), out);
                if !close.is_empty() {
                    let line = group.span_close().start().line;
                    out.push(Located {
                        token: Token::Punct(close),
                        line,
                    });
                }
            }
        }
    }
}

/// The text of a one-character punctuation mark. The rules only compare
/// marks; any mark they do not name is `?`.
fn punct_text(mark: char) -> &'static str {
    match mark {
        ':' => ":",
        '<' => "<",
        '>' => ">",
        '=' => "=",
        ';' => ";",
        '.' => ".",
        '\'' => "'",
        '!' => "!",
        ',' => ",",
        '&' => "&",
        '*' => "*",
        _ => "?",
    }
}

fn ident_at(tokens: &[Located], index: Option<usize>) -> Option<&str> {
    match tokens.get(index?) {
        Some(Located {
            token: Token::Ident(name),
            ..
        }) => Some(name),
        _ => None,
    }
}

fn punct_at(tokens: &[Located], index: Option<usize>, mark: &str) -> bool {
    matches!(index.and_then(|index| tokens.get(index)), Some(Located { token: Token::Punct(text), .. }) if *text == mark)
}

/// Whether the `Command` at `index`, followed by `>` and `::`, ends a
/// qualified path (`<Command>::new`, `<std::process::Command>::new`,
/// `return <Command>::new`) rather than a list of generic arguments
/// (`Vec::<Command>::new`, whose `<` follows a name other than a keyword, or
/// `::`).
fn closes_qualified_path(tokens: &[Located], index: usize) -> bool {
    let mut start = index;
    while start >= 2
        && punct_at(tokens, Some(start - 1), "::")
        && ident_at(tokens, Some(start - 2)).is_some()
    {
        start -= 2;
    }
    if start >= 1 && punct_at(tokens, Some(start - 1), "::") {
        start -= 1;
    }
    if start == 0 || !punct_at(tokens, Some(start - 1), "<") {
        return false;
    }
    let before = start.checked_sub(2);
    match ident_at(tokens, before) {
        Some(name) => KEYWORDS.contains(&name),
        None => !punct_at(tokens, before, "::"),
    }
}

/// Whether the `{` at `index` opens an `extern` block (`extern "C" {`,
/// `unsafe extern {`), whose `fn` items declare foreign functions.
fn opens_extern_block(tokens: &[Located], index: usize) -> bool {
    let abi = index
        .checked_sub(1)
        .filter(|before| matches!(tokens[*before].token, Token::Literal));
    let keyword = match abi {
        Some(abi) => abi.checked_sub(1),
        None => index.checked_sub(1),
    };
    ident_at(tokens, keyword) == Some("extern")
}

/// Whether the `use` or `extern crate` item whose path starts after `index`
/// names one of [`SYSTEM_CRATES`] anywhere (`use libc::…`, `use {libc::*}`,
/// `use crate::libc as sys`), read up to its `;`.
fn names_system_crate(tokens: &[Located], index: usize) -> bool {
    tokens[index + 1..]
        .iter()
        .take_while(|later| !matches!(later.token, Token::Punct(";")))
        .any(|later| {
            matches!(&later.token, Token::Ident(name) if SYSTEM_CRATES.contains(&name.as_str()))
        })
}

/// Every place in `source` that starts a process without the hooked
/// helper: its line and the spelling. Empty when there is none.
fn spawn_sites(source: &str) -> Result<Vec<(usize, String)>, String> {
    let tokens = tokens_of(source)?;
    let mut sites = Vec::new();
    // While a `use` or `extern crate` item is read, until its `;`: whether
    // its path names a system crate.
    let mut import: Option<bool> = None;
    // One entry per open `{`: whether it opens an `extern` block.
    let mut braces: Vec<bool> = Vec::new();
    for (index, located) in tokens.iter().enumerate() {
        let Token::Ident(name) = &located.token else {
            if punct_at(&tokens, Some(index), ";") {
                import = None;
            } else if punct_at(&tokens, Some(index), "{") {
                braces.push(opens_extern_block(&tokens, index));
            } else if punct_at(&tokens, Some(index), "}") {
                braces.pop();
            } else if punct_at(&tokens, Some(index), "*") && import == Some(true) {
                sites.push((located.line, "glob import naming a system crate".to_owned()));
            }
            continue;
        };
        let before = index.checked_sub(1);
        let after = Some(index + 1);
        let next_ident = ident_at(&tokens, after);
        let line = located.line;

        // `use<'a>` is precise capturing in a signature, not an import.
        if (name == "use" && !punct_at(&tokens, after, "<"))
            || (name == "crate" && ident_at(&tokens, before) == Some("extern"))
        {
            import = Some(names_system_crate(&tokens, index));
            continue;
        }
        let from_system_crate = import == Some(true);
        if name == "as" && from_system_crate {
            sites.push((line, "renamed import naming a system crate".to_owned()));
            continue;
        }
        if braces.last() == Some(&true) {
            // An item of an `extern` block: a foreign declaration.
            if name == "link_name" {
                sites.push((line, "#[link_name] on a foreign function".to_owned()));
                continue;
            }
            let spawning = |declared: &&str| {
                SPAWN_FUNCTIONS.contains(declared) || SYSTEM_SPAWN_FUNCTIONS.contains(declared)
            };
            if let Some(declared) = next_ident.filter(spawning).filter(|_| name == "fn") {
                sites.push((line, format!("foreign declaration of {declared}")));
                continue;
            }
        }
        let member = punct_at(&tokens, before, "::");
        let method = punct_at(&tokens, before, ".")
            || punct_at(&tokens, before, "'")
            || ident_at(&tokens, before) == Some("fn");

        if name == "Command" {
            match next_ident {
                Some("as") => {
                    sites.push((line, "Command as (a second name for Command)".to_owned()))
                }
                _ if punct_at(&tokens, after, "::") => {
                    if let Some(constructor @ ("new" | "from")) = ident_at(&tokens, Some(index + 2))
                    {
                        sites.push((line, format!("Command::{constructor}")));
                    }
                }
                _ if punct_at(&tokens, after, ">")
                    && punct_at(&tokens, Some(index + 2), "::")
                    && closes_qualified_path(&tokens, index) =>
                {
                    sites.push((line, "<Command>:: (a qualified path)".to_owned()));
                }
                _ => {}
            }
        } else if name == "type" && next_ident.is_some() && !method {
            // `type X = …;`: a type alias whose right side names Command.
            let mut equals = false;
            for later in &tokens[index + 2..] {
                match &later.token {
                    Token::Punct(";") => break,
                    Token::Punct("=") => equals = true,
                    Token::Ident(aliased) if equals && aliased == "Command" => {
                        sites.push((later.line, "type alias of Command".to_owned()));
                        break;
                    }
                    _ => {}
                }
            }
        } else if SPAWN_FUNCTIONS.contains(&name.as_str()) && !method {
            let called = punct_at(&tokens, after, "(");
            if member || called || next_ident == Some("as") || import.is_some() {
                sites.push((line, name.clone()));
            }
        } else if SYSTEM_SPAWN_FUNCTIONS.contains(&name.as_str()) && !punct_at(&tokens, before, ".")
        {
            let module = if member {
                ident_at(&tokens, index.checked_sub(2))
            } else {
                None
            };
            match module {
                Some(module) if SYSTEM_MODULES.contains(&module) => {
                    sites.push((line, format!("{module}::{name}")));
                }
                _ if from_system_crate => sites.push((line, format!("{name} (imported)"))),
                _ => {}
            }
        }
    }
    Ok(sites)
}

/// The spawn sites of one file (`relative` to `src/`) that [`ALLOWED`] does
/// not name, as `src/<file>:<line>: <line text> (<spellings>)`; each allowed
/// line found is counted in `allowed_hits`.
fn violations_in(relative: &str, text: &str, allowed_hits: &mut [usize]) -> Vec<String> {
    let sites =
        spawn_sites(text).unwrap_or_else(|error| panic!("tokenize src/{relative}: {error}"));
    let mut by_line: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for (line, spelling) in sites {
        by_line.entry(line).or_default().push(spelling);
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut violations = Vec::new();
    for (line, spellings) in by_line {
        let trimmed = lines.get(line - 1).map_or("", |text| text.trim());
        match ALLOWED
            .iter()
            .position(|(file, allowed)| *file == relative && *allowed == trimmed)
        {
            Some(allowed) => allowed_hits[allowed] += 1,
            None => violations.push(format!(
                "src/{relative}:{line}: {trimmed} ({})",
                spellings.join(", ")
            )),
        }
    }
    violations
}

#[test]
fn contain_fd_every_daemon_child_is_created_through_the_hooked_helper() {
    let log = log_path("contain-fd-every-daemon-child-is-created-through-the-hooked-helper");
    let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    rust_sources(&src, &mut files);

    let mut violations = Vec::new();
    let mut allowed_hits = vec![0_usize; ALLOWED.len()];
    let mut helper_body = None;
    for file in &files {
        let relative = file
            .strip_prefix(&src)
            .expect("source under src/")
            .to_string_lossy()
            .replace('\\', "/");
        let text = std::fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        if relative == "supervisor_process.rs" {
            helper_body = text
                .split_once("fn daemon_std_command")
                .and_then(|(_, rest)| rest.split_once("\n}\n").map(|(body, _)| body.to_string()));
        }
        violations.extend(violations_in(&relative, &text, &mut allowed_hits));
    }

    let diagnostics = format!(
        "files={}\nviolations={violations:#?}\nallowed_hits={allowed_hits:?}\nhelper_body={helper_body:?}\n",
        files.len()
    );
    std::fs::write(&log, diagnostics).expect("write scan diagnostics");
    let context = format!("log={}", log.display());

    assert!(
        violations.is_empty(),
        "spawn sites that bypass daemon_std_command/daemon_command (and so the SEC-720 \
         descriptor hook):\n{}\n{context}",
        violations.join("\n")
    );
    assert!(
        allowed_hits.iter().all(|hits| *hits == 1),
        "each allowed construction must occur exactly once; hits={allowed_hits:?}; {context}"
    );
    let helper_body = helper_body.expect("daemon_std_command is defined in supervisor_process.rs");
    assert!(
        helper_body.contains(".pre_exec(") && helper_body.contains("mark_inherited_fds_cloexec("),
        "daemon_std_command no longer installs the descriptor hook; {context}"
    );
}

/// Every fixture of [`REJECTED`] fails the scan, read as the file that
/// holds the allowed constructions: an allowlisted file is no hiding place.
#[test]
fn contain_fd_the_scan_rejects_every_spelling_of_a_spawn() {
    let log = log_path("contain-fd-the-scan-rejects-every-spelling-of-a-spawn");
    let mut report = String::new();
    let mut passed = Vec::new();
    for (name, fixture) in REJECTED {
        let mut allowed_hits = vec![0_usize; ALLOWED.len()];
        let violations = violations_in("supervisor_process.rs", fixture, &mut allowed_hits);
        writeln!(report, "{name}: {violations:#?}").expect("write to a string");
        if violations.is_empty() {
            passed.push(*name);
        }
    }
    std::fs::write(&log, &report).expect("write scan diagnostics");
    assert!(
        passed.is_empty(),
        "the scan let these spawn spellings through: {passed:?}; log={}",
        log.display()
    );
}

/// Every fixture of [`ACCEPTED`] passes the scan.
#[test]
fn contain_fd_the_scan_passes_code_that_starts_no_process() {
    let log = log_path("contain-fd-the-scan-passes-code-that-starts-no-process");
    let mut report = String::new();
    let mut rejected = Vec::new();
    for (name, fixture) in ACCEPTED {
        let sites = spawn_sites(fixture).unwrap_or_else(|error| panic!("tokenize {name}: {error}"));
        writeln!(report, "{name}: {sites:?}").expect("write to a string");
        if !sites.is_empty() {
            rejected.push((*name, sites));
        }
    }
    std::fs::write(&log, &report).expect("write scan diagnostics");
    assert!(
        rejected.is_empty(),
        "the scan rejected code that starts no process: {rejected:?}; log={}",
        log.display()
    );
}
