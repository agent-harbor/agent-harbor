// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_domain_types::{AgentSoftware, AgentSoftwareAliasMatch};
use ah_session_supervision::{
    AGENT_RECOVERY_INVENTORY, COMMON_COORDINATOR_PATH, CURRENT_BEHAVIOR_CHARACTERIZATIONS,
    CapabilityEvidence, CurrentBehaviorKind, CurrentBehaviorVerdict, ExpectedModelOutcome,
    IfBranch, ModelSuite, REQUIREMENT_TEST_MANIFEST, RequirementOwner, RequirementOwnerStatus,
    RequirementValidationError, RustItemKind, SESSION_SURFACE_INVENTORY, SessionSurface,
    SurfaceEvidence, TLA2TOOLS_SHA256, TLA2TOOLS_VERSION, parse_milestone_verification_registry,
    render_capability_report_markdown, run_model_suite, validate_agent_inventory,
    validate_requirement_manifest, validate_surface_inventory,
};
use regex::Regex;
use sha2::{Digest, Sha256};

use proc_macro2::{Delimiter, Group, TokenStream, TokenTree};

fn repository_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("canonical repository root")
}

fn unique_log(test_name: &str) -> PathBuf {
    let root = repository_root().join("target/test-logs/ah-session-supervision");
    fs::create_dir_all(&root).expect("create supervision test log root");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after epoch")
        .as_nanos();
    let path = root.join(format!("{test_name}-{}-{nonce}.log", std::process::id()));
    fs::write(&path, format!("test={test_name}\nstatus=started\n"))
        .expect("create unique supervision test log");
    path
}

fn append_log(path: &Path, body: &str) {
    use std::io::Write;

    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open supervision test log");
    writeln!(file, "{body}").expect("append supervision test log");
}

fn source(root: &Path, relative: &str) -> String {
    fs::read_to_string(root.join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn count_annotated_test_functions(items: &[syn::Item], expected_name: &str) -> usize {
    items
        .iter()
        .map(|item| match item {
            syn::Item::Fn(function) if function.sig.ident == expected_name => {
                usize::from(function.attrs.iter().any(|attribute| {
                    attribute.path().segments.last().is_some_and(|s| s.ident == "test")
                }))
            }
            syn::Item::Mod(module) => module.content.as_ref().map_or(0, |(_, nested)| {
                count_annotated_test_functions(nested, expected_name)
            }),
            _ => 0,
        })
        .sum()
}

struct SurfaceEvidenceVisitor<'a> {
    evidence: &'a SurfaceEvidence,
    matches: usize,
}

fn path_ends_with(path: &syn::Path, expected: &str) -> bool {
    path.segments.last().is_some_and(|segment| segment.ident == expected)
}

fn type_name(ty: &syn::Type) -> Option<&syn::Ident> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    path.path.segments.last().map(|segment| &segment.ident)
}

fn expr_path(expr: &syn::Expr) -> Option<&syn::Path> {
    let syn::Expr::Path(path) = expr else {
        return None;
    };
    Some(&path.path)
}

fn expression_is_variant_comparison(
    expression: &syn::Expr,
    expected_variable: &str,
    expected_variant: &str,
) -> bool {
    let syn::Expr::Binary(binary) = expression else {
        return false;
    };
    if !matches!(binary.op, syn::BinOp::Eq(_)) {
        return false;
    }
    let variable_matches = expr_path(&binary.left).is_some_and(|path| {
        path.segments.len() == 1 && path.segments[0].ident == expected_variable
    });
    let variant_matches =
        expr_path(&binary.right).is_some_and(|path| path_ends_with(path, expected_variant));
    variable_matches && variant_matches
}

struct NestedCallVisitor<'a> {
    function: &'a str,
    argument_function: &'a str,
    matches: usize,
}

fn ident_is(token: &TokenTree, expected: &str) -> bool {
    matches!(token, TokenTree::Ident(ident) if ident == expected)
}

fn punct_is(token: &TokenTree, expected: char) -> bool {
    matches!(token, TokenTree::Punct(punct) if punct.as_char() == expected)
}

fn brace_group(token: &TokenTree) -> Option<&Group> {
    match token {
        TokenTree::Group(group) if group.delimiter() == Delimiter::Brace => Some(group),
        _ => None,
    }
}

fn count_macro_if_branch_calls(
    tokens: TokenStream,
    condition_variable: &str,
    condition_variant: &str,
    branch: IfBranch,
    function: &str,
    argument_function: &str,
) -> usize {
    let trees: Vec<_> = tokens.into_iter().collect();
    let mut matches = 0;
    for window in trees.windows(11) {
        let is_selected_if = ident_is(&window[0], "if")
            && ident_is(&window[1], condition_variable)
            && punct_is(&window[2], '=')
            && punct_is(&window[3], '=')
            && ident_is(&window[4], "RecordingBackend")
            && punct_is(&window[5], ':')
            && punct_is(&window[6], ':')
            && ident_is(&window[7], condition_variant)
            && brace_group(&window[8]).is_some()
            && ident_is(&window[9], "else")
            && brace_group(&window[10]).is_some();
        if !is_selected_if {
            continue;
        }
        let group = match branch {
            IfBranch::Then => brace_group(&window[8]),
            IfBranch::Else => brace_group(&window[10]),
        }
        .expect("matched branch has a brace-delimited body");
        let expression =
            syn::parse2::<syn::ExprBlock>(TokenStream::from(TokenTree::Group(group.clone())))
                .expect("parse selected macro branch as Rust block");
        let mut calls = NestedCallVisitor {
            function,
            argument_function,
            matches: 0,
        };
        syn::visit::Visit::visit_block(&mut calls, &expression.block);
        matches += calls.matches;
    }
    for tree in trees {
        if let TokenTree::Group(group) = tree {
            matches += count_macro_if_branch_calls(
                group.stream(),
                condition_variable,
                condition_variant,
                branch,
                function,
                argument_function,
            );
        }
    }
    matches
}

impl<'ast> syn::visit::Visit<'ast> for NestedCallVisitor<'_> {
    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        let matches_outer =
            expr_path(&call.func).is_some_and(|path| path_ends_with(path, self.function));
        let matches_argument = call.args.first().is_some_and(|argument| {
            let syn::Expr::Call(argument_call) = argument else {
                return false;
            };
            expr_path(&argument_call.func)
                .is_some_and(|path| path_ends_with(path, self.argument_function))
        });
        if matches_outer && matches_argument {
            self.matches += 1;
        }
        syn::visit::visit_expr_call(self, call);
    }
}

impl<'ast> syn::visit::Visit<'ast> for SurfaceEvidenceVisitor<'_> {
    fn visit_item_macro(&mut self, item: &'ast syn::ItemMacro) {
        if let SurfaceEvidence::IfBranchCall {
            condition_variable,
            condition_variant,
            branch,
            function,
            argument_function,
        } = self.evidence
        {
            self.matches += count_macro_if_branch_calls(
                item.mac.tokens.clone(),
                condition_variable,
                condition_variant,
                *branch,
                function,
                argument_function,
            );
        }
        syn::visit::visit_item_macro(self, item);
    }

    fn visit_item_fn(&mut self, function: &'ast syn::ItemFn) {
        if let SurfaceEvidence::RustItem {
            kind: RustItemKind::Function,
            parent: None,
            name,
        } = self.evidence
        {
            if function.sig.ident == *name {
                self.matches += 1;
            }
        }
        syn::visit::visit_item_fn(self, function);
    }

    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        if let SurfaceEvidence::RustItem {
            kind: RustItemKind::Struct,
            parent: None,
            name,
        } = self.evidence
        {
            if item.ident == *name {
                self.matches += 1;
            }
        }
        syn::visit::visit_item_struct(self, item);
    }

    fn visit_item_trait(&mut self, item: &'ast syn::ItemTrait) {
        if let SurfaceEvidence::RustItem {
            kind: RustItemKind::TraitMethod,
            parent: Some(parent),
            name,
        } = self.evidence
        {
            if item.ident == *parent {
                self.matches += item
                    .items
                    .iter()
                    .filter(|trait_item| {
                        matches!(trait_item, syn::TraitItem::Fn(method) if method.sig.ident == *name)
                    })
                    .count();
            }
        }
        syn::visit::visit_item_trait(self, item);
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if let SurfaceEvidence::RustItem {
            kind: RustItemKind::ImplMethod,
            parent: Some(parent),
            name,
        } = self.evidence
        {
            if type_name(&item.self_ty).is_some_and(|ident| ident == *parent) {
                self.matches += item
                    .items
                    .iter()
                    .filter(|impl_item| {
                        matches!(impl_item, syn::ImplItem::Fn(method) if method.sig.ident == *name)
                    })
                    .count();
            }
        }
        syn::visit::visit_item_impl(self, item);
    }

    fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
        if let SurfaceEvidence::RustItem {
            kind: RustItemKind::EnumVariant,
            parent: Some(parent),
            name,
        } = self.evidence
        {
            if item.ident == *parent {
                self.matches +=
                    item.variants.iter().filter(|variant| variant.ident == *name).count();
            }
        }
        syn::visit::visit_item_enum(self, item);
    }

    fn visit_expr_method_call(&mut self, expression: &'ast syn::ExprMethodCall) {
        if let SurfaceEvidence::RestRoute {
            route,
            method,
            handler,
        } = self.evidence
        {
            if expression.method == "route" && expression.args.len() == 2 {
                let mut args = expression.args.iter();
                let route_matches = matches!(
                    args.next(),
                    Some(syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(value), .. }))
                        if value.value() == *route
                );
                let handler_matches = args.next().is_some_and(|argument| {
                    let syn::Expr::Call(call) = argument else {
                        return false;
                    };
                    expr_path(&call.func).is_some_and(|path| path_ends_with(path, method))
                        && call.args.len() == 1
                        && call
                            .args
                            .first()
                            .and_then(expr_path)
                            .is_some_and(|path| path_ends_with(path, handler))
                });
                if route_matches && handler_matches {
                    self.matches += 1;
                }
            }
        }
        syn::visit::visit_expr_method_call(self, expression);
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        if let SurfaceEvidence::MatchArmCall { variant, function } = self.evidence {
            let pattern_matches = match &arm.pat {
                syn::Pat::Path(path) => path_ends_with(&path.path, variant),
                _ => false,
            };
            if pattern_matches {
                struct CallVisitor<'a> {
                    function: &'a str,
                    matches: usize,
                }
                impl<'ast> syn::visit::Visit<'ast> for CallVisitor<'_> {
                    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
                        if expr_path(&call.func)
                            .is_some_and(|path| path_ends_with(path, self.function))
                        {
                            self.matches += 1;
                        }
                        syn::visit::visit_expr_call(self, call);
                    }
                }
                let mut calls = CallVisitor {
                    function,
                    matches: 0,
                };
                syn::visit::Visit::visit_expr(&mut calls, &arm.body);
                if calls.matches == 1 {
                    self.matches += 1;
                }
            }
        }
        syn::visit::visit_arm(self, arm);
    }

    fn visit_expr_if(&mut self, expression: &'ast syn::ExprIf) {
        if let SurfaceEvidence::IfBranchCall {
            condition_variable,
            condition_variant,
            branch,
            function,
            argument_function,
        } = self.evidence
        {
            if expression_is_variant_comparison(
                &expression.cond,
                condition_variable,
                condition_variant,
            ) {
                let mut calls = NestedCallVisitor {
                    function,
                    argument_function,
                    matches: 0,
                };
                match branch {
                    IfBranch::Then => {
                        syn::visit::Visit::visit_block(&mut calls, &expression.then_branch);
                    }
                    IfBranch::Else => {
                        if let Some((_, else_branch)) = &expression.else_branch {
                            syn::visit::Visit::visit_expr(&mut calls, else_branch);
                        }
                    }
                }
                self.matches += calls.matches;
            }
        }
        syn::visit::visit_expr_if(self, expression);
    }
}

fn count_surface_evidence(contents: &str, evidence: &SurfaceEvidence) -> usize {
    let syntax = syn::parse_file(contents).expect("parse surface source as Rust");
    let mut visitor = SurfaceEvidenceVisitor {
        evidence,
        matches: 0,
    };
    syn::visit::Visit::visit_file(&mut visitor, &syntax);
    visitor.matches
}

fn acceptance_ids(path: &Path, section: &str, prefix: &str) -> HashSet<String> {
    let document = fs::read_to_string(path).expect("read governing specification");
    let heading = format!("## {section}. Acceptance invariants");
    let body = document
        .split_once(&heading)
        .unwrap_or_else(|| panic!("missing heading {heading} in {}", path.display()))
        .1
        .split("\n## ")
        .next()
        .expect("acceptance section body");
    let ordinal = Regex::new(r"(?m)^(\d+)\. ").expect("valid ordinal regex");
    ordinal
        .captures_iter(body)
        .map(|capture| format!("{prefix}-{section}.{}", &capture[1]))
        .collect()
}

fn file_sha256(path: &Path) -> String {
    format!(
        "{:x}",
        Sha256::digest(fs::read(path).expect("read file for hashing"))
    )
}

/// @tag session-supervision
/// @spec specs/Agent-Session-Supervision.md#14-acceptance-invariants
/// @spec specs/Privileged-Session-Prerequisites.md#8-acceptance-invariants
#[test]
fn test_session_supervision_spec_traceability_complete() {
    let log = unique_log("test_session_supervision_spec_traceability_complete");
    let root = repository_root();
    let ass = acceptance_ids(
        &root.join("specs/Agent-Session-Supervision.md"),
        "14",
        "ASS",
    );
    let psp = acceptance_ids(
        &root.join("specs/Privileged-Session-Prerequisites.md"),
        "8",
        "PSP",
    );
    assert_eq!(
        ass.len(),
        14,
        "Agent Session Supervision invariant drift; log={}",
        log.display()
    );
    assert_eq!(
        psp.len(),
        10,
        "privileged prerequisite invariant drift; log={}",
        log.display()
    );
    let expected: HashSet<_> = ass.union(&psp).cloned().collect();
    let milestone_document = source(&root, "milestones/Agent-Session-Supervision.milestones.org");
    let registry = parse_milestone_verification_registry(&milestone_document)
        .unwrap_or_else(|error| panic!("invalid verification registry: {error:?}"));
    validate_requirement_manifest(REQUIREMENT_TEST_MANIFEST, &expected, &registry).unwrap_or_else(
        |error| {
            panic!(
                "invalid live requirement manifest: {error:?}; log={}",
                log.display()
            )
        },
    );

    for mapping in REQUIREMENT_TEST_MANIFEST {
        let prefix = if mapping.specification_path.ends_with("Agent-Session-Supervision.md") {
            "ASS"
        } else if mapping.specification_path.ends_with("Privileged-Session-Prerequisites.md") {
            "PSP"
        } else {
            panic!(
                "unrecognized requirement source {}; log={}",
                mapping.specification_path,
                log.display()
            );
        };
        assert_eq!(
            mapping.requirement_id,
            format!("{prefix}-{}.{}", mapping.section, mapping.invariant_ordinal),
            "requirement identity/source drift; log={}",
            log.display()
        );
        assert!(root.join(mapping.specification_path).is_file());
    }

    let missing = &REQUIREMENT_TEST_MANIFEST[..REQUIREMENT_TEST_MANIFEST.len() - 1];
    assert!(matches!(
        validate_requirement_manifest(missing, &expected, &registry),
        Err(RequirementValidationError::MissingRequirement(_))
    ));

    let mut stale_expected = expected.clone();
    stale_expected.remove("ASS-14.1");
    assert!(matches!(
        validate_requirement_manifest(REQUIREMENT_TEST_MANIFEST, &stale_expected, &registry),
        Err(RequirementValidationError::StaleRequirement(id)) if id == "ASS-14.1"
    ));

    let mut duplicate_requirement = REQUIREMENT_TEST_MANIFEST.to_vec();
    let mut duplicate = duplicate_requirement[0];
    duplicate.owner = RequirementOwner {
        test_name: "test_duplicate_requirement_control",
        status: RequirementOwnerStatus::Planned,
    };
    duplicate_requirement.push(duplicate);
    assert!(matches!(
        validate_requirement_manifest(&duplicate_requirement, &expected, &registry),
        Err(RequirementValidationError::DuplicateRequirement(id)) if id == "ASS-14.1"
    ));

    let mut duplicate_owner = REQUIREMENT_TEST_MANIFEST.to_vec();
    duplicate_owner[1].owner = duplicate_owner[0].owner;
    assert!(matches!(
        validate_requirement_manifest(&duplicate_owner, &expected, &registry),
        Err(RequirementValidationError::DuplicateOwner(_))
    ));

    let mut invalid_owner = REQUIREMENT_TEST_MANIFEST.to_vec();
    invalid_owner[0].owner = RequirementOwner {
        test_name: "not_a_test_owner",
        status: RequirementOwnerStatus::Planned,
    };
    assert!(matches!(
        validate_requirement_manifest(&invalid_owner, &expected, &registry),
        Err(RequirementValidationError::InvalidOwner(owner)) if owner == "not_a_test_owner"
    ));

    let owner = REQUIREMENT_TEST_MANIFEST[0].owner.test_name;
    let missing_registry_owner: Vec<_> =
        registry.iter().filter(|entry| entry.test_name != owner).cloned().collect();
    assert!(matches!(
        validate_requirement_manifest(
            REQUIREMENT_TEST_MANIFEST,
            &expected,
            &missing_registry_owner
        ),
        Err(RequirementValidationError::MissingRegisteredOwner(name)) if name == owner
    ));

    let mut duplicate_registry_owner = registry.clone();
    duplicate_registry_owner.push(
        registry
            .iter()
            .find(|entry| entry.test_name == owner)
            .expect("registered manifest owner")
            .clone(),
    );
    assert!(matches!(
        validate_requirement_manifest(
            REQUIREMENT_TEST_MANIFEST,
            &expected,
            &duplicate_registry_owner
        ),
        Err(RequirementValidationError::DuplicateRegisteredOwner(name)) if name == owner
    ));

    for (manifest_status, registry_status) in [
        (
            RequirementOwnerStatus::Planned,
            RequirementOwnerStatus::Passing,
        ),
        (
            RequirementOwnerStatus::Passing,
            RequirementOwnerStatus::Planned,
        ),
    ] {
        let mut status_manifest = REQUIREMENT_TEST_MANIFEST.to_vec();
        status_manifest[0].owner.status = manifest_status;
        let mut stale_status = registry.clone();
        stale_status
            .iter_mut()
            .find(|entry| entry.test_name == owner)
            .expect("registered manifest owner")
            .status = registry_status;
        assert!(matches!(
            validate_requirement_manifest(&status_manifest, &expected, &stale_status),
            Err(RequirementValidationError::OwnerStatusMismatch { test_name, .. })
                if test_name == owner
        ));
    }

    let malformed = "* Milestones\n** M0: Fixture\n*** Verification\n    - test_name: test_bad_status\n      status: ignored\n";
    assert!(matches!(
        parse_milestone_verification_registry(malformed),
        Err(RequirementValidationError::MalformedVerificationStatus { test_name, status })
            if test_name == "test_bad_status" && status == "ignored"
    ));

    let non_registry_mention =
        "*** Goal\n    - test_name: test_only_mentioned\n      status: pending\n";
    assert!(
        parse_milestone_verification_registry(non_registry_mention)
            .expect("non-registry mention is ignored")
            .is_empty()
    );
    append_log(
        &log,
        &format!(
            "status=passed ass={} psp={} mappings={} registered_tests={}",
            ass.len(),
            psp.len(),
            REQUIREMENT_TEST_MANIFEST.len(),
            registry.len()
        ),
    );
}

/// @tag session-supervision
/// @spec ah-lib/specs/Milestones-Files.md#verification-entry-properties
#[test]
fn test_session_supervision_verification_status_vocabulary() {
    let log = unique_log("test_session_supervision_verification_status_vocabulary");
    let fixture = |name: &str, status: &str| {
        format!(
            "* Milestones\n** M0: Fixture\n*** Verification\n    - test_name: {name}\n      status: {status}\n"
        )
    };
    let owner = REQUIREMENT_TEST_MANIFEST[0].owner.test_name;
    for (token, expected) in [
        ("pending", RequirementOwnerStatus::Planned),
        ("passing", RequirementOwnerStatus::Passing),
        ("passed", RequirementOwnerStatus::Passing),
        ("completed", RequirementOwnerStatus::Passing),
        ("done", RequirementOwnerStatus::Passing),
        ("failing", RequirementOwnerStatus::Failing),
        ("failed", RequirementOwnerStatus::Failing),
    ] {
        for suffix in [
            "",
            " 2026-09-08; evidence retained",
            "; annotation",
            ", annotation",
            ": annotation",
        ] {
            let status = format!("{token}{suffix}");
            let entries = parse_milestone_verification_registry(&fixture(owner, &status))
                .unwrap_or_else(|error| panic!("{status}: {error:?}; log={}", log.display()));
            assert_eq!(entries.len(), 1, "{status}; log={}", log.display());
            assert_eq!(
                entries[0].status,
                expected,
                "{status}; log={}",
                log.display()
            );
            append_log(&log, &format!("status={status:?} normalized={expected:?}"));
        }
    }
    for status in [
        "",
        "ignored",
        "unknown",
        "planned",
        "skipped",
        "unknown passing",
    ] {
        assert!(
            matches!(
                parse_milestone_verification_registry(&fixture(owner, status)),
                Err(RequirementValidationError::MalformedVerificationStatus { .. })
            ),
            "invalid status {status:?}; log={}",
            log.display()
        );
    }
    for name in [
        "e2e_real_agent",
        "smoke_startup",
        "verify_tooling",
        "just test-rust",
    ] {
        let entries = parse_milestone_verification_registry(&fixture(name, "passing"))
            .expect("governing format permits other verification categories");
        assert_eq!(entries[0].test_name, name);
    }

    let failed = parse_milestone_verification_registry(&fixture(owner, "failed; real evidence"))
        .expect("failed evidence is valid metadata");
    let expected_ids = HashSet::from([REQUIREMENT_TEST_MANIFEST[0].requirement_id.to_string()]);
    for manifest_status in [
        RequirementOwnerStatus::Planned,
        RequirementOwnerStatus::Passing,
        RequirementOwnerStatus::Failing,
    ] {
        let mut mapping = REQUIREMENT_TEST_MANIFEST[0];
        mapping.owner.status = manifest_status;
        assert!(
            matches!(
                validate_requirement_manifest(&[mapping], &expected_ids, &failed),
                Err(RequirementValidationError::FailingRegisteredOwner(name)) if name == owner
            ),
            "failed requirement cannot be blessed by {manifest_status:?}; log={}",
            log.display()
        );
    }
    let duplicate_status = fixture(owner, "failed\n      status: passing");
    assert!(matches!(
        parse_milestone_verification_registry(&duplicate_status),
        Err(RequirementValidationError::MalformedVerificationEntry(_))
    ));
    append_log(
        &log,
        "status=passed; vocabulary and failed-owner rejection preserved",
    );
}

/// @tag session-supervision
/// @spec ah-lib/specs/Milestones-Files.md#inline-document-structure
#[test]
fn test_session_supervision_verification_registry_org_scope() {
    let log = unique_log("test_session_supervision_verification_registry_org_scope");
    // The fixture registers its owner as `pending`, and validation requires the
    // manifest status to equal the registry status, so the fixture needs an
    // owner that the manifest still lists as planned.
    let mapping = *REQUIREMENT_TEST_MANIFEST
        .iter()
        .find(|mapping| mapping.owner.status == RequirementOwnerStatus::Planned)
        .expect("the manifest keeps at least one planned owner");
    let expected = HashSet::from([mapping.requirement_id.to_string()]);
    let entry = format!(
        "    - test_name: {}\n      status: pending\n",
        mapping.owner.test_name
    );
    let valid = format!("* Milestones\n** M0: Fixture\n*** Verification\n{entry}");
    for (label, document) in [
        ("unscoped", format!("*** Verification\n{entry}")),
        (
            "introduction",
            format!("* Introduction\n** M0: Example\n*** Verification\n{entry}"),
        ),
        (
            "after-execution",
            format!(
                "* Milestones\n** M0: Fixture\n*** Goal\nBody\n* Notes\n** M1: Example\n*** Verification\n{entry}"
            ),
        ),
        (
            "non-milestone",
            format!("* Milestones\n** Explanation\n*** Verification\n{entry}"),
        ),
        (
            "wrong-subtree",
            format!("* Milestones\n** M0: Fixture\n*** Goal\n**** Verification\n{entry}"),
        ),
        (
            "verification-child",
            format!("* Milestones\n** M0: Fixture\n*** Verification\n**** Example\n{entry}"),
        ),
        (
            "source-block",
            format!(
                "* Milestones\n** M0: Fixture\n*** Verification\n#+begin_src org\n{entry}#+end_src\n"
            ),
        ),
        (
            "example-block",
            format!(
                "* Milestones\n** M0: Fixture\n*** Verification\n#+begin_example\n{entry}#+end_example\n"
            ),
        ),
        (
            "nested-list",
            format!("* Milestones\n** M0: Fixture\n*** Verification\n  - Example only\n{entry}"),
        ),
    ] {
        let registry = parse_milestone_verification_registry(&document)
            .unwrap_or_else(|error| panic!("{label}: {error:?}; log={}", log.display()));
        assert!(
            registry.is_empty(),
            "fake {label} registry={registry:?}; log={}",
            log.display()
        );
        assert!(
            matches!(
                validate_requirement_manifest(&[mapping], &expected, &registry),
                Err(RequirementValidationError::MissingRegisteredOwner(_))
            ),
            "fake {label} cannot satisfy ownership; log={}",
            log.display()
        );
        append_log(&log, &format!("excluded={label}"));
    }
    let registry = parse_milestone_verification_registry(&valid).expect("real inline registry");
    assert_eq!(registry.len(), 1);
    validate_requirement_manifest(&[mapping], &expected, &registry)
        .expect("real owner satisfies registry");
    for ambiguous in [
        format!("* Milestones\n** M0: Empty\n*** Goal\nNo owner\n{valid}"),
        format!(
            "* Milestones\n** M0: Fixture\n*** Verification\nNo owner\n*** Verification\n{entry}"
        ),
    ] {
        assert!(
            matches!(
                parse_milestone_verification_registry(&ambiguous),
                Err(RequirementValidationError::AmbiguousVerificationRegistry(_))
            ),
            "ambiguous sections must not combine ownership evidence; log={}",
            log.display()
        );
    }
    let duplicate = format!("{valid}{entry}");
    let registry = parse_milestone_verification_registry(&duplicate)
        .expect("duplicates retained for validation");
    assert!(matches!(
        validate_requirement_manifest(&[mapping], &expected, &registry),
        Err(RequirementValidationError::DuplicateRegisteredOwner(_))
    ));
    append_log(
        &log,
        "status=passed; only authoritative Org list items satisfy ownership",
    );
}

/// @tag session-supervision
/// @spec specs/Public/Agent-Session-Supervision.md#6-agent-specific-recovery-capability
#[test]
fn test_session_supervision_surface_and_agent_inventory_exhaustive() {
    let log = unique_log("test_session_supervision_surface_and_agent_inventory_exhaustive");
    let root = repository_root();
    validate_surface_inventory(SESSION_SURFACE_INVENTORY).unwrap_or_else(|error| {
        panic!("surface inventory invalid: {error}; log={}", log.display())
    });
    validate_agent_inventory(AGENT_RECOVERY_INVENTORY)
        .unwrap_or_else(|error| panic!("agent inventory invalid: {error}; log={}", log.display()));

    assert_eq!(SESSION_SURFACE_INVENTORY.len(), SessionSurface::ALL.len());
    for entry in SESSION_SURFACE_INVENTORY {
        let contents = source(&root, entry.source_path);
        assert_eq!(
            count_surface_evidence(&contents, &entry.evidence),
            1,
            "semantic surface evidence {:?} missing or ambiguous in {}; log={}",
            entry.evidence,
            entry.source_path,
            log.display()
        );
        assert_eq!(entry.coordinator_path, COMMON_COORDINATOR_PATH);
    }
    assert_eq!(AGENT_RECOVERY_INVENTORY.len(), AgentSoftware::all().len());
    assert!(
        AGENT_RECOVERY_INVENTORY.iter().all(|entry| match entry.evidence {
            CapabilityEvidence::Unproven => true,
            CapabilityEvidence::Supported { evidence_test, .. } =>
                evidence_test == "test_session_supervision_native_resume_history_matrix",
        }),
        "support is claimed only with the M2 real-agent evidence, the native resume history \
         matrix"
    );
    for alias in AgentSoftware::canonical_aliases() {
        let spelling = match alias.match_rule {
            AgentSoftwareAliasMatch::Exact => alias.alias.to_ascii_uppercase(),
            AgentSoftwareAliasMatch::Normalized => alias.alias.to_string(),
        };
        assert_eq!(
            AgentSoftware::from_str_flexible(&spelling),
            Some(alias.software),
            "canonical alias drift for {}; log={}",
            alias.alias,
            log.display()
        );
    }

    let mut missing_surface = SESSION_SURFACE_INVENTORY.to_vec();
    missing_surface.pop();
    assert!(validate_surface_inventory(&missing_surface).is_err());
    let mut duplicate_surface = SESSION_SURFACE_INVENTORY.to_vec();
    duplicate_surface.push(SESSION_SURFACE_INVENTORY[0]);
    assert!(validate_surface_inventory(&duplicate_surface).is_err());
    let mut competing_owner = SESSION_SURFACE_INVENTORY.to_vec();
    competing_owner[0].coordinator_path = "legacy::SurfaceOwnedCoordinator";
    assert!(
        validate_surface_inventory(&competing_owner)
            .expect_err("competing coordinator must fail")
            .contains("competing coordinator")
    );

    let mut missing_agent = AGENT_RECOVERY_INVENTORY.to_vec();
    missing_agent.pop();
    assert!(validate_agent_inventory(&missing_agent).is_err());
    let mut duplicate_agent = AGENT_RECOVERY_INVENTORY.to_vec();
    duplicate_agent.push(AGENT_RECOVERY_INVENTORY[0]);
    assert!(validate_agent_inventory(&duplicate_agent).is_err());
    let mut implicit_support = AGENT_RECOVERY_INVENTORY.to_vec();
    implicit_support[0].evidence = CapabilityEvidence::Supported {
        capability_key: "",
        evidence_test: "",
    };
    assert!(
        validate_agent_inventory(&implicit_support)
            .expect_err("implicit support must fail")
            .contains("implicit support")
    );
    append_log(
        &log,
        &format!(
            "status=passed surfaces={} agents={} aliases={}",
            SESSION_SURFACE_INVENTORY.len(),
            AGENT_RECOVERY_INVENTORY.len(),
            AgentSoftware::canonical_aliases().len()
        ),
    );
}

/// @tag session-supervision
/// @spec specs/Public/Agent-Session-Supervision.md#7-profile-transitions-and-forks
#[test]
fn test_session_supervision_existing_continuation_surface_inventory() {
    let log = unique_log("test_session_supervision_existing_continuation_surface_inventory");
    let root = repository_root();
    let required = [
        SessionSurface::RunningAgentSetModel,
        SessionSurface::RestSetModel,
        SessionSurface::SessionForker,
        SessionSurface::AgentSessionWriterRegistry,
        SessionSurface::SessionFileConvert,
        SessionSurface::RestBranch,
        SessionSurface::RestSessionBranch,
        SessionSurface::CliSessionBranch,
        SessionSurface::CliBranchFromSession,
        SessionSurface::AgentCommandSwitchOs,
        SessionSurface::SwitchOsOrchestrator,
    ];
    for &surface in &required {
        assert_eq!(
            SESSION_SURFACE_INVENTORY
                .iter()
                .filter(|entry| entry.surface == surface)
                .count(),
            1,
            "existing continuation seam must have one owner: {surface:?}; log={}",
            log.display()
        );
    }

    for &surface in &required {
        let entry = SESSION_SURFACE_INVENTORY
            .iter()
            .find(|entry| entry.surface == surface)
            .expect("registered continuation surface");
        assert_eq!(
            count_surface_evidence(&source(&root, entry.source_path), &entry.evidence),
            1,
            "continuation surface must have exact semantic source evidence: {surface:?}"
        );
    }
    let server = source(&root, "crates/ah-rest-server/src/server.rs");
    assert_eq!(
        count_surface_evidence(
            &server,
            &SurfaceEvidence::RestRoute {
                route: "/sessions/:id/fork",
                method: "post",
                handler: "fork_session",
            }
        ),
        0,
        "M0 must not add a competing fork route; log={}",
        log.display()
    );
    assert_eq!(
        SESSION_SURFACE_INVENTORY
            .iter()
            .map(|entry| entry.coordinator_path)
            .collect::<HashSet<_>>(),
        HashSet::from([COMMON_COORDINATOR_PATH])
    );
    append_log(
        &log,
        "status=passed existing_continuation_surfaces=11 competing_routes=0",
    );
}

/// @tag session-supervision
/// @spec specs/Public/Agent-Session-Supervision.md#13-verification-strategy
#[test]
fn test_session_supervision_current_behavior_characterizations() {
    let log = unique_log("test_session_supervision_current_behavior_characterizations");
    let root = repository_root();
    let expected: HashSet<_> = CurrentBehaviorKind::ALL.into_iter().collect();
    let actual: HashSet<_> =
        CURRENT_BEHAVIOR_CHARACTERIZATIONS.iter().map(|entry| entry.kind).collect();
    assert_eq!(actual, expected);
    for entry in CURRENT_BEHAVIOR_CHARACTERIZATIONS {
        let contents = source(&root, entry.fixture_file);
        let syntax = syn::parse_file(&contents).unwrap_or_else(|error| {
            panic!(
                "parse behavioral fixture {}: {error}; log={}",
                entry.fixture_file,
                log.display()
            )
        });
        assert_eq!(
            count_annotated_test_functions(&syntax.items, entry.fixture_test),
            1,
            "behavioral fixture {} must own exactly one annotated test {}; log={}",
            entry.fixture_file,
            entry.fixture_test,
            log.display()
        );
        assert!(!entry.fixture_test.trim().is_empty());
        for evidence in entry.production_evidence {
            assert_eq!(
                count_surface_evidence(&contents, evidence),
                1,
                "behavioral fixture {:?} must have exactly one typed production anchor {evidence:?}; log={}",
                entry.kind,
                log.display()
            );
        }
    }
    let direct = CURRENT_BEHAVIOR_CHARACTERIZATIONS
        .iter()
        .find(|entry| entry.kind == CurrentBehaviorKind::DirectLauncherOwnership)
        .expect("direct-launcher characterization");
    assert_eq!(
        direct.production_evidence.len(),
        2,
        "passthrough and full-recorder branches must both be anchored"
    );
    let reusable: Vec<_> = CURRENT_BEHAVIOR_CHARACTERIZATIONS
        .iter()
        .filter(|entry| entry.verdict == CurrentBehaviorVerdict::ReusableSeam)
        .map(|entry| entry.kind)
        .collect();
    assert_eq!(
        reusable,
        vec![CurrentBehaviorKind::NativeResumeMaterialization]
    );
    append_log(
        &log,
        "status=passed characterizations=5 reusable_seams=1 gaps=4",
    );
}

/// @tag session-supervision
/// @spec specs/Public/Agent-Session-Supervision.md#6-agent-specific-recovery-capability
#[test]
fn test_session_supervision_capability_output_is_generated() {
    let log = unique_log("test_session_supervision_capability_output_is_generated");
    let output = render_capability_report_markdown();
    assert!(output.contains("Generated from `ah_recovery_capability::registry()`"));
    assert_eq!(
        output.lines().filter(|line| line.starts_with("| ")).count(),
        AgentSoftware::all().len() + 1
    );
    for software in AgentSoftware::all() {
        assert!(output.contains(&format!(
            "| {} | `{}` |",
            software.display_name(),
            software.cli_arg()
        )));
    }
    append_log(
        &log,
        &format!(
            "status=passed bytes={} rows={}",
            output.len(),
            AgentSoftware::all().len()
        ),
    );
}

/// @tag session-supervision
/// @spec specs/Public/Agent-Session-Supervision.md#12-formal-failure-model-and-assurance-contract
#[test]
fn test_session_supervision_tlc_model_and_negative_controls() {
    let log = unique_log("test_session_supervision_tlc_model_and_negative_controls");
    let root = repository_root();
    let formal = root.join("specs/Public/Formal/Agent-Session-Supervision");
    let model = source(
        &root,
        "specs/Public/Formal/Agent-Session-Supervision/AgentSessionSupervision.tla",
    );
    let fairness = model
        .split_once("OperationalFairness ==")
        .expect("operational fairness definition")
        .1
        .split_once("OperationalFairnessWithoutHealing ==")
        .expect("operational fairness boundary")
        .0;
    assert!(!fairness.contains("MakeCompletionProofAvailable"));
    assert!(!fairness.contains("RequestAuthorizedTerminal"));
    assert!(!fairness.contains("ApprovePrerequisite"));
    assert!(fairness.contains("WF_allVars(ConfirmTerminal(obligation))"));
    assert!(fairness.contains("WF_allVars(FenceForTerminal(obligation, execution))"));
    assert!(!model.contains("EventuallyAllExistingObligationsClean"));
    assert!(model.contains("TerminalCleanupPending(obligation) ~> ObligationClean(obligation)"));
    assert!(model.contains("ForkDoesNotFenceParent"));
    assert!(model.contains("ExecutionIsExtant(execution) =="));
    assert!(model.contains("executionState[execution] \\in {\"running\", \"fenced\"}"));
    assert!(model.contains("AssignmentExtantExecutions(assignment)"));
    assert!(model.contains("ConfirmedAssignmentAbsenceHasNoExtantExecution"));
    let confirm_terminal = model
        .split_once("ConfirmTerminal(obligation) ==")
        .expect("terminal confirmation definition")
        .1
        .split_once("CrashExecution(execution) ==")
        .expect("terminal confirmation boundary")
        .0;
    assert!(confirm_terminal.contains("RunningExecutions(obligation) = {}"));
    assert!(!confirm_terminal.contains("ExtantExecutions(obligation) = {}"));
    let confirm_assignment_absent = model
        .split_once("ConfirmAssignmentAbsent(assignment) ==")
        .expect("assignment absence definition")
        .1
        .split_once("RetireAssignment(assignment) ==")
        .expect("assignment absence boundary")
        .0;
    assert!(confirm_assignment_absent.contains("AssignmentExtantExecutions(assignment) = {}"));
    let retire_assignment = model
        .split_once("RetireAssignment(assignment) ==")
        .expect("assignment retirement definition")
        .1
        .split_once("CleanupResource(obligation) ==")
        .expect("assignment retirement boundary")
        .0;
    assert!(retire_assignment.contains("AssignmentExtantExecutions(assignment) = {}"));
    let cleanup_resource = model
        .split_once("CleanupResource(obligation) ==")
        .expect("resource cleanup definition")
        .1
        .split_once("CoreNext ==")
        .expect("resource cleanup boundary")
        .0;
    assert!(cleanup_resource.contains("ExtantExecutions(obligation) = {}"));
    let post_fork_terminal = model
        .split_once("PostForkTerminalInit ==")
        .expect("post-fork terminal definition")
        .1
        .split_once("CommitResourceIntent(obligation) ==")
        .expect("post-fork terminal boundary")
        .0;
    assert!(post_fork_terminal.contains("THEN \"fenced\" ELSE \"absent\""));
    let fenced_cleanup_control = source(
        &root,
        "specs/Public/Formal/Agent-Session-Supervision/NegativeFencedExecutionCleanup.cfg",
    );
    assert!(fenced_cleanup_control.contains("EnforceExtantExecutionCleanup = FALSE"));
    assert!(fenced_cleanup_control.contains("ConfirmedAssignmentAbsenceHasNoExtantExecution"));
    let nix_devshell = source(&root, "nix/devshell.nix");
    assert!(nix_devshell.contains("tlaplus/releases/download/v1.7.2/tla2tools.jar"));
    assert!(nix_devshell.contains("pkgs.jre_headless"));
    assert!(nix_devshell.contains("export AH_TLA2TOOLS_JAR"));
    // No Windows provisioning assertion: the port (268073246) deliberately
    // did not carry the Windows DIY provisioning half — upstream deleted
    // env.ps1 and the DIY system in c1eb1c9c8, and
    // scripts/windows-devenv/toolchain-versions.env is now a residual-pins
    // file whose header forbids new tool pins ("add a package instead").
    // Windows TLA+ provisioning follows the repro-package campaign;
    // until it lands, the suite below runs where AH_TLA2TOOLS_JAR is
    // provided (the nix devShell above) and fails closed elsewhere via
    // the runner's required_path_from_env.
    let configured: HashSet<_> = fs::read_dir(&formal)
        .expect("read formal-model directory")
        .map(|entry| entry.expect("read formal-model entry").path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "cfg"))
        .map(|path| path.file_name().expect("config filename").to_string_lossy().into_owned())
        .collect();
    let registered: HashSet<_> =
        ModelSuite::CASES.iter().map(|case| case.config.to_string()).collect();
    assert_eq!(
        registered,
        configured,
        "unregistered TLC configuration; log={}",
        log.display()
    );
    assert_eq!(ModelSuite::CASES.len(), 20);
    assert_eq!(
        ModelSuite::CASES
            .iter()
            .filter(|case| case.expected == ExpectedModelOutcome::Success)
            .count(),
        5
    );
    assert_eq!(
        ModelSuite::CASES
            .iter()
            .filter(|case| {
                matches!(
                    case.expected,
                    ExpectedModelOutcome::InvariantViolation { .. }
                        | ExpectedModelOutcome::TemporalViolation { .. }
                )
            })
            .count(),
        15
    );

    let report = run_model_suite(&root, None)
        .unwrap_or_else(|error| panic!("formal suite failed: {error:#}; log={}", log.display()));
    assert_eq!(report.tla2tools_version, TLA2TOOLS_VERSION);
    assert_eq!(report.tla2tools_sha256, TLA2TOOLS_SHA256);
    assert_eq!(
        report.model_sha256,
        file_sha256(&formal.join("AgentSessionSupervision.tla"))
    );
    assert_eq!(report.cases.len(), ModelSuite::CASES.len());
    assert!(report.evidence_root.starts_with(std::env::temp_dir()));
    assert!(report.evidence_root.join("model-check-report.json").is_file());
    for case in &report.cases {
        assert!(case.log_path.is_file());
        assert_eq!(case.config_sha256, file_sha256(&formal.join(&case.config)));
        if case.observed_outcome == "success" {
            assert!(case.generated_states.is_some_and(|states| states > 0));
            assert!(case.distinct_states.is_some_and(|states| states > 0));
        } else {
            assert!(
                case.observed_outcome.starts_with("expected invariant violation:")
                    || case.observed_outcome.starts_with("expected temporal violation:")
            );
        }
    }
    append_log(
        &log,
        &format!(
            "status=passed cases={} evidence={}",
            report.cases.len(),
            report.evidence_root.display()
        ),
    );
}

/// @tag session-supervision
/// @spec specs/Public/Agent-Session-Supervision.md#12-formal-failure-model-and-assurance-contract
#[cfg(windows)]
#[test]
fn test_session_supervision_windows_atomic_tool_cache_publication() {
    use ah_process_output::ReliableOutput;
    let log = unique_log("test_session_supervision_windows_atomic_tool_cache_publication");
    let root = repository_root();
    // Windows PowerShell 5.1 does not populate `$PSScriptRoot` when `-File`
    // receives Rust's verbatim `\\?\` canonical-path form.
    let root_text = root.to_string_lossy();
    let invocation_root =
        PathBuf::from(root_text.strip_prefix(r"\\?\").unwrap_or(root_text.as_ref()));
    let harness = invocation_root.join("scripts/windows-devenv/test-atomic-tool-cache.ps1");
    let harness_log_root = invocation_root.join("target/test-logs/windows-devenv");
    let sync = source(&root, "scripts/windows-devenv/windows-diy-sync.ps1");
    let publisher = source(&root, "scripts/windows-devenv/atomic-tool-cache.ps1");
    let validator = source(&root, "scripts/windows-devenv/native-tool-validation.ps1");
    let harness_source = source(&root, "scripts/windows-devenv/test-atomic-tool-cache.ps1");
    assert!(sync.contains("atomic-tool-cache.ps1"));
    assert!(sync.contains("Assert-JavaToolCachePayload"));
    assert_eq!(sync.matches("Publish-AtomicToolCacheDirectory").count(), 2);
    assert!(!sync.contains("if ($javaDir) { Ensure-Dir $javaDir }"));
    assert!(!sync.contains("if ($tla2toolsDir) { Ensure-Dir $tla2toolsDir }"));
    assert!(publisher.contains(".$Leaf.publish.lock"));
    assert!(publisher.contains("[IO.FileShare]::None"));
    assert!(harness_source.contains("second process remains blocked"));
    assert!(harness_source.contains("crash after old-final quarantine"));
    assert!(harness_source.contains("crash after new-final publication"));
    for required_java_path in [
        "bin\\java.exe",
        "release",
        "lib\\modules",
        "bin\\server\\jvm.dll",
    ] {
        assert!(validator.contains(required_java_path));
    }
    let output = Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&harness)
        .arg("-LogRoot")
        .arg(&harness_log_root)
        .reliable_output()
        .unwrap_or_else(|error| {
            panic!(
                "launch atomic-cache harness: {error}; log={}",
                log.display()
            )
        });
    append_log(
        &log,
        &format!(
            "exit={:?}\nstdout={}\nstderr={}",
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    );
    assert!(
        output.status.success(),
        "atomic-cache harness failed; log={} bytes={}",
        log.display(),
        fs::metadata(&log).map_or(0, |metadata| metadata.len())
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("atomic tool-cache harness passed"),
        "atomic-cache harness omitted success evidence; log={}",
        log.display()
    );
}
