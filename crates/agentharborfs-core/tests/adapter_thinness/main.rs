// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Thinness measurement harness for the AgentHarborFS platform adapters
//! (milestones/AgentHarborFS/Adapter-Thinning.milestones.org, M1).
//!
//! The adapters (FUSE, WinFsp, FSKit) are meant to be thin layers over
//! `FsCore`. This test binary measures each adapter by text analysis — no
//! adapter is compiled or run, so the Swift half of the FSKit adapter, which
//! `cargo test` cannot otherwise reach, is measured like the Rust adapters —
//! and holds the count of sites that discard or swallow a core result to the
//! baseline recorded in `baseline.toml`.
//!
//! The counting method is documented in `README.md` beside this file; the
//! analyzer itself is `measure.rs`. The fixture tests below pin each counting
//! rule to a small source snippet, so a change to a rule shows up as a test
//! change rather than as an unexplained jump in an adapter's numbers.
//!
//! Every test writes its full output to its own log file under
//! `$CARGO_TARGET_TMPDIR/adapter-thinness/` and names that file (with its
//! size) when it fails.

mod measure;

use measure::{
    ADAPTERS, AdapterReport, Baseline, Lang, analyze_source, core_methods, measure_all,
    render_report,
};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The repository root the adapters are measured in.
///
/// `AH_ADAPTER_THINNESS_ROOT` points the harness at another tree with the
/// same layout — a temporary copy with a planted swallow (the manual control),
/// or an older checkout copied into today's layout (the historical
/// measurement in `README.md`).
fn repo_root() -> PathBuf {
    match std::env::var_os("AH_ADAPTER_THINNESS_ROOT") {
        Some(root) => PathBuf::from(root),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    }
}

fn baseline_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/adapter_thinness/baseline.toml")
}

/// A per-test log file: the full output goes here, the console gets only its
/// path and size when an assertion fails.
struct TestLog {
    path: PathBuf,
    text: String,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("adapter-thinness");
        std::fs::create_dir_all(&dir).expect("create the log directory");
        TestLog {
            path: dir.join(format!("{test_name}.log")),
            text: String::new(),
        }
    }

    fn line(&mut self, line: impl AsRef<str>) {
        self.text.push_str(line.as_ref());
        self.text.push('\n');
    }

    /// Writes the log and returns a reference for assertion messages:
    /// "see <path> (<size> bytes)".
    fn flush(&self) -> String {
        std::fs::write(&self.path, &self.text).expect("write the test log");
        format!("see {} ({} bytes)", self.path.display(), self.text.len())
    }
}

fn methods() -> BTreeSet<String> {
    [
        "getattr",
        "open",
        "close",
        "resolve_path_in_branch_public",
        "unlink",
        "branch_list",
    ]
    .iter()
    .map(|m| m.to_string())
    .collect()
}

fn swallow_lines(src: &str, lang: Lang) -> Vec<usize> {
    analyze_source(src, lang, &methods()).swallows.iter().map(|s| s.line).collect()
}

/// Writes the current measurement in `baseline.toml`'s format, so a deliberate
/// baseline update is a copy of this file.
fn write_current_report(reports: &[AdapterReport], log: &mut TestLog) -> PathBuf {
    let current = log.path.with_file_name("current-baseline.toml");
    std::fs::write(&current, render_report(reports, &repo_root())).expect("write the report");
    log.line(format!(
        "current measurement written to {}",
        current.display()
    ));
    current
}

fn swallow_listing(report: &AdapterReport) -> String {
    let mut out = String::new();
    for site in &report.swallow_sites {
        let _ = writeln!(
            out,
            "  {}:{} [{}] {}",
            site.file, site.line, site.rule, site.text
        );
    }
    out
}

// ---------------------------------------------------------------------------
// The milestone's Verification entry.
// ---------------------------------------------------------------------------

/// Fails when any adapter discards or swallows more core results than its
/// recorded baseline, so a new `let _ = af_*(...)` cannot land silently.
#[test]
fn adapter_swallow_count_does_not_regress() {
    let mut log = TestLog::new("adapter_swallow_count_does_not_regress");
    let reports = measure_all(&repo_root()).expect("measure the adapters");
    write_current_report(&reports, &mut log);
    let baseline = Baseline::load(&baseline_path())
        .unwrap_or_else(|e| panic!("load baseline.toml: {e}; {}", log.flush()));

    let mut regressions = Vec::new();
    for report in &reports {
        let recorded = baseline
            .swallow_sites(report.name)
            .unwrap_or_else(|| panic!("baseline.toml has no swallow_sites for `{}`", report.name));
        log.line(format!(
            "{}: {} swallow sites (baseline {recorded})",
            report.name, report.total.swallow_sites
        ));
        log.line(swallow_listing(report));
        if report.total.swallow_sites > recorded {
            regressions.push(format!(
                "{}: {} swallow sites, baseline {recorded}",
                report.name, report.total.swallow_sites
            ));
        }
    }
    let where_ = log.flush();
    assert!(
        regressions.is_empty(),
        "an adapter discards more core results than its recorded baseline: {}. \
         Propagate the core error instead (see README.md beside baseline.toml); \
         the sites are listed in the log, {where_}",
        regressions.join("; ")
    );
}

/// The other half of the ratchet: once a swallow is removed the baseline
/// drops with it, so the removed swallow's slot cannot be re-filled silently.
#[test]
fn adapter_swallow_baseline_is_current() {
    let mut log = TestLog::new("adapter_swallow_baseline_is_current");
    let reports = measure_all(&repo_root()).expect("measure the adapters");
    let current = write_current_report(&reports, &mut log);
    let baseline = Baseline::load(&baseline_path())
        .unwrap_or_else(|e| panic!("load baseline.toml: {e}; {}", log.flush()));

    let mut stale = Vec::new();
    for report in &reports {
        let recorded = baseline.swallow_sites(report.name).unwrap_or(usize::MAX);
        if report.total.swallow_sites < recorded {
            stale.push(format!(
                "{}: {} swallow sites, baseline {recorded}",
                report.name, report.total.swallow_sites
            ));
        }
    }
    let where_ = log.flush();
    assert!(
        stale.is_empty(),
        "swallow sites were removed but the baseline still allows them: {}. \
         Lower swallow_sites in baseline.toml (the current measurement is {}); {where_}",
        stale.join("; "),
        current.display()
    );
}

/// Guards against measuring nothing: a moved or renamed adapter directory
/// would otherwise measure 0 swallow sites and pass the regression test.
#[test]
fn every_adapter_part_is_found_and_measured() {
    let mut log = TestLog::new("every_adapter_part_is_found_and_measured");
    let reports = measure_all(&repo_root()).expect("measure the adapters");
    let baseline = Baseline::load(&baseline_path())
        .unwrap_or_else(|e| panic!("load baseline.toml: {e}; {}", log.flush()));
    let mut problems = Vec::new();
    assert_eq!(reports.len(), ADAPTERS.len());
    for report in &reports {
        for (part, metrics) in &report.parts {
            log.line(format!("{}/{part}: {metrics:?}", report.name));
            if metrics.files == 0 || metrics.non_test_code_lines == 0 {
                problems.push(format!("{}/{part} has no sources", report.name));
            }
        }
        if report.total.core_call_sites == 0 {
            problems.push(format!("{} has no core-call sites", report.name));
        }
        if baseline.swallow_sites(report.name).is_none() {
            problems.push(format!("baseline.toml does not record `{}`", report.name));
        }
    }
    let where_ = log.flush();
    assert!(problems.is_empty(), "{}; {where_}", problems.join("; "));
}

/// The control: a `let _ = af_*(...)` planted in a temporary copy of an
/// adapter's sources raises that adapter's count by exactly one, which the
/// regression check rejects. The real tree is not touched.
#[test]
fn planted_swallow_is_caught_in_a_copy_of_the_adapter() {
    let mut log = TestLog::new("planted_swallow_is_caught_in_a_copy_of_the_adapter");
    let root = repo_root();
    let copy = tempfile::tempdir().expect("tempdir");
    // The analyzer reads FsCore's method list from the core crate, and each
    // adapter's parts from their directories: copy exactly those.
    let mut dirs: Vec<&str> = vec!["crates/agentharborfs-core/src"];
    for adapter in ADAPTERS {
        dirs.extend(adapter.parts.iter().map(|p| p.dir));
    }
    for dir in &dirs {
        copy_tree(&root.join(dir), &copy.path().join(dir));
    }
    let before = measure_all(copy.path()).expect("measure the copy");

    let target = copy
        .path()
        .join("adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFsVolume.swift");
    let original = std::fs::read_to_string(&target).expect("read the Swift volume");
    // Plant a discarded core result in a function of its own at the end of
    // the file, so the plant does not depend on any existing site.
    let planted = format!(
        "{original}\nfunc plantedSwallow(fsHandle: UInt64, pid: UInt32, handle: UInt64) {{\n    \
         let _ = af_close(fsHandle, pid, handle)\n}}\n"
    );
    std::fs::write(&target, planted).expect("plant the swallow");
    let after = measure_all(copy.path()).expect("measure the planted copy");

    let count = |reports: &[AdapterReport], name: &str| {
        reports
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.total.swallow_sites)
            .unwrap_or(0)
    };
    for adapter in ADAPTERS {
        log.line(format!(
            "{}: {} -> {}",
            adapter.name,
            count(&before, adapter.name),
            count(&after, adapter.name)
        ));
    }
    let fskit_after = after.iter().find(|r| r.name == "fskit").expect("fskit report");
    log.line(swallow_listing(fskit_after));
    let where_ = log.flush();
    assert_eq!(
        count(&after, "fskit"),
        count(&before, "fskit") + 1,
        "the planted swallow was not counted; {where_}"
    );
    assert!(
        fskit_after.swallow_sites.iter().any(|s| s.text.contains("let _ = af_close")),
        "the planted site is not the one listed; {where_}"
    );
    for adapter in ["fuse", "winfsp"] {
        assert_eq!(
            count(&after, adapter),
            count(&before, adapter),
            "{adapter} changed; {where_}"
        );
    }
    // The same comparison the regression test makes, against the copy's own
    // measurement as its baseline.
    let baseline = Baseline::from_reports(&before);
    assert!(
        baseline.swallow_sites("fskit").unwrap() < count(&after, "fskit"),
        "the planted copy would pass the regression check; {where_}"
    );
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("create directory in the copy");
    for entry in std::fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let kind = entry.file_type().expect("file type");
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &dest);
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &dest).expect("copy file");
        }
    }
}

// ---------------------------------------------------------------------------
// Counting rules, one fixture each (README.md § Counting method).
// ---------------------------------------------------------------------------

#[test]
fn rust_discarded_core_results_are_swallows() {
    let src = r#"
fn f(core: &FsCore, fs: u64) -> Result<(), FsError> {
    let _ = core.unlink(pid, p);
    let _ignored = self.core.close(pid, h);
    _ = host.core.close(pid, h);
    let _ = unsafe { af_close(fs, 0, 1) };
    let _ = core.unlink(pid, p)?;
    let _ = core.unlink(pid, p).expect("must work");
    let _ = tx.send(core.getattr(pid, p)?);
    Ok(())
}
"#;
    assert_eq!(swallow_lines(src, Lang::Rust), vec![3, 4, 5, 6]);
}

#[test]
fn rust_result_to_default_conversions_are_swallows() {
    let src = r#"
fn f(&self) {
    let id = self
        .core
        .resolve_path_in_branch_public(b, pid, p)
        .unwrap_or(0);
    let attrs = self.core.getattr(pid, p).ok();
    let n = core.branch_list().map(|l| l.len()).unwrap_or_default();
    let m = core.getattr(pid, p).unwrap_or_else(|_| Attributes::default());
    let ok = core.getattr(pid, p)?.size.unwrap_or(0);
    let cached = cache.get(&k).unwrap_or(0);
    let not_core = self.score.getattr(pid, p).ok();
}
"#;
    assert_eq!(swallow_lines(src, Lang::Rust), vec![3, 7, 8, 9]);
}

#[test]
fn rust_error_paths_that_do_not_propagate_are_swallows() {
    let src = r#"
fn f(&self) -> Result<(), FsError> {
    if let Ok(attrs) = self.core.getattr(pid, p) {
        cache.insert(attrs);
    }
    if let Ok(attrs) = self.core.getattr(pid, p) {
        use_it(attrs);
    } else {
        return Err(FsError::NotFound);
    }
    if let Err(e) = self.core.unlink(pid, p) {
        tracing::warn!("unlink failed: {e}");
    }
    if let Err(e) = self.core.unlink(pid, p) {
        return Err(e);
    }
    match self.core.getattr(pid, p) {
        Ok(a) => use_it(a),
        Err(_) => {}
    }
    match self.core.getattr(pid, p) {
        Ok(a) => use_it(a),
        Err(e) => reply.error(e.to_errno()),
    }
    let exists = match core.getattr(pid, p) {
        Ok(_) => true,
        Err(_) => false,
    };
    match core.getattr(pid, p) {
        Ok(a) => Some(a),
        Err(FsError::NotFound) => None,
        Err(e) => return Err(e),
    };
    Ok(())
}
"#;
    assert_eq!(swallow_lines(src, Lang::Rust), vec![3, 11, 17, 25]);
}

#[test]
fn rust_bare_ffi_call_statement_is_a_swallow() {
    let src = r#"
extern "C" {
    fn af_close(fs: u64, pid: u32, h: u64) -> i32;
}
pub extern "C" fn af_unlink(fs: u64) -> i32 {
    unsafe { af_close(fs, 0, 1); }
    let rc = unsafe { af_close(fs, 0, 1) };
    rc
}
"#;
    let analysis = analyze_source(src, Lang::Rust, &methods());
    assert_eq!(
        analysis.swallows.iter().map(|s| s.line).collect::<Vec<_>>(),
        vec![6]
    );
    // Declarations and definitions are not calls.
    assert_eq!(analysis.metrics.core_call_sites, 2);
}

#[test]
fn rust_test_code_is_not_measured() {
    let src = r#"
fn live(core: &FsCore) {
    core.getattr(pid, p)?;
}

#[cfg(test)]
mod tests {
    #[test]
    fn t() {
        let _ = core.unlink(pid, p);
    }
}

#[cfg(all(test, target_os = "windows"))]
mod windows_tests {
    fn t() { let _ = core.unlink(pid, p); }
}

#[cfg(test)]
mod out_of_line;
"#;
    let analysis = analyze_source(src, Lang::Rust, &methods());
    assert!(analysis.swallows.is_empty(), "{:?}", analysis.swallows);
    assert_eq!(analysis.metrics.core_call_sites, 1);
    assert_eq!(analysis.metrics.non_test_code_lines, 3);
    assert_eq!(analysis.metrics.non_test_lines, 7);
    assert_eq!(analysis.test_modules, vec!["out_of_line".to_string()]);
}

#[test]
fn comments_and_strings_are_neither_code_nor_calls() {
    let src = r##"
// let _ = core.unlink(pid, p);
/* let _ = af_close(fs, 0, 1);
   /* nested */ still a comment */
fn f() {
    let s = "let _ = core.unlink(pid, p);";
    let r = r#"let _ = af_close(fs, 0, 1);"#;
    let c = '"';
    let l: &'static str = "x";
}
"##;
    let analysis = analyze_source(src, Lang::Rust, &methods());
    assert!(analysis.swallows.is_empty(), "{:?}", analysis.swallows);
    assert_eq!(analysis.metrics.core_call_sites, 0);
    assert_eq!(analysis.metrics.non_test_code_lines, 6);
}

#[test]
fn swift_discarded_and_unused_results_are_swallows() {
    let src = r#"
func f() throws {
    _ = af_close(fsHandle, pid, handle)
    let _ = af_close(fsHandle, pid, handle)
    af_close(fsHandle, pid, handle)
    let rc = af_close(fsHandle, pid, handle)
    guard rc == 0 else { throw err }
    let s = "\(af_close(fsHandle, pid, handle))"
    // _ = af_close(fsHandle, pid, handle)
}
"#;
    assert_eq!(swallow_lines(src, Lang::Swift), vec![3, 4, 5]);
}

#[test]
fn swift_single_expression_closure_returns_its_call() {
    let src = r#"
func f() throws {
    let result = withCString(path) { cPath in
        af_open(fsHandle, pid, cPath, opts, &handle)
    }
    let other = {
        withNullTerminatedCStr(bytes) { cPath in
            af_resolve_id(fsHandle, pid, cPath, &nodeId, &parentId)
        }
    }()
    guard result == 0, other == 0 else { throw err }
}
"#;
    assert_eq!(swallow_lines(src, Lang::Swift), Vec::<usize>::new());
    assert_eq!(
        analyze_source(src, Lang::Swift, &methods()).metrics.core_call_sites,
        2
    );
}

#[test]
fn swift_logged_and_ignored_failures_are_swallows() {
    let src = r#"
func f() throws {
    let resolveResult = {
        withNullTerminatedCStr(fullPathBytes) { cPath in
            af_resolve_id(fsHandle, pid, cPath, &nodeId, &parentId)
        }
    }()
    if resolveResult != 0 {
        logger.debug("lookupItem: af_resolve_id failed: \(resolveResult)")
    }
    let rc = af_unlink(fsHandle, pid, cPath)
    if rc != 0 {
        if let error = afResultToFSKitError(rc) { throw error }
        throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
    }
    let wrote = af_write(fsHandle, pid, handle, 0, buf, 1, &n)
    if wrote == 0 {
        cache.insert(n)
    }
    let x = af_xattr_get(fsHandle, pid, cPath, name, buf, len, &outLen)
    if x == ERANGE {
        retry()
    }
    if x != 0, let err = afResultToFSKitError(x) { throw err }
    if let value = value {
        let y = af_xattr_set(fsHandle, pid, cPath, name, value, 1)
        guard y == 0 else { throw err }
    }
}
"#;
    assert_eq!(swallow_lines(src, Lang::Swift), vec![5, 16]);
}

#[test]
fn c_unused_results_are_swallows() {
    let src = r#"
extern int32_t af_fs_destroy(uint64_t fs);
void destroy(void* core) {
    if (core) {
        af_fs_destroy((uint64_t)core);
        (void)af_fs_destroy(1);
    }
    if (af_fs_destroy(2) == 0) { return; }
    return af_fs_destroy(3);
}
"#;
    let analysis = analyze_source(src, Lang::C, &methods());
    assert_eq!(
        analysis.swallows.iter().map(|s| s.line).collect::<Vec<_>>(),
        vec![5, 6]
    );
    assert_eq!(analysis.metrics.core_call_sites, 4);
}

#[test]
fn decision_sites_branch_on_path_class_error_class_or_existence() {
    let rust = r#"
fn f(&self) {
    if path.starts_with("/.agentharborfs") { return; }
    if let Err(FsError::NotFound) = self.core.getattr(pid, p) { return; }
    if !self.core.lower_layer_provides(pid, p) { return; }
    if count > 3 { return; }
    match classify(p) {
        PathCategory::Control => {}
        PathCategory::Branch(b) => {}
        _ => {}
    }
    match self.core.getattr(pid, p) {
        Ok(a) => a,
        Err(FsError::NotFound) => return Err(STATUS_OBJECT_NAME_NOT_FOUND),
        Err(e) => return Err(e),
    }
    if host_path.exists() { return; }
}
"#;
    assert_eq!(
        analyze_source(rust, Lang::Rust, &methods()).decisions,
        vec![3, 4, 5, 8, 9, 14, 17]
    );
    let swift = r#"
func f() {
    if path.hasPrefix("/.agentharborfs") { return }
    guard rc != ENOENT else { return }
    if let error = afResultToFSKitError(rc) { throw error }
    if count > 3 { return }
    switch kind {
    case .whiteout: break
    case .regular: break
    }
}
"#;
    assert_eq!(
        analyze_source(swift, Lang::Swift, &methods()).decisions,
        vec![3, 4, 5, 8]
    );
}

/// The method list the Rust rules match against is FsCore's own, read from
/// the core crate, not a hand-kept list.
#[test]
fn core_methods_are_read_from_fscore() {
    let methods = core_methods(&repo_root()).expect("read FsCore's methods");
    for expected in [
        "getattr",
        "open_in_branch",
        "resolve_path_in_branch_public",
        "close",
    ] {
        assert!(methods.contains(expected), "FsCore::{expected} not found");
    }
    assert!(!methods.contains("is_null"));
}
