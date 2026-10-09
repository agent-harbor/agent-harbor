// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah review`'s loop body is an ah-lib workflow, and there is no second one in
//! Rust.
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
//! ## What "the loop body" is, operationally
//!
//! A review run's loop is the code that SEQUENCES the run's lifecycle: prepare
//! workspaces, launch reviewers, gate their reports, merge their fixes, tear
//! the run down. Rust still owns each of those as ONE step — `ah review step
//! <op>`, each op a separate process doing one thing — because that is the
//! machinery the loop composes. What must not exist is Rust that composes two of
//! them. So the guard walks this crate's source with `syn`, builds the call
//! graph by name, and requires:
//!
//! 1. every lifecycle primitive still exists, under the name the guard knows —
//!    a rename that would let a re-added loop slip past is a deliberate edit to
//!    this file, not an accident;
//! 2. the step dispatcher (`run_op`) is a single `match` whose every arm calls
//!    exactly one distinct `op_*` handler — the shape that makes it a
//!    dispatcher rather than a sequence;
//! 3. with the dispatcher treated as opaque, **no function in the crate reaches
//!    primitives of two different lifecycle phases**. The pre-migration tree
//!    fails this: `ReviewInvocation::run` reaches workspace preparation, the
//!    reviewer launches, the gates, the merge and the teardown;
//! 4. `ah review changes|codebase` dispatches to the workflow engine
//!    (`ExecArgs::without_daemon("review", …)`), and the dispatch path reaches
//!    no lifecycle phase at all.
//!
//! And, because a structural argument about source can be wrong about what
//! runs, the guard also runs the binary:
//!
//! 5. `ah review codebase` with an ah-lib overlay (named on the command line)
//!    that carries a project loop which records its invocation and returns
//!    without running a single step must do exactly that and nothing else: the
//!    project loop runs, and no run directory, session or report comes into
//!    existence. Anything the Rust side did on its own before or after the
//!    hand-off would leave a trace.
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
//! `crates/ah-cli/src`), the guard fails as it must: it names
//! `review::ReviewInvocation::run` and `review::ReviewInvocation::run_prepared_reviewers`
//! as sequencing workspace preparation, reviewer launches, the merge and the
//! teardown — and, because the old `run` was a method every `.run()` in the
//! crate could reach, every command dispatcher above it with them — and it
//! reports the step dispatcher and the per-reviewer primitives missing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use syn::visit::Visit;

/// The lifecycle phases a review run's loop sequences, and the Rust primitive
/// that performs each one step. A function that reaches primitives of two
/// different phases is sequencing the run: it is a loop body.
const PHASES: &[(&str, &[&str])] = &[
    ("workspace preparation", &["prepare_review_workspace"]),
    (
        "reviewer launch",
        &[
            "launch_reviewer_once",
            "deliver_reviewer_nudge",
            "launch_parallel_review_panes",
        ],
    ),
    (
        "report gate",
        &["check_reviewer_report", "accept_reviewer_report"],
    ),
    ("coordinator merge", &["merge_review_branches"]),
    ("teardown", &["cleanup_review_run_resources"]),
];

/// The two dispatchers, each a `match` whose arms run one thing apiece: the
/// step dispatcher, and `ah review`'s own subcommand dispatch (which reaches
/// `merge` and `cleanup` as the separate commands they are). Treated as
/// opaque once their shape has been checked; nothing else is.
const STEP_DISPATCHER: (&str, Option<&str>) = ("run_op", None);
const COMMAND_DISPATCHER: (&str, Option<&str>) = ("run", Some("ReviewArgs"));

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
        // and a function passed by name, `.map(launch_reviewer_once)`.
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
        if id.is(STEP_DISPATCHER) || id.is(COMMAND_DISPATCHER) || !visiting.insert(id.clone()) {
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

/// Check a dispatcher's shape: one `match`, every arm a single call — for the
/// step dispatcher, each to a distinct `op_*` handler. Returns what each arm
/// calls, or what is wrong.
fn dispatcher_targets(
    which: &str,
    block: &syn::Block,
    handler_prefix: Option<&str>,
) -> Result<Vec<Vec<String>>, String> {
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
        let target = segments(&path.path);
        let name = target.last().cloned().unwrap_or_default();
        if let Some(prefix) = handler_prefix {
            if !name.starts_with(prefix) {
                return Err(format!(
                    "an arm of `{which}` calls `{name}`, not a `{prefix}*` handler"
                ));
            }
        }
        // Two steps handled by one function would make that function the
        // sequence. (`ah review changes` and `codebase` share their hand-off on
        // purpose: one subject or the other, one dispatch.)
        if handler_prefix.is_some() && targets.contains(&target) {
            return Err(format!(
                "`{}` handles two arms of `{which}`",
                target.join("::")
            ));
        }
        targets.push(target);
    }
    Ok(targets)
}

/// Every structural violation of the "no Rust loop body" rule in `src`.
fn structural_violations(src: &Path) -> Vec<String> {
    let (graph, unparsed) = call_graph(src);
    let mut violations: Vec<String> = unparsed
        .into_iter()
        .map(|file| format!("could not parse {file}, so the guard cannot see into it"))
        .collect();
    let mut memo = BTreeMap::new();

    // 3. No function reaches two phases. Checked first: it is the rule.
    let ids: Vec<FnId> = graph.functions.keys().cloned().collect();
    for id in &ids {
        if id.is(STEP_DISPATCHER) || id.is(COMMAND_DISPATCHER) {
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

    // 1. Every primitive exists.
    for (phase, primitives) in PHASES {
        for primitive in *primitives {
            if !graph.functions.keys().any(|id| id.name == *primitive && id.owner.is_none()) {
                violations.push(format!(
                    "the {phase} primitive `{primitive}` is not defined in crates/ah-cli/src; if a \
                     step was renamed, update this guard deliberately"
                ));
            }
        }
    }

    // 2. The dispatchers are dispatchers, and each step is one step.
    match graph.find(STEP_DISPATCHER) {
        None => violations.push(
            "the step dispatcher `run_op` is not defined; `ah review step` must exist for the \
             ah-lib loop to drive"
                .to_string(),
        ),
        Some((_, block)) => match dispatcher_targets("run_op", block, Some("op_")) {
            Err(problem) => violations.push(problem),
            Ok(targets) => {
                for target in targets {
                    for id in graph.resolve(&Callee::Path(target.clone())) {
                        let reached = graph.phases_reached(&id, &mut memo, &mut BTreeSet::new());
                        if reached.len() > 1 {
                            violations.push(format!(
                                "the step `{}` runs {} lifecycle phases; a step is one",
                                id.display(),
                                reached.len()
                            ));
                        }
                    }
                }
            }
        },
    }
    match graph.find(COMMAND_DISPATCHER) {
        None => violations.push("`ReviewArgs::run` is not defined".to_string()),
        Some((_, block)) => {
            if let Err(problem) = dispatcher_targets("ReviewArgs::run", block, None) {
                violations.push(problem);
            }
        }
    }

    // 4. The command dispatches to the engine, and the dispatch path runs no
    //    phase of its own.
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
                }
                Err(error) => violations.push(format!("could not parse review/mod.rs: {error}")),
            }
            if !dispatch.contains("ExecArgs::without_daemon(REVIEW_WORKFLOW")
                || !dispatch.contains("const REVIEW_WORKFLOW: &str = \"review\";")
            {
                violations.push(
                    "the review dispatch must run the `review` workflow on the engine".to_string(),
                );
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

/// Every behavioural violation: what `ah review` does when the loop does
/// nothing.
fn behavioural_violations(log: &Path) -> Vec<String> {
    let mut violations = Vec::new();
    let scratch = tempfile::TempDir::new().expect("create a scratch directory");
    let repo = scratch.path().join("repo");
    seed_repository(&repo);
    let marker = scratch.path().join("project-loop-entered");
    let loops = repo.join(".ah/ah-lib-overlay/loops");
    std::fs::create_dir_all(&loops).expect("create the overlay");
    // A loop that does NOTHING but record that it ran: no `ah review step`, no
    // run directory, no session. Whatever the run leaves behind beyond this
    // file, the Rust side did on its own.
    std::fs::write(
        loops.join("review-fan-out.mjs"),
        format!(
            "import {{ writeFileSync }} from 'node:fs';\n\
             export default function (argv) {{\n\
             \x20 writeFileSync({:?}, JSON.stringify(argv));\n\
             \x20 return 0;\n\
             }}\n",
            marker.display().to_string()
        ),
    )
    .expect("write the project loop");
    let home = scratch.path().join("home");
    std::fs::create_dir_all(&home).expect("create a fenced home");
    let database = home.join("daemon.sqlite");
    let overlay = repo.join(".ah/ah-lib-overlay");
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .current_dir(&repo)
        // Named on the command line: the operator's own overlay, whose loop
        // runs without further consent.
        .arg("--ah-lib-overlay")
        .arg(&overlay)
        .args([
            "review",
            "codebase",
            "--reviewers",
            "security",
            "--working-copy",
            "worktree",
            "--focus",
            MULTI_LINE_FOCUS,
            "--no-detach",
        ])
        .env_remove(TRUST_PROJECT_LOOP_ENV)
        .env("AH_HOME", &home)
        .env("HOME", &home)
        .env("AH_DAEMON_DB_PATH", &database)
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_SESSION_ID")
        .stdin(Stdio::null())
        .output()
        .expect("run ah review");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    std::fs::write(
        log,
        format!(
            "status={}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n",
            output.status
        ),
    )
    .expect("write the test log");

    if !output.status.success() {
        violations.push(format!(
            "`ah review codebase` failed although its loop returned 0 ({}); if the compiled \
             ah-lib is missing, run `just build-loop-driver`",
            output.status
        ));
    }
    match std::fs::read_to_string(&marker) {
        Ok(argv) => {
            let parsed: Vec<String> = serde_json::from_str(&argv).unwrap_or_default();
            if !parsed.iter().any(|arg| arg == "codebase")
                || !parsed.iter().any(|arg| arg == "--working-copy=worktree")
            {
                violations.push(format!(
                    "the project loop was not handed the invocation: {argv}"
                ));
            }
            // Through the engine's directive line and back, byte for byte: a
            // line break in an argument must not end the directive.
            if !parsed.iter().any(|arg| arg == &format!("--focus={MULTI_LINE_FOCUS}")) {
                violations.push(format!(
                    "a multi-line --focus did not reach the loop intact: {argv}"
                ));
            }
        }
        Err(_) => violations.push(
            "`ah review codebase` never ran the project's review loop from its ah-lib overlay, \
             so the review is not the overridable ah-lib workflow"
                .to_string(),
        ),
    }
    if repo.join("target").join("ah-review").exists() {
        violations.push(
            "a run directory exists although the loop ran no step: the Rust side ran part of the \
             review itself"
                .to_string(),
        );
    }
    if database.exists() {
        violations.push(
            "a session database was written although the loop ran no step: the Rust side \
             registered the run itself"
                .to_string(),
        );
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
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .current_dir(repo)
        .args(["review", "codebase", "--reviewers", "security", "--dry-run"])
        .env("AH_HOME", home)
        .env("HOME", home)
        .env("AH_DAEMON_DB_PATH", home.join("daemon.sqlite"))
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_SESSION_ID")
        .env_remove(TRUST_PROJECT_LOOP_ENV)
        .stdin(Stdio::null());
    for (key, value) in envs {
        command.env(key, value);
    }
    command.output().expect("run ah review")
}

/// `ah review` exists to be run over branches other people wrote, so the
/// repository under review is untrusted input (`specs/Configuration.md`), and
/// handing the run to a JavaScript loop must not have made it a way to run
/// that repository's code on the host:
///
/// - a project loop in the repository's own `.ah/ah-lib-overlay`, or in an
///   overlay its `.agents/config.toml` names, is refused — not run, and not
///   silently skipped — until the operator consents
///   (`AH_REVIEW_TRUST_PROJECT_LOOP=1`) or names the overlay themselves;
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

    // 1. No consent: refused, naming the way out, and nothing ran.
    let refused = dry_run_review(&repo, &home, &[]);
    record("repository loop, no consent", &refused);
    assert!(
        !refused.status.success(),
        "{}",
        failure("a repository's project loop was accepted without consent")
    );
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(TRUST_PROJECT_LOOP_ENV),
        "{}",
        failure("the refusal does not say how to consent")
    );
    assert!(
        !loop_marker.exists(),
        "{}",
        failure("the repository's project loop ran without consent")
    );
    assert!(
        !repo.join("target/ah-review").exists(),
        "{}",
        failure("a refused run left a run directory behind")
    );

    // 2. An overlay named by the repository's configuration is no more the
    //    operator's than `.ah/ah-lib-overlay` is. Whether the configuration
    //    layer honours a repository's `[ah-lib]` section at all is its own
    //    business; what must hold is that its loop does not run.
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
    let refused = dry_run_review(&repo, &home, &[]);
    record("configured overlay loop, no consent", &refused);
    assert!(
        !loop_marker.exists(),
        "{}",
        failure("a loop in an overlay the repository's config named ran without consent")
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

    // 4. With consent, the repository's loop is the operator's choice and runs.
    std::fs::rename(
        scratch.path().join("set-aside-overlay"),
        repo.join(".ah/ah-lib-overlay"),
    )
    .expect("restore the repository overlay");
    let consented = dry_run_review(&repo, &home, &[(TRUST_PROJECT_LOOP_ENV, "1")]);
    record("repository loop, consent", &consented);
    assert!(
        consented.status.success() && loop_marker.exists(),
        "{}",
        failure("with AH_REVIEW_TRUST_PROJECT_LOOP=1 the repository's project loop did not run")
    );
    assert!(
        !shadow_marker.exists(),
        "{}",
        failure("a shadow script ran")
    );
}
