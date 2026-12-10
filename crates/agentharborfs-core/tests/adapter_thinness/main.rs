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
    ADAPTERS, AdapterReport, Baseline, FileAnalysis, Lang, analyze_source, core_methods,
    measure_all, render_report,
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

    /// Records `what` failed with `error`, writes the log, then panics with
    /// the log reference, so a setup failure still leaves its log behind.
    fn fail(&mut self, what: &str, error: impl std::fmt::Display) -> ! {
        self.line(format!("{what}: {error}"));
        panic!("{what}: {error}; {}", self.flush())
    }

    /// Measures every adapter under `root`, failing through the log.
    fn measure(&mut self, root: &Path) -> Vec<AdapterReport> {
        match measure_all(root) {
            Ok(reports) => reports,
            Err(e) => self.fail(&format!("measure the adapters under {}", root.display()), e),
        }
    }

    /// Loads the checked-in baseline, failing through the log.
    fn baseline(&mut self) -> Baseline {
        match Baseline::load(&baseline_path()) {
            Ok(baseline) => baseline,
            Err(e) => self.fail("load baseline.toml", e),
        }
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

/// Analyzes a fixture and appends the source and the analysis to the log of
/// the running test (named after the test's thread); returns the analysis and
/// the log reference for assertion messages.
fn analyze(src: &str, lang: Lang) -> (FileAnalysis, String) {
    let thread = std::thread::current();
    let test = thread.name().unwrap_or("fixture").rsplit("::").next().unwrap_or("fixture");
    let mut log = TestLog::new(test);
    if let Ok(earlier) = std::fs::read_to_string(&log.path) {
        log.text = earlier;
    }
    let analysis = analyze_source(src, lang, &methods());
    log.line(format!("--- {lang:?} fixture ---{src}"));
    log.line(format!("{analysis:#?}"));
    let where_ = log.flush();
    (analysis, where_)
}

fn swallow_lines(src: &str, lang: Lang) -> (Vec<usize>, String) {
    let (analysis, log) = analyze(src, lang);
    (analysis.swallows.iter().map(|s| s.line).collect(), log)
}

/// Writes the current measurement in `baseline.toml`'s format, so a deliberate
/// baseline update is a copy of this file. Written to a temporary name and
/// renamed, so tests running in parallel never read a half-written file.
fn write_current_report(reports: &[AdapterReport], log: &mut TestLog) -> PathBuf {
    let current = log.path.with_file_name("current-baseline.toml");
    let partial = log.path.with_extension("current-baseline.toml.partial");
    let written = std::fs::write(&partial, render_report(reports, &repo_root()))
        .and_then(|()| std::fs::rename(&partial, &current));
    if let Err(e) = written {
        log.fail(&format!("write {}", current.display()), e);
    }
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
    let reports = log.measure(&repo_root());
    write_current_report(&reports, &mut log);
    let baseline = log.baseline();

    let mut regressions = Vec::new();
    for report in &reports {
        let Some(recorded) = baseline.swallow_sites(report.name) else {
            regressions.push(format!(
                "{}: no swallow_sites in baseline.toml",
                report.name
            ));
            continue;
        };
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
    let reports = log.measure(&repo_root());
    let current = write_current_report(&reports, &mut log);
    let baseline = log.baseline();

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
    let reports = log.measure(&repo_root());
    let baseline = log.baseline();
    let mut problems = Vec::new();
    if reports.len() != ADAPTERS.len() {
        problems.push(format!(
            "{} adapters measured, {} declared",
            reports.len(),
            ADAPTERS.len()
        ));
    }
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
    let copy = tempfile::tempdir().unwrap_or_else(|e| log.fail("create a temporary directory", e));
    // The analyzer reads FsCore's method list from the core crate, and each
    // adapter's parts from their directories: copy exactly those.
    let mut dirs: Vec<&str> = vec!["crates/agentharborfs-core/src"];
    for adapter in ADAPTERS {
        dirs.extend(adapter.parts.iter().map(|p| p.dir));
    }
    for dir in &dirs {
        if let Err(e) = copy_tree(&root.join(dir), &copy.path().join(dir)) {
            log.fail(&format!("copy {dir}"), e);
        }
    }
    let before = log.measure(copy.path());

    let target = copy
        .path()
        .join("adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/AgentHarborFsVolume.swift");
    let original = std::fs::read_to_string(&target)
        .unwrap_or_else(|e| log.fail(&format!("read {}", target.display()), e));
    // Plant a discarded core result in a function of its own at the end of
    // the file, so the plant does not depend on any existing site.
    let planted = format!(
        "{original}\nfunc plantedSwallow(fsHandle: UInt64, pid: UInt32, handle: UInt64) {{\n    \
         let _ = af_close(fsHandle, pid, handle)\n}}\n"
    );
    if let Err(e) = std::fs::write(&target, planted) {
        log.fail("plant the swallow", e);
    }
    let after = log.measure(copy.path());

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
    let Some(fskit_after) = after.iter().find(|r| r.name == "fskit") else {
        log.fail("find the fskit report", "measure_all returned none");
    };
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

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &dest)?;
        }
    }
    Ok(())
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
    drop(core.unlink(pid, p));
    let _ = (core.unlink(pid, p));
    Ok(())
}
"#;
    let (lines, log) = swallow_lines(src, Lang::Rust);
    assert_eq!(lines, vec![3, 4, 5, 6, 10, 11], "{log}");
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
    let (lines, log) = swallow_lines(src, Lang::Rust);
    assert_eq!(lines, vec![3, 7, 8, 9], "{log}");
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
    let (lines, log) = swallow_lines(src, Lang::Rust);
    assert_eq!(lines, vec![3, 11, 17, 25], "{log}");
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
    unsafe { af_close(fs, 0, 1) };
    ffi::af_close(fs, 0, 1);
    unsafe { ffi::af_close(fs, 0, 1) };
    rc
}
"#;
    let (analysis, log) = analyze(src, Lang::Rust);
    assert_eq!(
        analysis.swallows.iter().map(|s| s.line).collect::<Vec<_>>(),
        vec![6, 8, 9, 10],
        "{log}"
    );
    // Declarations and definitions are not calls.
    assert_eq!(analysis.metrics.core_call_sites, 5, "{log}");
}

#[test]
fn rust_results_tested_in_place_must_hand_the_failure_on() {
    let src = r#"
fn f(&self) -> Result<(), FsError> {
    if self.core.close(pid, h).is_err() { warn!("close failed"); }
    if self.core.close(pid, h).is_err() { return Err(FsError::Io); }
    if self.core.getattr(pid, p).is_ok() { cache.insert(p); }
    let exists = self.core.getattr(pid, p).is_ok();
    if unsafe { af_close(fs, 0, 1) } != 0 { warn!("x"); }
    if unsafe { af_close(fs, 0, 1) } != 0 { return Err(FsError::Io); }
    if let Err(ref e) = self.core.unlink(pid, p) { warn!("{e}"); }
    let guard = matches!(x, Err(e) if e.kind() == ErrorKind::NotFound);
    let _ = core.close(pid, h);
    let quote = matches!(c, '\''|'"');
    let _ = core.close(pid, h);
    if self.core.getattr(pid, p).is_ok() { use_it(); } else { return Err(FsError::Io); }
    if self.core.getattr(pid, p).is_ok() { return Ok(()); }
    Ok(())
}
"#;
    let (lines, log) = swallow_lines(src, Lang::Rust);
    assert_eq!(lines, vec![3, 5, 6, 7, 9, 11, 13], "{log}");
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
#[tokio::test]
async fn t2() { let _ = core.unlink(pid, p); }

#[cfg(test)]
mod out_of_line;
"#;
    let (analysis, log) = analyze(src, Lang::Rust);
    assert!(analysis.swallows.is_empty(), "{log}");
    assert_eq!(analysis.metrics.core_call_sites, 1, "{log}");
    assert_eq!(analysis.metrics.non_test_code_lines, 3, "{log}");
    assert_eq!(analysis.metrics.non_test_lines, 7, "{log}");
    assert_eq!(
        analysis.test_modules,
        vec!["out_of_line".to_string()],
        "{log}"
    );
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
    let (analysis, log) = analyze(src, Lang::Rust);
    assert!(analysis.swallows.is_empty(), "{log}");
    assert_eq!(analysis.metrics.core_call_sites, 0, "{log}");
    assert_eq!(analysis.metrics.non_test_code_lines, 6, "{log}");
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
    let (lines, log) = swallow_lines(src, Lang::Swift);
    assert_eq!(lines, vec![3, 4, 5], "{log}");
}

#[test]
fn swift_single_statement_blocks_are_statements() {
    let src = r#"
func f() throws {
    if handle != 0 { af_close(fsHandle, pid, handle) }
    if handle != 0 {
        af_close(fsHandle, pid, handle)
    }
    defer { af_close(fsHandle, pid, handle) }
    for h in handles {
        af_close(fsHandle, pid, h)
    }
    let s = 1; _ = af_close(fsHandle, pid, handle)
    let rc = withCString(path) { cPath in
        if isDir {
            af_rmdir(fsHandle, pid, cPath)
        } else {
            af_unlink(fsHandle, pid, cPath)
        }
    }
    guard rc == 0 else { throw err }
    let v = if isDir { af_rmdir(fsHandle, pid, p) } else { af_unlink(fsHandle, pid, p) }
    guard v == 0 else { throw err }
}
"#;
    let (lines, log) = swallow_lines(src, Lang::Swift);
    assert_eq!(lines, vec![3, 5, 7, 9, 11], "{log}");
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
    let (lines, log) = swallow_lines(src, Lang::Swift);
    assert_eq!(lines, Vec::<usize>::new(), "{log}");
    let (analysis, log) = analyze(src, Lang::Swift);
    assert_eq!(analysis.metrics.core_call_sites, 2, "{log}");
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
    let rc2 = af_close(fsHandle, pid, handle)
    if rc2 != 0 { Self.log.error("close failed \(rc2)") }
    let rc3 = af_close(fsHandle, pid, handle)
    if rc3 != 0 { os_log("%d", rc3) }
    if af_close(fsHandle, pid, handle) != 0 {
        logger.error("close failed")
    }
    if af_close(fsHandle, pid, handle) != 0 { throw err }
    if let value = value {
        let y = af_xattr_set(fsHandle, pid, cPath, name, value, 1)
        guard y == 0 else { throw err }
    }
}
"#;
    let (lines, log) = swallow_lines(src, Lang::Swift);
    assert_eq!(lines, vec![5, 16, 25, 27, 29], "{log}");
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
    if (af_fs_destroy(2) != 0) { return -1; }
    if (af_fs_destroy(4) != 0) { fprintf(stderr, "destroy failed"); }
    return af_fs_destroy(3);
}
"#;
    let (analysis, log) = analyze(src, Lang::C);
    assert_eq!(
        analysis.swallows.iter().map(|s| s.line).collect::<Vec<_>>(),
        vec![5, 6, 9],
        "{log}"
    );
    assert_eq!(analysis.metrics.core_call_sites, 5, "{log}");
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
    let (analysis, log) = analyze(rust, Lang::Rust);
    assert_eq!(analysis.decisions, vec![3, 4, 5, 8, 9, 14, 17], "{log}");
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
    let (analysis, log) = analyze(swift, Lang::Swift);
    assert_eq!(analysis.decisions, vec![3, 4, 5, 8], "{log}");
}

/// The method list the Rust rules match against is FsCore's own, read from
/// the core crate, not a hand-kept list.
#[test]
fn core_methods_are_read_from_fscore() {
    let mut log = TestLog::new("core_methods_are_read_from_fscore");
    let methods = core_methods(&repo_root()).expect("read FsCore's methods");
    log.line(format!("{} methods: {methods:?}", methods.len()));
    let where_ = log.flush();
    for expected in [
        "getattr",
        "open_in_branch",
        "resolve_path_in_branch_public",
        "close",
    ] {
        assert!(
            methods.contains(expected),
            "FsCore::{expected} not found; {where_}"
        );
    }
    assert!(!methods.contains("is_null"), "{where_}");
}
