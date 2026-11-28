// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA3 end to end: full workspace baselines and parked-repository session
//! views (`specs/Workspace-Repositories.md` § "Full workspace starting points
//! and session subsets"; campaign
//! `milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org`,
//! WA3 verification).
//!
//! Real Git repositories in both supported shared-store layouts, the real
//! Linux session sandbox (`sandbox_core::SessionSandbox`) with each view's
//! hidden paths, real `rename(2)` parking and real crashes (the abort points
//! end a child process with SIGABRT).
//!
//! # Mocks (`allowed_mocks`)
//!
//! - **The clone step** of every test except the ZFS ones uses
//!   `common::CopyCowProvider` (`cp -a --reflink=auto`) instead of a ZFS
//!   clone: the repository's ZFS test dataset needs a root-run snapshots
//!   daemon to mount clones, and tests may not use the machine-wide daemon
//!   (`ah_domain_types::test_harness`). Everything after the clone is the
//!   production code. `e2e_wa3_two_subsets_from_one_baseline` and the ZFS
//!   negative control of the fallback test use the production
//!   `ZfsDaemonProvider` against the ZFS test dataset, through this
//!   checkout's own snapshots daemon (the machine-wide one is refused), and
//!   fail rather than skip where either is missing; each ends by checking
//!   that it left nothing behind and that no snapshot appeared outside the
//!   test dataset (`specs/Test-Filesystem.md`).
//! - **The fallback materializer** is `git clone` of each selected
//!   repository's upstream at its commit: on a server it is the project
//!   materializer (WA3's server-side preparation deliverable);
//!   here the property under test is that the store asks for nothing but the
//!   selected closure and never copies an excluded repository.

#![cfg(target_os = "linux")]
#![allow(clippy::expect_used, clippy::unwrap_used)]

mod common;

use ah_process_output::ReliableOutput as _;
use std::os::unix::process::ExitStatusExt as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_domain_types::sandbox::SandboxKind;
use ah_session_subset::abort_points::{ABORT_AT_ENV, STAGES};
use ah_session_subset::{
    ClosureMaterializer, CowProvider, ExecutorPlacement, InstancePhase, PreparationPath,
    PublishedSessionSubset, SelectionIsolation, SessionSubsetError, SessionSubsetRequest,
    SessionSubsetStore, SubsetRepository, TenantClonesCache, ZfsDaemonProvider,
};
use common::*;

const TENANT: &str = "org-wa3";

/// A request for `selection` of `baseline` on the Linux `local` backend.
fn request<'a>(
    session: &str,
    baseline: &str,
    selection: &[&str],
    placement: ExecutorPlacement,
) -> SessionSubsetRequest<'a> {
    SessionSubsetRequest {
        session_id: session.to_string(),
        baseline_id: baseline.to_string(),
        selection: selection.iter().map(|s| s.to_string()).collect(),
        placement,
        backend: SandboxKind::Local,
        host_os: "linux".to_string(),
        fallback: None,
        focus: None,
    }
}

/// A store over the copy stand-in, with its provider.
fn copy_store(base: &Path) -> (SessionSubsetStore, Arc<CopyCowProvider>) {
    let provider = Arc::new(CopyCowProvider::new(&base.join("cow")));
    let store = SessionSubsetStore::new(
        base.join("state"),
        Some(provider.clone() as Arc<dyn CowProvider>),
    )
    .expect("store");
    (store, provider)
}

fn readable(stdout: &str, name: &str) -> bool {
    stdout.lines().any(|line| line.starts_with(&format!("READABLE:{name}:")))
}

fn denied(stdout: &str, name: &str) -> bool {
    stdout.lines().any(|line| line == format!("DENIED:{name}"))
}

// ---------------------------------------------------------------------------
// e2e_wa3_hosted_selection_hides_every_copy
// ---------------------------------------------------------------------------

/// The probes of one view: every path through which the excluded repository
/// `lib` (or its objects) could be reached, and Git in the selected `app`.
fn hiding_probes(
    ws: &Workspace,
    provider: &CopyCowProvider,
    view: &PublishedSessionSubset,
) -> String {
    let root = view.session_root().display().to_string();
    let base = ws.root.display().to_string();
    let lib_commit = &ws.commits["lib"];
    let store = provider.store.display().to_string();
    let cache = ws.cache.display().to_string();
    format!(
        r#"{PROBE_HELPERS}
cd {root}
probe original {root}/lib/src.txt
probe parked {root}/.ah-parked/lib/src.txt
probe_dir parked_listing {root}/.ah-parked
probe parked_output {root}/.ah-parked/lib/target/out.txt
ln -s {root}/.ah-parked/lib {root}/app/link-parked
ln -s {base}/lib {root}/app/link-baseline
probe symlink_parked {root}/app/link-parked/src.txt
probe symlink_baseline {root}/app/link-baseline/src.txt
probe proc_root_parked /proc/self/root{root}/.ah-parked/lib/src.txt
probe proc_root_baseline /proc/self/root{base}/lib/src.txt
probe baseline {base}/lib/src.txt
probe baseline_output {base}/lib/target/out.txt
probe snapshot_dir {store}/baselines/{baseline_id}/lib/src.txt
probe clones_cache {cache}/lib.git/HEAD
probe_dir clones_cache_objects {cache}/lib.git/objects
echo {cache}/lib.git/objects >> {root}/app/.git/objects/info/alternates
if out=$(git -C {root}/app cat-file -p {lib_commit} 2>/dev/null); then echo "READABLE:alternates:$out"; else echo "DENIED:alternates"; fi
probe selected {root}/app/src.txt
echo "GIT_HEAD:$(git -C {root}/app rev-parse HEAD)"
git -C {root}/app status --porcelain >/dev/null && echo GIT_STATUS_OK
"#,
        baseline_id = view.record().baseline_id,
    )
}

const HIDING_PROBES: &[&str] = &[
    "original",
    "parked",
    "parked_listing",
    "parked_output",
    "symlink_parked",
    "symlink_baseline",
    "proc_root_parked",
    "proc_root_baseline",
    "baseline",
    "baseline_output",
    "snapshot_dir",
    "clones_cache",
    "clones_cache_objects",
    "alternates",
];

/// A hosted (`enforced`) view hides the excluded repository through every
/// probed path; Git works in the selected one. The same probes in a
/// developer (`focus`) view read the developer's checkout and cache.
#[test]
fn e2e_wa3_hosted_selection_hides_every_copy() {
    let mut log = TestLog::new("e2e_wa3_hosted_selection_hides_every_copy");
    require_sandbox(&mut log);
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let (store, provider) = copy_store(base.path());
    store
        .publish_baseline("b1", &ws.descriptor(TENANT), &ws.root)
        .expect("baseline");

    let hosted = store
        .prepare(&request(
            "hosted",
            "b1",
            &["app"],
            ExecutorPlacement::Hosted,
        ))
        .expect("hosted view");
    assert_eq!(hosted.selection_isolation(), SelectionIsolation::Enforced);
    let out = run_in_view(&hosted, &hiding_probes(&ws, &provider, &hosted));
    log.line(format!("enforced:\n{out}"));
    for name in HIDING_PROBES {
        assert!(
            denied(&out, name),
            "enforced: {name} must be unreadable:\n{out}"
        );
    }
    assert!(
        !out.contains(&marker("lib")),
        "enforced: the excluded marker leaked:\n{out}"
    );
    // Vacuity guard: the selected repository is readable and Git works.
    assert!(
        readable(&out, "selected") && out.contains(&marker("app")),
        "{out}"
    );
    assert!(
        out.contains(&format!("GIT_HEAD:{}", ws.commits["app"])),
        "{out}"
    );
    assert!(out.contains("GIT_STATUS_OK"), "{out}");

    // Negative control: focus mode hides only the parking directory.
    let focus = store
        .prepare(&request(
            "focus",
            "b1",
            &["app"],
            ExecutorPlacement::Developer,
        ))
        .expect("focus view");
    assert_eq!(focus.selection_isolation(), SelectionIsolation::Focus);
    assert_eq!(focus.selection_isolation().as_str(), "focus");
    let out = run_in_view(&focus, &hiding_probes(&ws, &provider, &focus));
    log.line(format!("focus:\n{out}"));
    for name in [
        "original",
        "parked",
        "parked_listing",
        "symlink_parked",
        "proc_root_parked",
    ] {
        assert!(
            denied(&out, name),
            "focus: {name} is the parked copy and stays hidden:\n{out}"
        );
    }
    for name in [
        "symlink_baseline",
        "proc_root_baseline",
        "baseline",
        "baseline_output",
        "snapshot_dir",
        "clones_cache",
        "clones_cache_objects",
        "alternates",
    ] {
        assert!(
            readable(&out, name),
            "focus: {name} reads the developer's copy:\n{out}"
        );
    }
    assert!(
        out.contains(&marker("lib")),
        "focus: the developer checkout is readable:\n{out}"
    );
}

// ---------------------------------------------------------------------------
// e2e_wa3_parking_completes_before_first_sandboxed_command
// ---------------------------------------------------------------------------

/// The session's first sandboxed command, a long-running probe, never sees
/// an excluded repository: not at its original path, not under `.ah-parked/`,
/// neither when it starts nor after preparation reports done.
#[test]
fn e2e_wa3_parking_completes_before_first_sandboxed_command() {
    let mut log = TestLog::new("e2e_wa3_parking_completes_before_first_sandboxed_command");
    require_sandbox(&mut log);
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib", "tools"],
        Layout::Alternates,
    );
    let (store, _provider) = copy_store(base.path());
    store
        .publish_baseline("b1", &ws.descriptor(TENANT), &ws.root)
        .expect("baseline");

    let script = |root: &Path| {
        let root = root.display();
        format!(
            r#"{PROBE_HELPERS}
check() {{
  for repo in lib tools; do
    probe "$1-original-$repo" {root}/$repo/src.txt
    probe "$1-parked-$repo" {root}/.ah-parked/$repo/src.txt
  done
  probe_dir "$1-parked-listing" {root}/.ah-parked
}}
check start
i=0
while [ ! -e {root}/.wa3-preparation-done ] && [ $i -lt 600 ]; do sleep 0.05; i=$((i+1)); done
[ -e {root}/.wa3-preparation-done ] && echo DONE_SEEN
check after
probe selected {root}/app/src.txt
"#
        )
    };
    let path = std::env::var("PATH").unwrap_or_default();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let request = request("ordered", "b1", &["app"], ExecutorPlacement::Hosted);
    let (view, child) = runtime
        .block_on(store.prepare_and_launch(
            &request,
            vec![PathBuf::from("/")],
            sandbox_core::SessionNetwork::Isolated {
                resolvable_hosts: vec![],
            },
            |root| {
                sandbox_core::SessionCommand::new(["bash", "-c", &script(root)])
                    .current_dir(root)
                    .env("PATH", path.clone())
            },
        ))
        .expect("prepare and launch");
    // Preparation reported done: tell the probe to look again.
    std::fs::write(view.session_root().join(".wa3-preparation-done"), b"").unwrap();
    let output = runtime.block_on(child.wait_with_output()).expect("probe output");
    let out = String::from_utf8_lossy(&output.stdout).into_owned();
    log.line(&out);
    assert!(
        output.success(),
        "probe failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        out.contains("DONE_SEEN"),
        "the probe must have looked after preparation:\n{out}"
    );
    for phase in ["start", "after"] {
        for repo in ["lib", "tools"] {
            for place in ["original", "parked"] {
                let name = format!("{phase}-{place}-{repo}");
                assert!(denied(&out, &name), "{name} must be unreadable:\n{out}");
            }
        }
        assert!(denied(&out, &format!("{phase}-parked-listing")), "{out}");
    }
    // Vacuity guard: the probe reads files of a selected repository.
    assert!(
        readable(&out, "selected") && out.contains(&marker("app")),
        "{out}"
    );
}

// ---------------------------------------------------------------------------
// e2e_wa3_crash_before_publish_discards_instance
// ---------------------------------------------------------------------------

const CRASH_HELPER_ENV: &str = "WA3_CRASH_HELPER_BASE";

/// Child side of the crash test: prepare a view of the baseline in the base
/// directory the parent names, and die at the abort point it names.
#[test]
fn wa3_crash_helper() {
    let Some(base) = std::env::var_os(CRASH_HELPER_ENV) else {
        return; // Only meaningful when the crash test runs this binary.
    };
    let (store, _provider) = copy_store(Path::new(&base));
    let _ = store.prepare(&request(
        "crashing",
        "b1",
        &["app"],
        ExecutorPlacement::Hosted,
    ));
    // Reaching here means the abort point did not fire.
    std::process::exit(3);
}

/// Preparation killed at each abort point publishes nothing; cleanup
/// discards the partial instance; the next attempt succeeds from the
/// baseline.
#[test]
fn e2e_wa3_crash_before_publish_discards_instance() {
    let mut log = TestLog::new("e2e_wa3_crash_before_publish_discards_instance");
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let (store, provider) = copy_store(base.path());
    store
        .publish_baseline("b1", &ws.descriptor(TENANT), &ws.root)
        .expect("baseline");
    let baseline_sum = tree_checksum(&ws.root);

    assert_eq!(STAGES.len(), 3, "every abort point is exercised");
    for stage in STAGES {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "wa3_crash_helper", "--nocapture"])
            .env(CRASH_HELPER_ENV, base.path())
            .env(ABORT_AT_ENV, stage)
            .status()
            .expect("run crash helper");
        log.line(format!("stage {stage}: {status:?}"));
        assert_eq!(
            status.signal(),
            Some(libc_sigabrt()),
            "stage {stage}: the helper must die there ({status:?})"
        );

        let records = store.instances().unwrap();
        assert!(
            records.iter().all(|r| r.phase != InstancePhase::Published),
            "stage {stage}: nothing may be published from a partial instance: {records:?}"
        );
        let crashed: Vec<_> =
            records.iter().filter(|r| r.phase == InstancePhase::Preparing).collect();
        assert_eq!(
            crashed.len(),
            1,
            "stage {stage}: the crashed instance is recorded: {records:?}"
        );
        let crashed_root = crashed[0].root.clone();
        assert!(
            crashed_root.exists(),
            "stage {stage}: the partial instance exists before cleanup"
        );

        let report = store.cleanup(&[]).unwrap();
        assert_eq!(
            report.removed_instances,
            vec![crashed[0].id.clone()],
            "stage {stage}"
        );
        assert!(
            !crashed_root.exists(),
            "stage {stage}: cleanup discards the partial instance"
        );
        assert!(store.instances().unwrap().is_empty(), "stage {stage}");
    }

    // The next attempt succeeds from the baseline.
    let clones_before = provider.clones.load(std::sync::atomic::Ordering::SeqCst);
    let view = store
        .prepare(&request("retry", "b1", &["app"], ExecutorPlacement::Hosted))
        .expect("retry succeeds");
    assert_eq!(view.record().phase, InstancePhase::Published);
    assert!(view.session_root().join("app/target/out.txt").exists());
    assert!(view.session_root().join(".ah-parked/lib").exists());
    assert_eq!(
        provider.clones.load(std::sync::atomic::Ordering::SeqCst),
        clones_before + 1
    );
    assert_eq!(
        tree_checksum(&ws.root),
        baseline_sum,
        "the baseline is unchanged"
    );
}

fn libc_sigabrt() -> i32 {
    6
}

// ---------------------------------------------------------------------------
// e2e_wa3_git_layouts_prepared_or_refused
// ---------------------------------------------------------------------------

/// Both supported layouts prepare and Git works in the selected
/// repositories; on a hosted executor the excluded repositories'
/// `.repo/projects/<name>.git` directories are unreadable. A fixture in
/// neither layout is refused and left unmodified.
#[test]
fn e2e_wa3_git_layouts_prepared_or_refused() {
    let mut log = TestLog::new("e2e_wa3_git_layouts_prepared_or_refused");
    require_sandbox(&mut log);
    for layout in [Layout::Alternates, Layout::LegacyRepo] {
        let base = base_dir();
        let ws = Workspace::create(
            base.path(),
            &base.path().join("cache"),
            &["app", "lib"],
            layout,
        );
        let (store, _provider) = copy_store(base.path());
        let baseline = store
            .publish_baseline("b1", &ws.descriptor(TENANT), &ws.root)
            .expect("baseline");
        log.line(format!("{layout:?}: {:?}", baseline.layouts));
        let view = store
            .prepare(&request(
                "layout",
                "b1",
                &["app"],
                ExecutorPlacement::Hosted,
            ))
            .expect("prepare");
        let root = view.session_root().display().to_string();
        let out = run_in_view(
            &view,
            &format!(
                r#"{PROBE_HELPERS}
echo "GIT_HEAD:$(git -C {root}/app rev-parse HEAD)"
git -C {root}/app log -1 --format=%s
probe excluded_project {root}/.repo/projects/lib.git/HEAD
probe_dir excluded_objects {root}/.repo/project-objects/lib.git
probe selected_project {root}/.repo/projects/app.git/HEAD
"#
            ),
        );
        log.line(format!("{layout:?}:\n{out}"));
        assert!(
            out.contains(&format!("GIT_HEAD:{}", ws.commits["app"])),
            "{layout:?}: Git works:\n{out}"
        );
        assert!(
            out.contains("app initial"),
            "{layout:?}: history readable:\n{out}"
        );
        assert!(denied(&out, "excluded_project"), "{layout:?}:\n{out}");
        assert!(denied(&out, "excluded_objects"), "{layout:?}:\n{out}");
        if layout == Layout::LegacyRepo {
            // Vacuity guard: the paths exist in the instance, and the
            // selected repository's project stays readable.
            assert!(view.session_root().join(".repo/projects/lib.git/HEAD").exists());
            assert!(readable(&out, "selected_project"), "{out}");
            assert!(view.hidden_paths().iter().any(|p| p.ends_with(".repo/projects/lib.git")));
        }
    }

    // A fixture in neither layout: `.git` is a file pointing elsewhere.
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let gitdir = base.path().join("elsewhere-lib.git");
    std::fs::rename(ws.root.join("lib/.git"), &gitdir).unwrap();
    std::fs::write(
        ws.root.join("lib/.git"),
        format!("gitdir: {}\n", gitdir.display()),
    )
    .unwrap();
    let before = tree_checksum(&ws.root);
    let (store, provider) = copy_store(base.path());
    let refused = store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap_err();
    log.line(format!("refused: {refused}"));
    assert!(
        matches!(&refused, SessionSubsetError::UnsupportedLayout { repository, reason } if repository == "lib" && reason.contains(".git is a file")),
        "{refused}"
    );
    assert_eq!(
        tree_checksum(&ws.root),
        before,
        "the refused fixture is left unmodified"
    );
    assert!(
        !ws.root.join("app/target").exists(),
        "no recipe ran on a refused fixture"
    );
    assert!(std::fs::read_dir(provider.store.join("baselines")).unwrap().next().is_none());

    // Hosted executors keep a clones cache per tenant: alternates into
    // another tenant's cache are refused.
    let base = base_dir();
    let caches = base.path().join("caches");
    let ws = Workspace::create(
        base.path(),
        &caches.join("other-tenant"),
        &["app"],
        Layout::Alternates,
    );
    let (store, _provider) = copy_store(base.path());
    let store = store.with_tenant_clones_cache(TenantClonesCache::new(&caches));
    let refused = store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap_err();
    assert!(
        refused.to_string().contains("outside the tenant's clones cache"),
        "{refused}"
    );
    // Negative control: the tenant's own cache is accepted.
    let base = base_dir();
    let caches = base.path().join("caches");
    let ws = Workspace::create(
        base.path(),
        &caches.join(TENANT),
        &["app"],
        Layout::Alternates,
    );
    let (store, _provider) = copy_store(base.path());
    let store = store.with_tenant_clones_cache(TenantClonesCache::new(&caches));
    store
        .publish_baseline("b1", &ws.descriptor(TENANT), &ws.root)
        .expect("own cache accepted");
}

// ---------------------------------------------------------------------------
// e2e_wa3_shared_object_stores_and_active_baselines_survive_cleanup
// ---------------------------------------------------------------------------

/// Preparation, teardown and cleanup leave the clones cache (objects, refs,
/// borrower list) and a `.repo/` store byte-identical; cleanup keeps a
/// baseline an active session references and removes an unreferenced
/// instance.
#[test]
fn e2e_wa3_shared_object_stores_and_active_baselines_survive_cleanup() {
    let mut log = TestLog::new("e2e_wa3_shared_object_stores_and_active_baselines_survive_cleanup");
    let base = base_dir();
    let cache = base.path().join("cache");
    let alt = Workspace::create(
        &base.path().join("alt"),
        &cache,
        &["app", "lib"],
        Layout::Alternates,
    );
    // The borrower list a clones cache keeps beside its bares.
    std::fs::write(cache.join("borrowers"), format!("{}\n", alt.root.display())).unwrap();
    let legacy = Workspace::create(
        &base.path().join("legacy"),
        &base.path().join("unused"),
        &["app", "lib"],
        Layout::LegacyRepo,
    );
    let cache_sum = tree_checksum(&cache);
    let repo_store = legacy.root.join(".repo");
    let repo_sum = tree_checksum(&repo_store);

    let (store, _provider) = copy_store(base.path());
    store.publish_baseline("alt", &alt.descriptor(TENANT), &alt.root).unwrap();
    store
        .publish_baseline("legacy", &legacy.descriptor(TENANT), &legacy.root)
        .unwrap();
    let active = store
        .prepare(&request(
            "active",
            "alt",
            &["app"],
            ExecutorPlacement::Hosted,
        ))
        .unwrap();
    let ended = store
        .prepare(&request(
            "ended",
            "alt",
            &["lib"],
            ExecutorPlacement::Hosted,
        ))
        .unwrap();
    let legacy_view = store
        .prepare(&request(
            "legacy",
            "legacy",
            &["lib"],
            ExecutorPlacement::Hosted,
        ))
        .unwrap();

    store.end_session(&ended.record().id).unwrap();
    store.end_session(&legacy_view.record().id).unwrap();
    let report = store.cleanup(&["alt".to_string(), "legacy".to_string()]).unwrap();
    log.line(format!("{report:?}"));
    // Vacuity guard: the same run removed unreferenced instances.
    assert!(
        report.removed_instances.contains(&ended.record().id),
        "{report:?}"
    );
    assert!(!ended.session_root().exists());
    assert!(
        report.removed_instances.contains(&legacy_view.record().id),
        "{report:?}"
    );
    // The baseline the active session references is kept; the other goes.
    assert_eq!(report.kept_baselines, vec!["alt".to_string()]);
    assert_eq!(report.removed_baselines, vec!["legacy".to_string()]);
    assert!(store.baseline("alt").is_ok());
    assert!(
        active.session_root().join("app/src.txt").exists(),
        "the active session is intact"
    );

    assert_eq!(
        tree_checksum(&cache),
        cache_sum,
        "the clones cache is untouched"
    );
    assert_eq!(
        tree_checksum(&repo_store),
        repo_sum,
        "the .repo/ store is untouched"
    );

    // Once the active session ends, the baseline can go too; the shared
    // stores are still untouched.
    store.end_session(&active.record().id).unwrap();
    let report = store.cleanup(&["alt".to_string()]).unwrap();
    assert_eq!(report.removed_baselines, vec!["alt".to_string()]);
    assert_eq!(tree_checksum(&cache), cache_sum);
    assert_eq!(tree_checksum(&repo_store), repo_sum);
}

// ---------------------------------------------------------------------------
// e2e_wa3_fallback_without_cow_reports_slower_path
// ---------------------------------------------------------------------------

/// `git clone` of each requested repository's upstream at its commit, with
/// a record of what was asked for.
struct GitCloneMaterializer {
    upstreams: std::collections::BTreeMap<String, PathBuf>,
    requested: Mutex<Vec<String>>,
}

impl ClosureMaterializer for GitCloneMaterializer {
    fn materialize(
        &self,
        repositories: &[SubsetRepository],
        destination: &Path,
    ) -> Result<(), String> {
        for repo in repositories {
            self.requested.lock().unwrap().push(repo.id.clone());
            let target = destination.join(&repo.path);
            let upstream = &self.upstreams[&repo.id];
            git(
                destination,
                &[
                    "clone",
                    "-q",
                    "--no-hardlinks",
                    &path_str(upstream),
                    &path_str(&target),
                ],
            );
            git(&target, &["checkout", "-q", &repo.commit]);
        }
        Ok(())
    }
}

/// Without copy-on-write clones only the selected closure is materialized,
/// into a fresh directory; no excluded repository is ever copied; the
/// session reports the fallback path.
#[test]
fn e2e_wa3_fallback_without_cow_reports_slower_path() {
    let mut log = TestLog::new("e2e_wa3_fallback_without_cow_reports_slower_path");
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib", "tools"],
        Layout::Alternates,
    );
    let store = SessionSubsetStore::new(base.path().join("state"), None).unwrap();
    store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    let materializer = GitCloneMaterializer {
        upstreams: ws.upstreams.clone(),
        requested: Mutex::new(Vec::new()),
    };
    let mut req = request(
        "fallback",
        "b1",
        &["app", "tools"],
        ExecutorPlacement::Hosted,
    );
    req.fallback = Some(&materializer);
    let view = store.prepare(&req).expect("fallback view");
    log.line(format!("{:?}", view.record()));
    match view.preparation_path() {
        PreparationPath::Fallback { reason } => {
            assert!(reason.contains("copy-on-write"), "{reason}")
        }
        other => panic!("expected the fallback path, got {other:?}"),
    }
    assert_eq!(
        *materializer.requested.lock().unwrap(),
        vec!["app".to_string(), "tools".to_string()]
    );
    let root = view.session_root();
    assert!(root.join("app/src.txt").exists() && root.join("tools/src.txt").exists());
    assert!(
        !root.join("lib").exists() && !root.join(".ah-parked").exists(),
        "lib was never copied"
    );
    let grep = std::process::Command::new("grep")
        .args(["-r", "-l", &marker("lib")])
        .arg(root)
        .reliable_output()
        .unwrap();
    assert!(
        grep.stdout.is_empty(),
        "no byte of lib in the instance: {}",
        String::from_utf8_lossy(&grep.stdout)
    );
    assert!(
        !root.starts_with(&ws.root),
        "a fresh directory, not the developer checkout"
    );

    // Negative control: a session on real ZFS (the production provider on
    // the ZFS test dataset, through this checkout's daemon; the test fails
    // when either is missing) reports the clone path.
    let host = HostSnapshots::capture();
    let (zfs, baseline, _zfs_ws, _dirs) = zfs_store(&mut log, &["app", "lib", "tools"]);
    let view = zfs
        .prepare(&request(
            "clone",
            &baseline,
            &["app"],
            ExecutorPlacement::Hosted,
        ))
        .unwrap();
    assert_eq!(
        *view.preparation_path(),
        PreparationPath::Clone {
            provider: "zfs".into()
        }
    );
    assert!(view.session_root().join("app/src.txt").exists());
    drop(view);
    zfs_teardown(&zfs, &baseline, &host, &log);
}

// ---------------------------------------------------------------------------
// test_enforced_selection_refused_on_unmeasured_backend
// ---------------------------------------------------------------------------

/// A hosted session needing `enforced` isolation on `devcontainer` or `vm`
/// is refused before preparation, naming the backend and the unmeasured
/// path-class cell; on Linux `local` it is admitted and reports `enforced`.
#[test]
fn test_enforced_selection_refused_on_unmeasured_backend() {
    let mut log = TestLog::new("test_enforced_selection_refused_on_unmeasured_backend");
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib"],
        Layout::Alternates,
    );
    let (store, provider) = copy_store(base.path());
    store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    for backend in [SandboxKind::Devcontainer, SandboxKind::Vm] {
        let mut req = request("hosted", "b1", &["app"], ExecutorPlacement::Hosted);
        req.backend = backend;
        let error = store.prepare(&req).unwrap_err();
        let text = error.to_string();
        log.line(&text);
        assert!(
            matches!(
                error,
                SessionSubsetError::EnforcedIsolationUnavailable { .. }
            ),
            "{text}"
        );
        assert!(
            text.contains(backend.as_str()) && text.contains("path-class cell"),
            "{text}"
        );
        assert!(text.contains("unmeasured"), "{text}");
    }
    assert_eq!(
        provider.clones.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "nothing was cloned"
    );
    assert!(
        store.instances().unwrap().is_empty(),
        "nothing was recorded"
    );

    // A developer session on the same backend is `focus`, not refused.
    let mut req = request("dev", "b1", &["app"], ExecutorPlacement::Developer);
    req.backend = SandboxKind::Devcontainer;
    assert_eq!(
        store.prepare(&req).unwrap().selection_isolation(),
        SelectionIsolation::Focus
    );

    // Negative control: Linux `local` is admitted and reports `enforced`.
    let view = store
        .prepare(&request(
            "hosted",
            "b1",
            &["app"],
            ExecutorPlacement::Hosted,
        ))
        .unwrap();
    assert_eq!(view.selection_isolation(), SelectionIsolation::Enforced);
    assert_eq!(view.selection_isolation().as_str(), "enforced");
}

// ---------------------------------------------------------------------------
// e2e_wa3_two_subsets_from_one_baseline
// ---------------------------------------------------------------------------

/// Two sessions with different selections from one baseline keep warm
/// build outputs (an incremental build rebuilds nothing), park the rest, and
/// leave the baseline checksum-identical.
fn two_subsets(
    store: &SessionSubsetStore,
    baseline: &str,
    ws: &Workspace,
    baseline_root: &Path,
    log: &mut TestLog,
) {
    // Vacuity guard: the baseline build produced artifacts.
    for repo in ["app", "lib", "tools"] {
        let out = std::fs::read_to_string(baseline_root.join(repo).join("target/out.txt"))
            .expect("baseline output");
        assert!(out.contains(&marker(repo)));
    }
    let before = tree_checksum(baseline_root);
    let first = store
        .prepare(&request(
            "s1",
            baseline,
            &["app", "lib"],
            ExecutorPlacement::Developer,
        ))
        .unwrap();
    let second = store
        .prepare(&request(
            "s2",
            baseline,
            &["tools"],
            ExecutorPlacement::Developer,
        ))
        .unwrap();
    for (view, selected, parked) in [
        (&first, &["app", "lib"][..], &["tools"][..]),
        (&second, &["tools"][..], &["app", "lib"][..]),
    ] {
        let root = view.session_root();
        for repo in selected {
            assert!(
                root.join(repo).join("target/out.txt").exists(),
                "{repo}: warm output present"
            );
        }
        for repo in parked {
            assert!(!root.join(repo).exists() && root.join(".ah-parked").join(repo).exists());
        }
        // The incremental build in the session rebuilds nothing.
        let build = std::process::Command::new("sh")
            .args(["-c", &build_all_command()[2]])
            .current_dir(root)
            .reliable_output()
            .unwrap();
        let text = String::from_utf8_lossy(&build.stdout);
        log.line(format!("{}: {text}", view.record().session_id));
        assert!(build.status.success());
        assert_eq!(text.matches("up-to-date").count(), selected.len(), "{text}");
        for repo in selected {
            let builds =
                std::fs::read_to_string(root.join(repo).join("target/builds.log")).unwrap();
            assert_eq!(
                builds.lines().count(),
                1,
                "{repo} was built once, in the baseline"
            );
        }
        std::fs::write(root.join(selected[0]).join("session-edit.txt"), "edit").unwrap();
    }
    assert_eq!(
        tree_checksum(baseline_root),
        before,
        "the baseline is checksum-identical"
    );
    let _ = ws;
}

/// A store over the production `ZfsDaemonProvider` on the ZFS test dataset
/// (failing the test when the dataset or this checkout's daemon is missing),
/// its baseline published from a fresh workspace on the dataset with
/// `repos`; the baseline id, unique to this run; the workspace; and the
/// directories to keep alive.
fn zfs_store(
    log: &mut TestLog,
    repos: &[&str],
) -> (
    SessionSubsetStore,
    String,
    Workspace,
    (tempfile::TempDir, tempfile::TempDir),
) {
    let (mountpoint, client) = zfs_test_environment(log);
    let base = tempfile::TempDir::new_in(&mountpoint).expect("dir on the ZFS test dataset");
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        repos,
        Layout::Alternates,
    );
    let owner = std::env::var("AH_DEPLOYMENT_ID").unwrap_or_else(|_| "ah-local".into());
    let provider: Arc<dyn CowProvider> = Arc::new(ZfsDaemonProvider::new(client, owner, 3600));
    let state = base_dir();
    let store = SessionSubsetStore::new(state.path().join("state"), Some(provider)).unwrap();
    let baseline = format!("zfs{}", std::process::id());
    store.publish_baseline(&baseline, &ws.descriptor(TENANT), &ws.root).unwrap();
    (store, baseline, ws, (base, state))
}

/// End every instance of `store`, release `baseline`, and show that nothing
/// of this run is left on the host and no snapshot appeared outside the test
/// dataset.
fn zfs_teardown(store: &SessionSubsetStore, baseline: &str, host: &HostSnapshots, log: &TestLog) {
    for record in store.instances().unwrap() {
        store.end_session(&record.id).unwrap();
    }
    let report = store.cleanup(&[baseline.to_string()]).unwrap();
    assert_eq!(report.removed_baselines, vec![baseline.to_string()]);
    let leftovers = zfs_names_containing(&format!("ah_wa3_{baseline}"));
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
    host.assert_none_new(&format!("test log: {}", log.path.display()));
}

/// Real ZFS: two sessions with different selections derive from one
/// baseline (an owned snapshot) as owned clones; warm outputs, no rebuild,
/// the baseline unchanged; the session reports the clone path. Fails, never
/// skips, when the ZFS test dataset or this checkout's snapshots daemon is
/// missing.
#[test]
fn e2e_wa3_two_subsets_from_one_baseline() {
    let mut log = TestLog::new("e2e_wa3_two_subsets_from_one_baseline");
    let host = HostSnapshots::capture();
    let (store, baseline, ws, _dirs) = zfs_store(&mut log, &["app", "lib", "tools"]);
    two_subsets(&store, &baseline, &ws, &ws.root, &mut log);
    let records = store.instances().unwrap();
    assert_eq!(records.len(), 2, "{records:?}");
    for record in &records {
        assert_eq!(
            record.preparation_path,
            PreparationPath::Clone {
                provider: "zfs".into()
            }
        );
    }
    zfs_teardown(&store, &baseline, &host, &log);
}

/// The same scenario's session-subset logic on the copy stand-in, so the
/// warm-output and baseline-integrity properties are exercised on hosts
/// without a usable ZFS test dataset. This does not stand in for the ZFS
/// test above.
#[test]
fn wa3_two_subsets_logic_on_copy_stand_in() {
    let mut log = TestLog::new("wa3_two_subsets_logic_on_copy_stand_in");
    let base = base_dir();
    let ws = Workspace::create(
        base.path(),
        &base.path().join("cache"),
        &["app", "lib", "tools"],
        Layout::Alternates,
    );
    let (store, _provider) = copy_store(base.path());
    store.publish_baseline("b1", &ws.descriptor(TENANT), &ws.root).unwrap();
    two_subsets(&store, "b1", &ws, &ws.root, &mut log);
}
