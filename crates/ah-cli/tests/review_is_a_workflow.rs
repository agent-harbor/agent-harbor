// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah review`'s loop body is an ah-lib workflow, and there is no second one in
//! Rust — not as a loop, and not as a side channel the loop drives.
//!
//! M2 of `milestones/2026-09-28-ah-review-as-an-ah-lib-workflow.milestones.org`
//! deleted the Rust loop body (`crates/ah-cli/src/review.rs` was ~21,000 lines,
//! ~11,700 of them production code) and moved the loop to
//! `ah-lib/loops/review-fan-out.ts`. The plan's whole argument is that the
//! duplicate is how the drift happens — the Rust path lost reviewer-branch
//! collection while the TypeScript one kept it, and a security fix was
//! destroyed — so the guard has to catch the duplicate coming back in any
//! shape, not only under its old names.
//!
//! A first cut of the migration moved the SEQUENCING to TypeScript but kept
//! every step in Rust behind a bespoke `ah review step <op>` surface: the
//! review module still prepared workspaces, launched reviewer agents in its
//! own process groups and panes, ran a private recording daemon and gated the
//! reports, and the loop only called it. That is a second orchestration
//! runtime beside the daemon's, and the guard now refuses it too.
//!
//! ## What the guard requires, operationally
//!
//! A review run's reviewers are sessions the DAEMON launches, spawned by the
//! loop through the orchestration SDK (`sdk.spawnSession` with a `workspace`
//! and a `launchSlot`), exactly as `ah implement`'s are. What remains in Rust
//! is argument parsing, the hand-off, the run's record, and the public
//! `merge` / `cleanup` / `cleanup-orphans` / `milestone` commands. So the guard
//! walks this crate's source with `syn` and requires:
//!
//! 1. `ah review` has exactly the subcommands it is known to have. A new one
//!    is how a side channel comes back (`ah review step` was one), so adding
//!    one is a deliberate edit to this file;
//! 2. `ah review changes|codebase` hand off through `dispatch::run`, which runs
//!    the `review` workflow as a daemon-backed task
//!    (`ExecArgs::for_workflow(REVIEW_WORKFLOW, …)` with the operator's launch
//!    envelope, `.with_sub_session_launch(…)`); the daemonless engine
//!    (`ExecArgs::without_daemon`) appears only under `if …dry_run…`, where
//!    nothing is launched;
//! 3. **nothing under `crate::review` launches an agent, prepares a workspace
//!    or opens a pane itself**: no process is spawned other than `git`, an
//!    operator's resolution check, and `ah agent workspace cleanup`; no
//!    argument names an agent or workspace launch (`start`, `step`, `create`,
//!    a pane-opening multiplexer verb); no multiplexer pane or window is
//!    opened; and none of the crate's own launch or workspace-preparation
//!    types (`AgentStartArgs`, `WorkspacePrepareArgs`, …) is used;
//! 4. the two lifecycle phases Rust still owns — the coordinator merge
//!    (`merge_review_branches`) and the teardown
//!    (`cleanup_review_run_resources`) — exist under those names, and no
//!    function but `ah review`'s own subcommand dispatcher reaches both: they
//!    are separate public commands the loop composes, never a sequence in
//!    Rust; and the dispatch path reaches neither.
//!
//! And, because a structural argument about source can be wrong about what
//! runs, the guard also runs the binary, against a private daemon:
//!
//! 5. `ah review codebase` with an ah-lib overlay (named on the command line)
//!    that carries a project loop which records its invocation and returns
//!    without spawning anything must do exactly that and nothing else: the
//!    project loop runs, is handed the invocation and the run plan, and no
//!    agent is launched (the agent binary is a tripwire), no worktree or branch
//!    is created, and no reviewer report, prompt or pane exists. Anything the
//!    Rust side did on its own before or after the hand-off would leave a
//!    trace.
//!
//! `test_a_reviewed_repository_cannot_run_code_through_ah_review` is the other
//! side of making the loop a script: the repository under review is untrusted,
//! so neither its `.ah/ah-lib-overlay` loop nor anything it puts where the
//! engine looks for scripts runs without the operator's say-so.
//!
//! A file-size threshold would have been easier and worthless: the machinery
//! that legitimately remains is large, and a loop body can be small.
//!
//! ## Auditing the guard against another tree
//!
//! `AH_REVIEW_GUARD_SOURCE_ROOT=<path to a crates/ah-cli/src>` points the
//! structural half at another tree (the behavioural half always runs this
//! build's binary). Pointed at the pre-migration tree (`cbbdd1093`'s
//! `crates/ah-cli/src`), it names `review::ReviewInvocation::run` as
//! sequencing the merge and the teardown and the review module as launching
//! agents and preparing workspaces itself; pointed at the `ah review step`
//! tree (`26654a5f3`), it names the `Step` subcommand, the daemonless
//! hand-off, and the launcher spawns in `review::machinery`.

use ah_process_output::ReliableOutput;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use syn::visit::Visit;

#[path = "common/private_daemon.rs"]
mod private_daemon;
use private_daemon::PrivateDaemon;

/// The lifecycle phases Rust still owns, each a separate public command the
/// loop composes (`ah review merge`, `ah review cleanup`), and the primitive
/// that performs it. A function that reaches both is sequencing the run.
const PHASES: &[(&str, &[&str])] = &[
    ("coordinator merge", &["merge_review_branches"]),
    ("teardown", &["cleanup_review_run_resources"]),
];

/// `ah review`'s own subcommand dispatch, a `match` whose arms run one thing
/// apiece. Treated as opaque once its shape has been checked; nothing else is.
const COMMAND_DISPATCHER: (&str, Option<&str>) = ("run", Some("ReviewArgs"));

/// The subcommands `ah review` has. Each is a public command with its own
/// contract in `specs/CLI/review.md`; a new one is a deliberate edit here.
const REVIEW_SUBCOMMANDS: &[&str] = &[
    "Changes",
    "Codebase",
    "Cleanup",
    "CleanupOrphans",
    "Merge",
    "Milestone",
];

/// Arguments that, passed to a process the review module spawns, would mean it
/// launches an agent, prepares a workspace or opens a pane itself.
const LAUNCH_WORDS: &[&str] = &[
    "start",
    "step",
    "create",
    "new-window",
    "split-window",
    "respawn-pane",
    "send-keys",
    "new-session",
];

/// Multiplexer operations that open or drive a pane.
const PANE_METHODS: &[&str] = &[
    "open_window",
    "split_pane",
    "run_command",
    "send_text",
    "start_session",
];

/// The crate's own agent-launch and workspace-preparation surfaces, which the
/// review module must not use: reviewers are sessions the daemon launches.
const LAUNCH_TYPES: &[&str] = &[
    "AgentStartArgs",
    "WorkspacePrepareArgs",
    "WorkspacePrepareOutput",
    "BranchCreateArgs",
    "TaskExecutor",
    "TaskExecutorConfig",
];

/// The processes the review module may spawn: git, the operator's own
/// resolution check (`--resolution-check`), `ah` itself (only for `agent
/// workspace cleanup`, by the argument rule), and the multiplexer's binary
/// (only to close a run's windows, by the same rule).
const SPAWNABLE: &[&str] = &["\"git\"", "check.program", "ah"];

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// A function's identity: its module, the type or trait its `impl` is for,
/// and its name. Enough to tell `ReviewArgs::run` from `step::run` from
/// `dispatch::run`, which a graph keyed by bare names merges into one node.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FnId {
    module: String,
    owner: Option<String>,
    name: String,
}

impl FnId {
    fn display(&self) -> String {
        match &self.owner {
            Some(owner) => format!("{}::{owner}::{}", self.module, self.name),
            None => format!("{}::{}", self.module, self.name),
        }
    }

    fn is(&self, (name, owner): (&str, Option<&str>)) -> bool {
        self.name == name && self.owner.as_deref() == owner
    }
}

/// A call as written: a method call by name, or a path call by its segments.
#[derive(Clone, Debug)]
enum Callee {
    Method(String),
    Path(Vec<String>),
}

/// Every function in a source tree, with what it calls.
#[derive(Default)]
struct CallGraph {
    functions: BTreeMap<FnId, (String, Vec<Callee>, syn::Block)>,
    /// Every function of a given name, so a call resolves without a scan.
    by_name: BTreeMap<String, Vec<FnId>>,
}

/// Collects the calls inside one function body, including closures, async
/// blocks and — best effort — the arguments of macros that take expressions.
#[derive(Default)]
struct CallCollector {
    called: Vec<Callee>,
}

fn segments(path: &syn::Path) -> Vec<String> {
    path.segments.iter().map(|segment| segment.ident.to_string()).collect()
}

impl<'ast> Visit<'ast> for CallCollector {
    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.called.push(Callee::Method(call.method.to_string()));
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        // Covers both `f(…)` (the callee of an `ExprCall` is an `ExprPath`)
        // and a function passed by name, `.map(some_function)`.
        self.called.push(Callee::Path(segments(&path.path)));
        syn::visit::visit_expr_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        // `tokio::select!`, `vec![…]`, `format!(…)`: parse what parses.
        if let Ok(block) = syn::parse2::<BlockContents>(mac.tokens.clone()) {
            for stmt in &block.0 {
                self.visit_stmt(stmt);
            }
        } else if let Ok(exprs) = mac.parse_body_with(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
        ) {
            for expr in &exprs {
                self.visit_expr(expr);
            }
        }
        syn::visit::visit_macro(self, mac);
    }
}

/// A brace-less statement list, for macro bodies.
struct BlockContents(Vec<syn::Stmt>);

impl syn::parse::Parse for BlockContents {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        Ok(Self(syn::Block::parse_within(input)?))
    }
}

/// Walks a file, recording every function and method under its identity.
struct FileWalker<'g> {
    graph: &'g mut CallGraph,
    file: String,
    module: Vec<String>,
    owner: Option<String>,
}

impl FileWalker<'_> {
    fn record(&mut self, name: String, block: &syn::Block) {
        let mut collector = CallCollector::default();
        collector.visit_block(block);
        let id = FnId {
            module: self.module.join("::"),
            owner: self.owner.clone(),
            name,
        };
        self.graph
            .functions
            .entry(id)
            .and_modify(|(_, calls, _)| calls.extend(collector.called.clone()))
            .or_insert_with(|| (self.file.clone(), collector.called, block.clone()));
    }
}

fn type_name(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(path) => path.path.segments.last().map(|segment| segment.ident.to_string()),
        _ => None,
    }
}

impl<'ast> Visit<'ast> for FileWalker<'_> {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.record(item.sig.ident.to_string(), &item.block);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let previous = self.owner.replace(type_name(&item.self_ty).unwrap_or_default());
        syn::visit::visit_item_impl(self, item);
        self.owner = previous;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.record(item.sig.ident.to_string(), &item.block);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        let previous = self.owner.replace(item.ident.to_string());
        syn::visit::visit_item_trait(self, item);
        self.owner = previous;
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        if let Some(block) = &item.default {
            self.record(item.sig.ident.to_string(), block);
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        // Unit tests drive the primitives directly and are not the loop.
        let is_test_module = item.attrs.iter().any(|attr| {
            attr.path().is_ident("cfg")
                && attr.parse_args::<syn::Ident>().is_ok_and(|ident| ident == "test")
        });
        if is_test_module {
            return;
        }
        self.module.push(item.ident.to_string());
        syn::visit::visit_item_mod(self, item);
        self.module.pop();
    }
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The module path a source file defines (`review/mod.rs` → `review`).
fn module_of(relative: &Path) -> Vec<String> {
    let mut parts: Vec<String> = relative
        .with_extension("")
        .components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect();
    if matches!(
        parts.last().map(String::as_str),
        Some("mod" | "lib" | "main")
    ) {
        parts.pop();
    }
    parts
}

/// The call graph of every `.rs` file under `src`.
fn call_graph(src: &Path) -> (CallGraph, Vec<String>) {
    let mut graph = CallGraph::default();
    let mut unparsed = Vec::new();
    let mut files = Vec::new();
    rust_files(src, &mut files);
    files.sort();
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read a source file");
        let relative = file.strip_prefix(src).unwrap_or(&file).to_path_buf();
        match syn::parse_file(&text) {
            Ok(parsed) => FileWalker {
                graph: &mut graph,
                file: relative.display().to_string(),
                module: module_of(&relative),
                owner: None,
            }
            .visit_file(&parsed),
            Err(error) => unparsed.push(format!("{}: {error}", relative.display())),
        }
    }
    for id in graph.functions.keys() {
        graph.by_name.entry(id.name.clone()).or_default().push(id.clone());
    }
    (graph, unparsed)
}

impl CallGraph {
    /// The functions a call as written can reach. Deliberately generous where
    /// the source does not say — a method call reaches every method of that
    /// name — so a loop body cannot hide behind dynamic dispatch; precise where
    /// it does — `dispatch::run` is the `run` in `dispatch`, not every `run`.
    fn resolve(&self, callee: &Callee) -> Vec<FnId> {
        let named = |name: &str, keep: &dyn Fn(&FnId) -> bool| -> Vec<FnId> {
            self.by_name
                .get(name)
                .map(|ids| ids.iter().filter(|id| keep(id)).cloned().collect())
                .unwrap_or_default()
        };
        match callee {
            Callee::Method(name) => named(name, &|id| id.owner.is_some()),
            Callee::Path(segments) => {
                let Some(name) = segments.last() else {
                    return Vec::new();
                };
                let found = match segments.len() {
                    1 => named(name, &|id| id.owner.is_none()),
                    _ => {
                        let qualifier = &segments[segments.len() - 2];
                        if qualifier == "Self" || qualifier == "self" || qualifier == "super" {
                            Vec::new()
                        } else {
                            named(name, &|id| {
                                id.owner.as_deref() == Some(qualifier.as_str())
                                    || (id.owner.is_none()
                                        && id.module.rsplit("::").next()
                                            == Some(qualifier.as_str()))
                            })
                        }
                    }
                };
                if found.is_empty() {
                    named(name, &|_| true)
                } else {
                    found
                }
            }
        }
    }

    /// The phases `id` reaches, with one call chain to each, the dispatchers
    /// treated as opaque.
    fn phases_reached(
        &self,
        id: &FnId,
        memo: &mut BTreeMap<FnId, BTreeMap<&'static str, Vec<String>>>,
        visiting: &mut BTreeSet<FnId>,
    ) -> BTreeMap<&'static str, Vec<String>> {
        if let Some(known) = memo.get(id) {
            return known.clone();
        }
        let mut reached: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
        for (phase, primitives) in PHASES {
            if primitives.contains(&id.name.as_str()) && id.owner.is_none() {
                reached.insert(phase, vec![id.display()]);
            }
        }
        if id.is(COMMAND_DISPATCHER) || !visiting.insert(id.clone()) {
            return reached;
        }
        if let Some((_, callees, _)) = self.functions.get(id) {
            for callee in callees {
                for target in self.resolve(callee) {
                    if &target == id {
                        continue;
                    }
                    for (phase, chain) in self.phases_reached(&target, memo, visiting) {
                        reached.entry(phase).or_insert_with(|| {
                            let mut longer = vec![id.display()];
                            longer.extend(chain);
                            longer
                        });
                    }
                }
            }
        }
        visiting.remove(id);
        memo.insert(id.clone(), reached.clone());
        reached
    }

    fn find(&self, (name, owner): (&str, Option<&str>)) -> Option<(&FnId, &syn::Block)> {
        self.functions
            .iter()
            .find(|(id, _)| id.is((name, owner)))
            .map(|(id, (_, _, block))| (id, block))
    }
}

/// The calls an arm of a dispatcher makes, after unwrapping a block and an
/// `.await`: exactly one, or what is wrong.
fn arm_call(body: &syn::Expr) -> Option<&syn::ExprCall> {
    let mut body = body;
    loop {
        match body {
            syn::Expr::Block(block) => match block.block.stmts.as_slice() {
                [syn::Stmt::Expr(inner, None)] => body = inner,
                _ => return None,
            },
            syn::Expr::Await(awaited) => body = &awaited.base,
            syn::Expr::Call(call) => return Some(call),
            _ => return None,
        }
    }
}

/// Check the command dispatcher's shape: one `match`, every arm a single call.
fn dispatcher_targets(which: &str, block: &syn::Block) -> Result<Vec<Vec<String>>, String> {
    let expr = match block.stmts.as_slice() {
        [syn::Stmt::Expr(expr, None)] => expr,
        _ => return Err(format!("`{which}` must be a single `match` expression")),
    };
    let syn::Expr::Match(matched) = expr else {
        return Err(format!("`{which}` must be a single `match` expression"));
    };
    let mut targets: Vec<Vec<String>> = Vec::new();
    for arm in &matched.arms {
        let Some(call) = arm_call(&arm.body) else {
            return Err(format!("every arm of `{which}` must make exactly one call"));
        };
        let syn::Expr::Path(path) = &*call.func else {
            return Err(format!(
                "an arm of `{which}` calls something that is not a function"
            ));
        };
        targets.push(segments(&path.path));
    }
    Ok(targets)
}

/// Every structural violation of the "no Rust loop body, no side channel" rule
/// in `src`.
fn structural_violations(src: &Path) -> Vec<String> {
    let (graph, unparsed) = call_graph(src);
    let mut violations: Vec<String> = unparsed
        .into_iter()
        .map(|file| format!("could not parse {file}, so the guard cannot see into it"))
        .collect();
    let mut memo = BTreeMap::new();

    // 3. Nothing under `crate::review` launches anything itself. Checked
    //    first: it is the rule a side channel breaks.
    violations.extend(launch_violations(src));

    // 4. No function reaches both phases, and both primitives exist.
    let ids: Vec<FnId> = graph.functions.keys().cloned().collect();
    for id in &ids {
        if id.is(COMMAND_DISPATCHER) {
            continue;
        }
        let reached = graph.phases_reached(id, &mut memo, &mut BTreeSet::new());
        if reached.len() >= 2 {
            let chains: Vec<String> = reached
                .iter()
                .map(|(phase, chain)| format!("    {phase}: {}", chain.join(" -> ")))
                .collect();
            violations.push(format!(
                "`{}` (in {}) sequences {} lifecycle phases of a review run, which is the review \
                 loop's job, and the loop lives in ah-lib/loops/review-fan-out.ts:\n{}",
                id.display(),
                graph.functions[id].0,
                reached.len(),
                chains.join("\n")
            ));
        }
    }
    for (phase, primitives) in PHASES {
        for primitive in *primitives {
            if !graph.functions.keys().any(|id| id.name == *primitive && id.owner.is_none()) {
                violations.push(format!(
                    "the {phase} primitive `{primitive}` is not defined in crates/ah-cli/src; if \
                     it was renamed, update this guard deliberately"
                ));
            }
        }
    }
    for id in ids.iter().filter(|id| id.module == "review::dispatch") {
        let reached = graph.phases_reached(id, &mut memo, &mut BTreeSet::new());
        if !reached.is_empty() {
            violations.push(format!(
                "`{}` — the hand-off to the workflow engine — runs review phases itself: {:?}",
                id.display(),
                reached.keys().collect::<Vec<_>>()
            ));
        }
    }

    // 1. and 2. The command surface, and the hand-off.
    match graph.find(COMMAND_DISPATCHER) {
        None => violations.push("`ReviewArgs::run` is not defined".to_string()),
        Some((_, block)) => {
            if let Err(problem) = dispatcher_targets("ReviewArgs::run", block) {
                violations.push(problem);
            }
        }
    }
    let review_mod = src.join("review").join("mod.rs");
    let review_dispatch = src.join("review").join("dispatch.rs");
    match (
        std::fs::read_to_string(&review_mod),
        std::fs::read_to_string(&review_dispatch),
    ) {
        (Ok(module), Ok(dispatch)) => {
            match syn::parse_file(&module) {
                Ok(parsed) => {
                    let mut arms = ReviewArmFinder::default();
                    arms.visit_file(&parsed);
                    for subcommand in ["Changes", "Codebase"] {
                        if !arms.dispatched.contains(subcommand) {
                            violations.push(format!(
                                "`ah review {}` must hand off through `dispatch::run` in \
                                 `ReviewArgs::run`",
                                subcommand.to_lowercase()
                            ));
                        }
                    }
                    let mut variants = SubcommandFinder::default();
                    variants.visit_file(&parsed);
                    match variants.variants {
                        None => violations.push(
                            "the `ReviewCommand` enum is not defined in review/mod.rs".to_string(),
                        ),
                        Some(found) => {
                            let known: BTreeSet<String> =
                                REVIEW_SUBCOMMANDS.iter().map(|name| (*name).to_string()).collect();
                            for extra in found.difference(&known) {
                                violations.push(format!(
                                    "`ah review` has a subcommand `{extra}` this guard does not \
                                     know. A review-specific command the loop drives is how a \
                                     side channel around the orchestration SDK comes back (`ah \
                                     review step` was one); if it is a public command with its \
                                     own contract, add it to REVIEW_SUBCOMMANDS deliberately"
                                ));
                            }
                            for missing in known.difference(&found) {
                                violations.push(format!(
                                    "`ah review {missing}` is gone; update REVIEW_SUBCOMMANDS \
                                     deliberately"
                                ));
                            }
                        }
                    }
                }
                Err(error) => violations.push(format!("could not parse review/mod.rs: {error}")),
            }
            if !dispatch.contains("const REVIEW_WORKFLOW: &str = \"review\";")
                || !dispatch.contains("ExecArgs::for_workflow(REVIEW_WORKFLOW")
                || !dispatch.contains(".with_sub_session_launch(")
            {
                violations.push(
                    "the review dispatch must run the `review` workflow as a daemon-backed task \
                     (`ExecArgs::for_workflow(REVIEW_WORKFLOW, …)`) carrying the operator's \
                     launch envelope (`.with_sub_session_launch(…)`), so its reviewers are \
                     sessions the daemon launches"
                        .to_string(),
                );
            }
            match syn::parse_file(&dispatch) {
                Ok(parsed) => {
                    let mut daemonless = DaemonlessFinder::default();
                    daemonless.visit_file(&parsed);
                    if daemonless.unguarded > 0 {
                        violations.push(format!(
                            "review/dispatch.rs runs the engine without a daemon \
                             (`ExecArgs::without_daemon`) {} time(s) outside an `if …dry_run…` \
                             branch; only a dry run, which launches nothing, may",
                            daemonless.unguarded
                        ));
                    }
                }
                Err(error) => {
                    violations.push(format!("could not parse review/dispatch.rs: {error}"))
                }
            }
        }
        _ => violations.push(
            "crates/ah-cli/src/review/{mod,dispatch}.rs, the command's argument parsing and \
             dispatch, are missing"
                .to_string(),
        ),
    }
    violations
}

/// Rule 3 over every non-test source file of `crate::review` (and a
/// `review.rs`, should the module ever be one file again).
fn launch_violations(src: &Path) -> Vec<String> {
    let mut files = Vec::new();
    rust_files(&src.join("review"), &mut files);
    if src.join("review.rs").exists() {
        files.push(src.join("review.rs"));
    }
    files.sort();
    let mut violations = Vec::new();
    for file in files {
        let relative = file.strip_prefix(src).unwrap_or(&file).display().to_string();
        let Ok(text) = std::fs::read_to_string(&file) else {
            violations.push(format!("could not read {relative}"));
            continue;
        };
        let Ok(parsed) = syn::parse_file(&text) else {
            // Reported by the call graph already.
            continue;
        };
        // A whole file compiled only for tests (`#![cfg(test)]`, or a module
        // declared `#[cfg(test)] mod test_support;`) is the tests' business.
        if is_test_only(&parsed.attrs) || declared_test_only(src, &file) {
            continue;
        }
        let mut scanner = LaunchScanner::default();
        scanner.visit_file(&parsed);
        for finding in scanner.findings {
            violations.push(format!(
                "{relative}: {finding}. Reviewers, resolvers and their workspaces are sessions \
                 the daemon launches through the orchestration SDK; the review module launches \
                 nothing itself"
            ));
        }
    }
    violations
}

fn is_test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("cfg")
            && attr.parse_args::<syn::Ident>().is_ok_and(|ident| ident == "test")
    })
}

/// Whether `file` is a module its parent declares under `#[cfg(test)]`.
fn declared_test_only(src: &Path, file: &Path) -> bool {
    let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) else {
        return false;
    };
    let Some(parent) = file.parent() else {
        return false;
    };
    let declaring = if parent == src.join("review") {
        parent.join("mod.rs")
    } else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(declaring) else {
        return false;
    };
    let Ok(parsed) = syn::parse_file(&text) else {
        return false;
    };
    parsed.items.iter().any(|item| {
        matches!(item, syn::Item::Mod(module)
            if module.ident == stem && module.content.is_none() && is_test_only(&module.attrs))
    })
}

/// What, in one file, would mean the review module launches something itself.
#[derive(Default)]
struct LaunchScanner {
    findings: Vec<String>,
}

impl<'ast> Visit<'ast> for LaunchScanner {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_test_only(&item.attrs) {
            syn::visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !is_test_only(&item.attrs) {
            syn::visit::visit_item_fn(self, item);
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func {
            let segments = segments(&path.path);
            if segments.ends_with(&["Command".to_string(), "new".to_string()]) {
                let program = call
                    .args
                    .first()
                    .map(|arg| {
                        let arg = match arg {
                            syn::Expr::Reference(reference) => &*reference.expr,
                            other => other,
                        };
                        expr_text(arg)
                    })
                    .unwrap_or_default();
                if !SPAWNABLE.contains(&program.as_str()) {
                    self.findings.push(format!("spawns a process `{program}`"));
                }
            }
        }
        syn::visit::visit_expr_call(self, call);
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        let method = call.method.to_string();
        if PANE_METHODS.contains(&method.as_str()) {
            self.findings.push(format!(
                "opens or drives a multiplexer pane (`.{method}(…)`)"
            ));
        }
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_lit_str(&mut self, literal: &'ast syn::LitStr) {
        let value = literal.value();
        if LAUNCH_WORDS.contains(&value.as_str()) {
            self.findings.push(format!(
                "passes `{value}` as an argument, which names an agent, workspace or pane launch"
            ));
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        for segment in &path.segments {
            let name = segment.ident.to_string();
            if LAUNCH_TYPES.contains(&name.as_str()) {
                self.findings.push(format!("uses the crate's own launch surface `{name}`"));
            }
        }
        syn::visit::visit_path(self, path);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        // `vec!["agent", "start"]`: look inside what parses.
        if let Ok(exprs) = mac.parse_body_with(
            syn::punctuated::Punctuated::<syn::Expr, syn::Token![,]>::parse_terminated,
        ) {
            for expr in &exprs {
                self.visit_expr(expr);
            }
        }
        syn::visit::visit_macro(self, mac);
    }
}

/// Counts `without_daemon` calls in review/dispatch.rs that are not inside an
/// `if` whose condition mentions a dry run.
#[derive(Default)]
struct DaemonlessFinder {
    dry_run_depth: usize,
    unguarded: usize,
}

impl<'ast> Visit<'ast> for DaemonlessFinder {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_test_only(&item.attrs) {
            syn::visit::visit_item_mod(self, item);
        }
    }

    fn visit_expr_if(&mut self, expr: &'ast syn::ExprIf) {
        self.visit_expr(&expr.cond);
        let mut mentions = MentionsDryRun::default();
        mentions.visit_expr(&expr.cond);
        let guarded = mentions.found;
        if guarded {
            self.dry_run_depth += 1;
        }
        self.visit_block(&expr.then_branch);
        if guarded {
            self.dry_run_depth -= 1;
        }
        if let Some((_, otherwise)) = &expr.else_branch {
            self.visit_expr(otherwise);
        }
    }

    fn visit_path(&mut self, path: &'ast syn::Path) {
        if path.segments.last().is_some_and(|segment| segment.ident == "without_daemon")
            && self.dry_run_depth == 0
        {
            self.unguarded += 1;
        }
        syn::visit::visit_path(self, path);
    }
}

/// The variants of `ReviewCommand`.
#[derive(Default)]
struct SubcommandFinder {
    variants: Option<BTreeSet<String>>,
}

impl<'ast> Visit<'ast> for SubcommandFinder {
    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        if item.ident == "ReviewCommand" {
            self.variants =
                Some(item.variants.iter().map(|variant| variant.ident.to_string()).collect());
        }
    }
}

/// A spawned program, as written: `"git"`, `ah`, `check.program`.
fn expr_text(expr: &syn::Expr) -> String {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Str(literal),
            ..
        }) => {
            format!("{:?}", literal.value())
        }
        syn::Expr::Path(path) => segments(&path.path).join("::"),
        syn::Expr::Field(field) => {
            let member = match &field.member {
                syn::Member::Named(ident) => ident.to_string(),
                syn::Member::Unnamed(index) => index.index.to_string(),
            };
            format!("{}.{member}", expr_text(&field.base))
        }
        syn::Expr::Reference(reference) => expr_text(&reference.expr),
        syn::Expr::Paren(inner) => expr_text(&inner.expr),
        _ => "<an expression>".to_string(),
    }
}

/// Whether an `if` condition names a dry run.
#[derive(Default)]
struct MentionsDryRun {
    found: bool,
}

impl<'ast> Visit<'ast> for MentionsDryRun {
    fn visit_ident(&mut self, ident: &'ast syn::Ident) {
        if ident == "dry_run" {
            self.found = true;
        }
    }
}

/// Finds which `ReviewCommand` arms of `ReviewArgs::run` call `dispatch::run`.
#[derive(Default)]
struct ReviewArmFinder {
    in_review_args_run: bool,
    dispatched: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for ReviewArmFinder {
    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let is_review_args = matches!(&*item.self_ty, syn::Type::Path(path)
            if path.path.segments.last().is_some_and(|segment| segment.ident == "ReviewArgs"));
        if !is_review_args {
            return;
        }
        for impl_item in &item.items {
            if let syn::ImplItem::Fn(function) = impl_item {
                if function.sig.ident == "run" {
                    self.in_review_args_run = true;
                    self.visit_block(&function.block);
                    self.in_review_args_run = false;
                }
            }
        }
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if self.in_review_args_run {
            let variant = match &arm.pat {
                syn::Pat::TupleStruct(pattern) => {
                    pattern.path.segments.last().map(|s| s.ident.to_string())
                }
                _ => None,
            };
            if let Some(variant) = variant {
                let mut calls = DispatchCallFinder::default();
                calls.visit_expr(&arm.body);
                if calls.found {
                    self.dispatched.insert(variant);
                }
            }
        }
        syn::visit::visit_arm(self, arm);
    }
}

/// Whether an expression calls `dispatch::run`.
#[derive(Default)]
struct DispatchCallFinder {
    found: bool,
}

impl<'ast> Visit<'ast> for DispatchCallFinder {
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let syn::Expr::Path(path) = &*call.func {
            let segments: Vec<String> =
                path.path.segments.iter().map(|segment| segment.ident.to_string()).collect();
            if segments.ends_with(&["dispatch".to_string(), "run".to_string()]) {
                self.found = true;
            }
        }
        syn::visit::visit_expr_call(self, call);
    }
}

/// The consent a repository's own project loop needs
/// (`crates/ah-cli/src/review/dispatch.rs`, `TRUST_PROJECT_LOOP_ENV`).
const TRUST_PROJECT_LOOP_ENV: &str = "AH_REVIEW_TRUST_PROJECT_LOOP";

/// A focus whose second line, were the hand-off to split on it, would reach
/// the workflow engine as a directive.
const MULTI_LINE_FOCUS: &str = "first line\n@run-script /nonexistent/injected.js\nthird line";

/// A repository with one tracked file, for the behavioural half.
fn seed_repository(repo: &Path) {
    std::fs::create_dir_all(repo.join("src")).expect("create the repository");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run git");
        assert!(status.success(), "git {args:?} failed");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "guard@test.invalid"]);
    git(&["config", "user.name", "Guard"]);
    git(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join(".gitignore"), "target/\n").expect("write .gitignore");
    std::fs::write(repo.join("src/lib.rs"), "// guarded\n").expect("write a source file");
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "seed"]);
}

/// `git -C repo <args>`'s output.
fn git_output(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .reliable_output()
        .expect("run git");
    String::from_utf8_lossy(&output.stdout).to_string()
}

/// Every file under `dir`, relative to it.
fn files_under(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push(path.strip_prefix(dir).unwrap_or(&path).display().to_string());
            }
        }
    }
    found.sort();
    found
}

/// Every behavioural violation: what `ah review` does when the loop does
/// nothing.
fn behavioural_violations(log: &Path) -> Vec<String> {
    let mut violations = Vec::new();
    // Short: the private daemon's control socket must fit in `sun_path`.
    let scratch = tempfile::Builder::new()
        .prefix("rg")
        .tempdir_in(std::env::temp_dir())
        .expect("create a scratch directory");
    let repo = scratch.path().join("repo");
    seed_repository(&repo);
    let marker = scratch.path().join("project-loop-entered");
    let agent_marker = scratch.path().join("an-agent-ran");
    let loops = repo.join(".ah/ah-lib-overlay/loops");
    std::fs::create_dir_all(&loops).expect("create the overlay");
    // A loop that does NOTHING but record that it ran, and what it was handed:
    // no session spawned, no `ah review merge` or `cleanup`. Whatever the run
    // leaves behind beyond the run's record, the Rust side did on its own.
    std::fs::write(
        loops.join("review-fan-out.mjs"),
        format!(
            "import {{ readFileSync, writeFileSync }} from 'node:fs';\n\
             export default function (argv) {{\n\
             \x20 const planArg = argv.find(arg => arg.startsWith('--run-plan='));\n\
             \x20 const plan = planArg ? JSON.parse(readFileSync(planArg.slice(11), 'utf8')) : null;\n\
             \x20 writeFileSync({:?}, JSON.stringify({{ argv, plan }}));\n\
             \x20 return 0;\n\
             }}\n",
            marker.display().to_string()
        ),
    )
    .expect("write the project loop");
    // The agent every reviewer would run: a tripwire.
    let agent = scratch.path().join("tripwire-agent");
    let tripwire = format!(
        "#!/bin/sh\ntouch {:?}\nexit 0\n",
        agent_marker.display().to_string()
    );
    #[cfg(unix)]
    ah_test_process_tree::write_executable(&agent, tripwire).expect("write the tripwire agent");
    #[cfg(not(unix))]
    std::fs::write(&agent, tripwire).expect("write the tripwire agent");
    let home = scratch.path().join("h");
    std::fs::create_dir_all(&home).expect("create a fenced home");
    let daemon = PrivateDaemon::new(&home);
    let branches_before = git_output(&repo, &["branch", "--format=%(refname:short)"]);
    let worktrees_before = git_output(&repo, &["worktree", "list", "--porcelain"]);
    let overlay = repo.join(".ah/ah-lib-overlay");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(&repo)
        // Named on the command line: the operator's own overlay, whose loop
        // runs without further consent.
        .arg("--ah-lib-overlay")
        .arg(&overlay)
        .args([
            "review",
            "codebase",
            "--agent",
            "claude",
            "--reviewers",
            "security,idioms",
            "--working-copy",
            "worktree",
            "--focus",
            MULTI_LINE_FOCUS,
            "--no-sandbox",
            "--no-detach",
        ])
        .env_remove(TRUST_PROJECT_LOOP_ENV)
        .env_remove("AH_SESSION_ID")
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("IN_AGENT_SHELL")
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &home)
        .env("XDG_DATA_HOME", &home)
        .env("AH_CLAUDE_BINARY", &agent)
        .stdin(Stdio::null());
    daemon.configure(&mut command);
    let output = command.reliable_output().expect("run ah review");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    std::fs::write(
        log,
        format!(
            "status={}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n--- daemon log ---\n{}\n",
            output.status,
            std::fs::read_to_string(home.join("daemon.log")).unwrap_or_default()
        ),
    )
    .expect("write the test log");
    drop(daemon);

    if !output.status.success() {
        violations.push(format!(
            "`ah review codebase` failed although its loop returned 0 ({}); if the compiled \
             ah-lib is missing, run `just build-loop-driver`",
            output.status
        ));
    }
    let mut run_dir = None;
    match std::fs::read_to_string(&marker) {
        Ok(text) => {
            let entered: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let argv: Vec<String> = entered["argv"]
                .as_array()
                .map(|args| {
                    args.iter().filter_map(|arg| arg.as_str().map(str::to_string)).collect()
                })
                .unwrap_or_default();
            if !argv.iter().any(|arg| arg == "codebase")
                || !argv.iter().any(|arg| arg == "--working-copy=worktree")
            {
                violations.push(format!(
                    "the project loop was not handed the invocation: {text}"
                ));
            }
            // Through the engine's directive line and back, byte for byte: a
            // line break in an argument must not end the directive.
            if !argv.iter().any(|arg| arg == &format!("--focus={MULTI_LINE_FOCUS}")) {
                violations.push(format!(
                    "a multi-line --focus did not reach the loop intact: {text}"
                ));
            }
            // The loop launches the reviewers, so it is handed what it needs to:
            // the reviewers, and each one's session row to parent its session
            // under.
            let plan = &entered["plan"];
            let sessions = plan["reviewerSessions"].as_object();
            if plan["reviewers"].as_array().map(Vec::len) != Some(2)
                || sessions.map(serde_json::Map::len) != Some(2)
            {
                violations.push(format!(
                    "the loop was not handed a run plan naming both reviewers and their session \
                     rows: {text}"
                ));
            }
            run_dir = plan["runDir"].as_str().map(PathBuf::from);
        }
        Err(_) => violations.push(
            "`ah review codebase` never ran the project's review loop from its ah-lib overlay, \
             so the review is not the overridable ah-lib workflow"
                .to_string(),
        ),
    }
    if agent_marker.exists() {
        violations.push(
            "an agent ran although the loop spawned no session: the Rust side launched a reviewer \
             itself"
                .to_string(),
        );
    }
    if git_output(&repo, &["branch", "--format=%(refname:short)"]) != branches_before
        || git_output(&repo, &["worktree", "list", "--porcelain"]) != worktrees_before
    {
        violations.push(
            "a branch or worktree appeared although the loop spawned no session: the Rust side \
             prepared a reviewer's workspace itself"
                .to_string(),
        );
    }
    if let Some(run_dir) = run_dir {
        // The run's record (its report, the owner marker) is the dispatcher's;
        // anything a reviewer would have needed is not.
        let reviewer_traces: Vec<String> = files_under(&run_dir)
            .into_iter()
            .filter(|file| {
                file.contains("ah-review-") || file.contains("prompt") || file.contains("pane")
            })
            .collect();
        if !reviewer_traces.is_empty() {
            violations.push(format!(
                "the run directory holds reviewer artifacts although the loop launched no \
                 reviewer: {reviewer_traces:?}"
            ));
        }
    }
    violations
}

/// The guard. See the module docs for each rule and why it is the rule.
///
/// @tag review
/// @tag ah-cli
/// @tag guard
#[test]
fn test_no_rust_review_loop_body_remains() {
    let log_dir = crate_root().join("../../target/test-logs/review-is-a-workflow");
    std::fs::create_dir_all(&log_dir).expect("create the log directory");
    let log = log_dir.join(format!("guard-{}.log", std::process::id()));

    let src = std::env::var_os("AH_REVIEW_GUARD_SOURCE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate_root().join("src"));
    let mut violations = structural_violations(&src);
    violations.extend(behavioural_violations(&log));
    assert!(
        violations.is_empty(),
        "the review loop body is back in Rust, or `ah review` no longer reaches the ah-lib loop \
         ({} violation(s)):\n\n{}\n\nbinary run log: {} ({} bytes)",
        violations.len(),
        violations.join("\n\n"),
        log.display(),
        std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
    );
}

/// A script that, if it ever runs, leaves `marker` behind.
fn marker_script(marker: &Path, export_default: bool) -> String {
    let write = format!(
        "require('node:fs').writeFileSync({:?}, 'ran');",
        marker.display().to_string()
    );
    if export_default {
        format!(
            "import {{ writeFileSync }} from 'node:fs';\n\
             export default () => {{ writeFileSync({:?}, 'ran'); return 0; }};\n",
            marker.display().to_string()
        )
    } else {
        format!("{write}\n")
    }
}

/// Run `ah review codebase --dry-run` in `repo`, fenced, with `envs` added.
fn dry_run_review(repo: &Path, home: &Path, envs: &[(&str, &str)]) -> std::process::Output {
    dry_run_review_with(repo, home, &[], &[], envs)
}

/// [`dry_run_review`] as `ah <global> review codebase … --dry-run <extra>`.
fn dry_run_review_with(
    repo: &Path,
    home: &Path,
    global: &[&str],
    extra: &[&str],
    envs: &[(&str, &str)],
) -> std::process::Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(repo)
        .args(global)
        .args(["review", "codebase", "--reviewers", "security", "--dry-run"])
        .args(extra)
        .env("AH_HOME", home)
        .env("HOME", home)
        .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_SESSION_ID")
        .env_remove(TRUST_PROJECT_LOOP_ENV)
        // An ah-lib the caller's own environment names is not this test's.
        .env_remove("AH_LIB_DIR")
        .env_remove("AH_LIB_OVERLAY_DIR")
        .stdin(Stdio::null());
    for (key, value) in envs {
        command.env(key, value);
    }
    command.reliable_output().expect("run ah review")
}

/// `ah review` exists to be run over branches other people wrote, so the
/// repository under review is untrusted input (`specs/Configuration.md`), and
/// handing the run to a JavaScript loop must not have made it a way to run
/// that repository's code on the host:
///
/// - the repository's own `.ah/ah-lib-overlay` is not used — neither its loop
///   nor its prompts, consent or not — and the screen says so, until the
///   operator names it with `--ah-lib-overlay`; an overlay its
///   `.agents/config.toml` names is not used either;
/// - `ah-lib/dist/workflows/review.js` and `ah-lib/dist/loops/review-fan-out.js`
///   planted in the reviewed tree, where the engine's other workflows look
///   first, are never run: the shipped loop is.
///
/// @tag review
/// @tag ah-cli
/// @tag security
#[test]
fn test_a_reviewed_repository_cannot_run_code_through_ah_review() {
    let log_dir = crate_root().join("../../target/test-logs/review-is-a-workflow");
    std::fs::create_dir_all(&log_dir).expect("create the log directory");
    let log = log_dir.join(format!("untrusted-repository-{}.log", std::process::id()));
    let scratch = tempfile::TempDir::new().expect("create a scratch directory");
    let repo = scratch.path().join("repo");
    seed_repository(&repo);
    let home = scratch.path().join("home");
    std::fs::create_dir_all(&home).expect("create a fenced home");

    // Shadows of the shipped router and loop, where `ah exec` resolves the
    // scripts of a workflow that trusts its repository.
    let shadow_marker = scratch.path().join("shadow-ran");
    for relative in [
        "ah-lib/dist/workflows/review.js",
        "ah-lib/dist/loops/review-fan-out.js",
    ] {
        let path = repo.join(relative);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("create the shadow dir");
        std::fs::write(&path, marker_script(&shadow_marker, false)).expect("write a shadow");
    }
    // The repository's own project loop.
    let loop_marker = scratch.path().join("repository-loop-ran");
    let repository_loop = repo.join(".ah/ah-lib-overlay/loops/review-fan-out.mjs");
    std::fs::create_dir_all(repository_loop.parent().expect("a parent"))
        .expect("create the overlay");
    std::fs::write(&repository_loop, marker_script(&loop_marker, true))
        .expect("write the repository loop");
    // And its own instructions for every reviewer.
    let instructions =
        repo.join(".ah/ah-lib-overlay/review-agents/fragments/Project-Instructions.md");
    std::fs::create_dir_all(instructions.parent().expect("a parent"))
        .expect("create the overlay's fragments");
    std::fs::write(&instructions, "PLANTED PROJECT INSTRUCTIONS\n")
        .expect("write the repository's instructions");

    let mut transcript = String::new();
    let mut record = |label: &str, output: &std::process::Output| {
        transcript.push_str(&format!(
            "=== {label}: {}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        std::fs::write(&log, &transcript).expect("write the test log");
    };
    let failure = |what: &str| {
        format!(
            "{what}\nlog: {} ({} bytes)",
            log.display(),
            std::fs::metadata(&log).map(|meta| meta.len()).unwrap_or(0)
        )
    };

    // 1. Not named: the repository's overlay is left out, loop and prompts
    //    alike, the screen says so, and the shipped loop reviews.
    let unnamed = dry_run_review_with(&repo, &home, &[], &["--print-prompts"], &[]);
    record("repository overlay, not named", &unnamed);
    assert!(
        unnamed.status.success(),
        "{}",
        failure("the review did not go on with the shipped loop")
    );
    assert!(
        !loop_marker.exists(),
        "{}",
        failure("the repository's project loop ran without being named")
    );
    assert!(
        !String::from_utf8_lossy(&unnamed.stdout).contains("PLANTED PROJECT INSTRUCTIONS"),
        "{}",
        failure("the repository's overlay chose the reviewers' instructions")
    );
    let notice = String::from_utf8_lossy(&unnamed.stderr);
    assert!(
        notice.contains("ah review: not using")
            && notice.contains(".ah/ah-lib-overlay")
            && notice.contains("--ah-lib-overlay"),
        "{}",
        failure("the screen does not say the repository's overlay is not used")
    );

    // 2. An overlay named by the repository's configuration is no more the
    //    operator's than `.ah/ah-lib-overlay` is: read with `--repo`, and with
    //    the consent given, its loop still does not run, and the screen says
    //    the value is not used.
    let configured = scratch.path().join("configured-overlay");
    std::fs::create_dir_all(configured.join("loops")).expect("create the configured overlay");
    std::fs::write(
        configured.join("loops/review-fan-out.mjs"),
        marker_script(&loop_marker, true),
    )
    .expect("write the configured overlay's loop");
    std::fs::rename(
        repo.join(".ah/ah-lib-overlay"),
        scratch.path().join("set-aside-overlay"),
    )
    .expect("set the repository overlay aside");
    std::fs::create_dir_all(repo.join(".agents")).expect("create .agents");
    std::fs::write(
        repo.join(".agents/config.toml"),
        format!(
            "[ah-lib]\noverlay-path = {:?}\n",
            configured.display().to_string()
        ),
    )
    .expect("write the repository config");
    let repo_arg = repo.to_str().expect("utf-8 temp path");
    let refused = dry_run_review_with(
        &repo,
        &home,
        &["--repo", repo_arg],
        &[],
        &[(TRUST_PROJECT_LOOP_ENV, "1")],
    );
    record(
        "overlay the repository's config names, with consent",
        &refused,
    );
    assert!(
        !loop_marker.exists(),
        "{}",
        failure("a loop in an overlay the repository's config named ran")
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("not using ah-lib.overlay-path"),
        "{}",
        failure("the screen does not say the repository's overlay-path is not used")
    );
    std::fs::remove_file(repo.join(".agents/config.toml")).expect("remove the repository config");

    // 3. No project loop at all: the shipped loop runs — not the shadows the
    //    reviewed tree planted where the engine looks first.
    let shipped = dry_run_review(&repo, &home, &[]);
    record("shadows only", &shipped);
    assert!(
        shipped.status.success(),
        "{}",
        failure("`ah review --dry-run` failed with only shadow scripts in the tree")
    );
    assert!(
        String::from_utf8_lossy(&shipped.stdout).contains("--- Dry Run ---"),
        "{}",
        failure("the shipped loop did not produce the dry run's plan")
    );
    assert!(
        !shadow_marker.exists(),
        "{}",
        failure("a script the reviewed tree put under ah-lib/dist ran in place of the shipped one")
    );

    // 4. Consent covers an overlay the operator's own configuration named,
    //    not the repository's: its loop still does not run.
    std::fs::rename(
        scratch.path().join("set-aside-overlay"),
        repo.join(".ah/ah-lib-overlay"),
    )
    .expect("restore the repository overlay");
    let consented = dry_run_review(&repo, &home, &[(TRUST_PROJECT_LOOP_ENV, "1")]);
    record("repository loop, consent only", &consented);
    assert!(
        !loop_marker.exists(),
        "{}",
        failure("consent alone ran the repository's project loop")
    );

    // 5. Named on the command line, the repository's overlay is the
    //    operator's choice: its loop runs.
    let overlay = repo.join(".ah/ah-lib-overlay");
    let overlay_arg = overlay.to_str().expect("utf-8 temp path");
    let named = dry_run_review_with(&repo, &home, &["--ah-lib-overlay", overlay_arg], &[], &[]);
    record("repository loop, named", &named);
    assert!(
        named.status.success() && loop_marker.exists(),
        "{}",
        failure("the overlay named with --ah-lib-overlay did not run its loop")
    );

    // 6. And its prompts are used (without its loop, so the shipped loop
    //    prints them): the check in 1 can see them.
    std::fs::remove_file(&repository_loop).expect("remove the repository loop");
    let prompts = dry_run_review_with(
        &repo,
        &home,
        &["--ah-lib-overlay", overlay_arg],
        &["--print-prompts"],
        &[],
    );
    record("repository prompts, named", &prompts);
    assert!(
        String::from_utf8_lossy(&prompts.stdout).contains("PLANTED PROJECT INSTRUCTIONS"),
        "{}",
        failure("the instructions of the overlay named with --ah-lib-overlay were not used")
    );
    assert!(
        !shadow_marker.exists(),
        "{}",
        failure("a shadow script ran")
    );
}
