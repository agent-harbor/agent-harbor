// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Process-level regression tests for bounded, private file logging.

use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Liveness bound for "the fixture process reached the next phase".
///
/// This is not part of any assertion — every wait returns the instant the
/// awaited file or marker appears, so the limit only decides how long a
/// genuinely stuck fixture is allowed to hang before the test reports it.
/// It is therefore sized for the slowest plausible *process startup*, not
/// for the work the fixture does.
///
/// Startup is what forced this past a few seconds. Each test re-runs
/// `cargo build` for the fixture, and cargo re-uplifts the binary into
/// `target/debug`; on macOS the resulting executable is revalidated on its
/// next exec, and that validation is a shared, machine-wide service. When
/// anything else on the host is exec'ing heavily — most easily another
/// full-workspace test run against the same target directory — the child
/// can sit in dynamic-loader startup for well over ten seconds before its
/// first line of code runs. A five-second bound turned that into spurious
/// "timed out waiting for ..." failures with the fixture demonstrably
/// healthy and merely late.
const WAIT_LIMIT: Duration = Duration::from_secs(90);

struct TestContext {
    root: PathBuf,
    log_path: PathBuf,
    output_path: PathBuf,
}

impl TestContext {
    fn new(name: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let root = workspace_root()
            .join("target/test-logs/ah-logging")
            .join(format!("{name}-{}-{nonce}", std::process::id()));
        fs::create_dir_all(&root).expect("create persistent test log directory");
        let context = Self {
            log_path: root.join("application.log"),
            output_path: root.join("test-output.log"),
            root,
        };
        context.ensure_test_binary_built();
        context
    }

    fn record_output(&self, label: &str, output: &Output) {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.output_path)
            .expect("open test output log");
        writeln!(file, "[{label}] status={}", output.status).expect("write child status");
        file.write_all(&output.stdout).expect("write child stdout");
        file.write_all(&output.stderr).expect("write child stderr");
    }

    fn fail(&self, message: impl AsRef<str>) -> ! {
        let output_size = file_size(&self.output_path);
        let active_size = file_size(&self.log_path);
        panic!(
            "{}; output={} ({} bytes), active={} ({} bytes)",
            message.as_ref(),
            self.output_path.display(),
            output_size,
            self.log_path.display(),
            active_size,
        );
    }

    fn ensure_test_binary_built(&self) {
        let output = Command::new("cargo")
            .args([
                "build",
                "--package",
                "ah-logging",
                "--features",
                "exec-test-bins",
                "--bin",
                "rotation-test-writer",
            ])
            .current_dir(workspace_root())
            .reliable_output()
            .expect("run cargo build for rotation fixture");
        self.record_output("fixture-build", &output);
        if !output.status.success() {
            self.fail("failed to build rotation fixture");
        }
    }
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate has parent directory")
        .parent()
        .expect("workspace has parent directory")
        .to_path_buf()
}

fn test_binary_path() -> PathBuf {
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|path| {
            if path.is_absolute() {
                path
            } else {
                workspace_root().join(path)
            }
        })
        .unwrap_or_else(|| workspace_root().join("target"));
    let binary = if cfg!(windows) {
        "rotation-test-writer.exe"
    } else {
        "rotation-test-writer"
    };
    target_dir.join("debug").join(binary)
}

fn writer_command(
    context: &TestContext,
    max_file_size: u64,
    retained_files: usize,
    writer_id: &str,
    record_count: usize,
    payload_len: usize,
    env: &[(&str, &Path)],
) -> Command {
    let mut command = Command::new(test_binary_path());
    command
        .arg(&context.log_path)
        .arg(max_file_size.to_string())
        .arg(retained_files.to_string())
        .arg(writer_id)
        .arg(record_count.to_string())
        .arg(payload_len.to_string())
        .env_remove("RUST_LOG")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    command
}

fn run_writer(
    context: &TestContext,
    max_file_size: u64,
    retained_files: usize,
    writer_id: &str,
    record_count: usize,
    payload_len: usize,
) -> Output {
    writer_command(
        context,
        max_file_size,
        retained_files,
        writer_id,
        record_count,
        payload_len,
        &[],
    )
    .reliable_output()
    .expect("run rotation fixture")
}

fn finish_child(context: &TestContext, label: &str, child: Child) -> Output {
    let output = child.reliable_wait_with_output().expect("wait for rotation fixture");
    context.record_output(label, &output);
    output
}

fn wait_for_path(context: &TestContext, path: &Path) {
    let deadline = Instant::now() + WAIT_LIMIT;
    while !path.exists() {
        if Instant::now() >= deadline {
            context.fail(format!("timed out waiting for {}", path.display()));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_for_content(context: &TestContext, needle: &str) {
    let deadline = Instant::now() + WAIT_LIMIT;
    loop {
        if fs::read_to_string(&context.log_path).is_ok_and(|content| content.contains(needle)) {
            return;
        }
        if Instant::now() >= deadline {
            context.fail(format!("timed out waiting for active log marker {needle}"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn rotated_path(log_path: &Path, index: usize) -> PathBuf {
    let mut value: OsString = log_path.as_os_str().to_owned();
    value.push(format!(".{index}"));
    PathBuf::from(value)
}

fn file_size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |metadata| metadata.len())
}

fn retained_content(log_path: &Path, retained_files: usize) -> String {
    let mut content = String::new();
    for index in (1..retained_files).rev() {
        if let Ok(part) = fs::read_to_string(rotated_path(log_path, index)) {
            content.push_str(&part);
        }
    }
    if let Ok(part) = fs::read_to_string(log_path) {
        content.push_str(&part);
    }
    content
}

#[cfg(unix)]
fn assert_private(context: &TestContext, path: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let mode = fs::metadata(path)
        .unwrap_or_else(|_| context.fail(format!("missing managed log {}", path.display())))
        .permissions()
        .mode()
        & 0o7777;
    if mode != 0o600 {
        context.fail(format!(
            "{} has mode {mode:o}, expected 600",
            path.display()
        ));
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;

    fs::metadata(path).expect("read test file metadata").permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn active_and_rotated_logs_are_private() {
    let context = TestContext::new("private-files");
    let output = run_writer(&context, 512, 3, "private", 40, 96);
    context.record_output("writer", &output);
    if !output.status.success() {
        context.fail("rotation fixture failed");
    }

    for path in [
        context.log_path.clone(),
        rotated_path(&context.log_path, 1),
        rotated_path(&context.log_path, 2),
        context.root.join("application.log.lock"),
    ] {
        assert_private(&context, &path);
    }
}

#[cfg(unix)]
#[test]
fn refuses_symlink_log_path_without_touching_target() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let context = TestContext::new("symlink-active");
    let target = context.root.join("symlink-target");
    fs::write(&target, b"target-content").expect("seed symlink target");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644))
        .expect("seed symlink target mode");
    symlink(&target, &context.log_path).expect("create active log symlink");

    let output = run_writer(&context, 1024, 3, "symlink", 1, 8);
    context.record_output("writer", &output);
    if output.status.success() {
        context.fail("initialization unexpectedly accepted a symlink log path");
    }
    // The refusal is the writer's own, not an `O_NOFOLLOW` failure from
    // opening the link as if it were a regular file.
    let expected = format!("refusing symlink log path {}", context.log_path.display());
    if !String::from_utf8_lossy(&output.stderr).contains(&expected) {
        context.fail(format!("refusal does not read {expected:?}"));
    }
    if !matches!(fs::read(&target), Ok(content) if content == b"target-content")
        || mode(&target) != 0o644
    {
        context.fail("symlink target content or permissions were changed");
    }
}

/// Asserts the writer's refusal names `link` and the log-directory remedy.
#[cfg(unix)]
fn assert_names_untrusted_link(context: &TestContext, output: &Output, link: &Path) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let link = link.to_string_lossy();
    if !stderr.contains(&*link) || !stderr.contains("--log-dir") {
        context.fail(format!("refusal does not name {link} and the remedy"));
    }
}

/// A symlinked log parent is refused when its target is writable by other
/// users (a trusted link is followed; see the unit tests in
/// `file_logging.rs`), and the refusal leaves the target untouched.
#[cfg(unix)]
#[test]
fn refuses_symlink_parent_without_touching_target_directory() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let mut context = TestContext::new("symlink-parent");
    let target_directory = context.root.join("redirected-directory");
    fs::create_dir(&target_directory).expect("create parent symlink target directory");
    fs::set_permissions(&target_directory, fs::Permissions::from_mode(0o777))
        .expect("make the link target world-writable");
    let target = target_directory.join("application.log");
    fs::write(&target, b"target-content").expect("seed redirected log target");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644))
        .expect("seed redirected log target mode");
    let linked_parent = context.root.join("linked-parent");
    symlink(&target_directory, &linked_parent).expect("create log parent symlink");
    context.log_path = linked_parent.join("application.log");

    let output = run_writer(&context, 1024, 3, "symlink-parent", 1, 8);
    context.record_output("writer", &output);
    if output.status.success() {
        context.fail("initialization unexpectedly accepted a symlink log parent");
    }
    assert_names_untrusted_link(&context, &output, &linked_parent);
    if !matches!(fs::read(&target), Ok(content) if content == b"target-content")
        || mode(&target) != 0o644
        || target_directory.join("application.log.lock").exists()
    {
        context.fail("symlink parent target directory was modified");
    }
}

/// An untrusted symlinked ancestor (here: a link in a directory other users
/// can write) is refused before any directory is created through it.
#[cfg(unix)]
#[test]
fn refuses_symlink_ancestor_without_creating_redirected_directories() {
    use std::os::unix::fs::{PermissionsExt, symlink};

    let mut context = TestContext::new("symlink-ancestor");
    let target_directory = context.root.join("redirected-ancestor");
    fs::create_dir(&target_directory).expect("create ancestor symlink target directory");
    let shared = context.root.join("shared");
    fs::create_dir(&shared).expect("create the link's directory");
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777))
        .expect("make the link's directory world-writable");
    let linked_ancestor = shared.join("linked-ancestor");
    symlink(&target_directory, &linked_ancestor).expect("create log ancestor symlink");
    context.log_path = linked_ancestor.join("missing-parent/application.log");

    let output = run_writer(&context, 1024, 3, "symlink-ancestor", 1, 8);
    context.record_output("writer", &output);
    if output.status.success() {
        context.fail("initialization unexpectedly accepted a symlink log ancestor");
    }
    assert_names_untrusted_link(&context, &output, &linked_ancestor);
    if target_directory.join("missing-parent").exists() {
        context.fail("log initialization created a directory through a symlink ancestor");
    }
}

#[cfg(unix)]
#[test]
fn refuses_hardlinked_active_log_without_touching_peer() {
    use std::os::unix::fs::PermissionsExt;

    let context = TestContext::new("hardlink-active");
    let target = context.root.join("hardlink-target");
    fs::write(&target, b"target-content").expect("seed hardlink target");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o644))
        .expect("seed hardlink target mode");
    fs::hard_link(&target, &context.log_path).expect("create active log hardlink");

    let output = run_writer(&context, 1024, 3, "hardlink", 1, 8);
    context.record_output("writer", &output);
    if output.status.success() {
        context.fail("initialization unexpectedly accepted a hardlinked active log");
    }
    if !matches!(fs::read(&target), Ok(content) if content == b"target-content")
        || mode(&target) != 0o644
    {
        context.fail("hardlink peer content or permissions were changed");
    }
}

#[cfg(unix)]
#[test]
fn refuses_hardlinked_rotation_and_lock_without_touching_peers() {
    use std::os::unix::fs::PermissionsExt;

    for suffix in ["1", "3", "lock"] {
        let context = TestContext::new(&format!("hardlink-{suffix}"));
        let target = context.root.join("hardlink-target");
        fs::write(&target, b"target-content").expect("seed hardlink target");
        fs::set_permissions(&target, fs::Permissions::from_mode(0o644))
            .expect("seed hardlink target mode");
        fs::hard_link(
            &target,
            context.root.join(format!("application.log.{suffix}")),
        )
        .expect("create managed-path hardlink");

        let output = run_writer(&context, 1024, 3, "hardlink", 1, 8);
        context.record_output("writer", &output);
        if output.status.success() {
            context.fail(format!(
                "initialization unexpectedly accepted hardlinked .{suffix} path"
            ));
        }
        if !matches!(fs::read(&target), Ok(content) if content == b"target-content")
            || mode(&target) != 0o644
        {
            context.fail(format!(
                "hardlinked .{suffix} peer content or permissions were changed"
            ));
        }
    }
}

#[test]
fn rotates_by_size_while_process_remains_alive() {
    let context = TestContext::new("live-rotation");
    let paused = context.root.join("paused");
    let continue_file = context.root.join("continue");
    let child = writer_command(
        &context,
        1024,
        4,
        "live",
        60,
        96,
        &[
            ("AH_LOG_TEST_PAUSED_FILE", &paused),
            ("AH_LOG_TEST_CONTINUE_FILE", &continue_file),
        ],
    )
    .spawn()
    .expect("spawn live rotation fixture");

    wait_for_path(&context, &paused);
    wait_for_content(&context, "AH_LOG_TEST:live:0:");
    if rotated_path(&context.log_path, 1).exists() {
        context.fail("log rotated before the post-startup write phase");
    }
    fs::write(&continue_file, b"continue").expect("release live rotation fixture");

    let output = finish_child(&context, "writer", child);
    if !output.status.success() {
        context.fail("live rotation fixture failed");
    }
    if !rotated_path(&context.log_path, 1).exists() {
        context.fail("long-lived writer did not rotate after initialization");
    }
    for index in 0..4 {
        let path = if index == 0 {
            context.log_path.clone()
        } else {
            rotated_path(&context.log_path, index)
        };
        let size = file_size(&path);
        if size > 1024 {
            context.fail(format!("{} grew to {size} bytes", path.display()));
        }
    }
}

#[test]
fn retention_is_deterministic_and_keeps_newest_files() {
    let context = TestContext::new("retention");
    let output = run_writer(&context, 700, 3, "retention", 40, 120);
    context.record_output("writer", &output);
    if !output.status.success() {
        context.fail("retention fixture failed");
    }

    for index in 0..3 {
        let path = if index == 0 {
            context.log_path.clone()
        } else {
            rotated_path(&context.log_path, index)
        };
        if !path.is_file() {
            context.fail(format!("expected retained file {}", path.display()));
        }
    }
    if rotated_path(&context.log_path, 3).exists() {
        context.fail("retention left an out-of-policy .3 file");
    }

    let content = retained_content(&context.log_path, 3);
    if content.contains("AH_LOG_TEST:retention:0:") {
        context.fail("retention kept the oldest record");
    }
    if !content.contains("AH_LOG_TEST:retention:39:") {
        context.fail("retention discarded the newest record");
    }
}

#[cfg(unix)]
#[test]
fn repairs_existing_oversized_and_permissive_files() {
    use std::os::unix::fs::PermissionsExt;

    let context = TestContext::new("existing-files");
    let previous = rotated_path(&context.log_path, 1);
    let oldest = rotated_path(&context.log_path, 2);
    let lock = context.root.join("application.log.lock");
    fs::write(&context.log_path, vec![b'X'; 900]).expect("seed oversized active log");
    fs::write(&previous, b"previous-generation").expect("seed previous rotation");
    fs::write(&oldest, b"oldest-generation").expect("seed oldest rotation");
    fs::write(&lock, b"").expect("seed lock file");
    for path in [&context.log_path, &previous, &oldest, &lock] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o6644))
            .expect("seed permissive mode and special bits");
    }

    let output = run_writer(&context, 700, 3, "existing", 1, 16);
    context.record_output("writer", &output);
    if !output.status.success() {
        context.fail("existing-file repair fixture failed");
    }

    let rotated_active = rotated_path(&context.log_path, 1);
    let shifted_previous = rotated_path(&context.log_path, 2);
    if file_size(&rotated_active) != 900 {
        context.fail("oversized active file was not preserved as the newest rotation");
    }
    if !matches!(
        fs::read_to_string(&shifted_previous),
        Ok(content) if content == "previous-generation"
    ) {
        context.fail("existing rotated file was not shifted deterministically");
    }
    if !matches!(
        fs::read_to_string(&context.log_path),
        Ok(content) if content.contains("AH_LOG_TEST:existing:0:")
    ) {
        context.fail("new active file does not contain the new record");
    }
    for path in [&context.log_path, &rotated_active, &shifted_previous, &lock] {
        assert_private(&context, path);
    }
}

#[test]
fn concurrent_processes_rotate_without_losing_records() {
    let context = TestContext::new("concurrent");
    let start = context.root.join("start");
    let mut children = Vec::new();
    for writer in 0..4 {
        let ready = context.root.join(format!("ready-{writer}"));
        let child = writer_command(
            &context,
            2048,
            64,
            &format!("process-{writer}"),
            25,
            48,
            &[
                ("AH_LOG_TEST_READY_FILE", &ready),
                ("AH_LOG_TEST_START_FILE", &start),
            ],
        )
        .spawn()
        .expect("spawn concurrent rotation fixture");
        children.push((writer, ready, child));
    }
    for (_, ready, _) in &children {
        wait_for_path(&context, ready);
    }
    fs::write(&start, b"start").expect("release concurrent writers");

    for (writer, _, child) in children {
        let output = finish_child(&context, &format!("process-{writer}"), child);
        if !output.status.success() {
            context.fail(format!("concurrent writer {writer} failed"));
        }
    }

    let content = retained_content(&context.log_path, 64);
    for writer in 0..4 {
        for sequence in 0..25 {
            let marker = format!("AH_LOG_TEST:process-{writer}:{sequence}:");
            let count = content.matches(&marker).count();
            if count != 1 {
                context.fail(format!("marker {marker} occurred {count} times"));
            }
        }
    }

    let base_name = context
        .log_path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("test log filename is Unicode");
    let mut retained_count = 0usize;
    for entry in fs::read_dir(&context.root).expect("enumerate concurrent rotations") {
        let entry = entry.expect("read concurrent rotation entry");
        let name = entry.file_name().into_string().expect("concurrent fixture names are Unicode");
        let managed_index = if name == base_name {
            Some(0)
        } else {
            name.strip_prefix(base_name)
                .and_then(|suffix| suffix.strip_prefix('.'))
                .filter(|suffix| {
                    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
                })
                .and_then(|suffix| suffix.parse::<usize>().ok())
        };
        let Some(index) = managed_index else {
            continue;
        };
        retained_count += 1;
        if index >= 64 {
            context.fail(format!(
                "concurrent rotation retained out-of-policy .{index}"
            ));
        }
        let size = file_size(&entry.path());
        if size > 2048 {
            context.fail(format!(
                "concurrent rotation let {} grow to {size} bytes",
                entry.path().display()
            ));
        }
    }
    if retained_count > 64 {
        context.fail(format!(
            "concurrent rotation retained {retained_count} managed files"
        ));
    }
}

#[test]
fn initialization_errors_are_returned_to_the_caller() {
    let context = TestContext::new("init-error");
    fs::create_dir(&context.log_path).expect("create directory at requested log path");
    let output = run_writer(&context, 1024, 3, "error", 1, 8);
    context.record_output("writer", &output);
    if output.status.success() {
        context.fail("initialization unexpectedly accepted a directory as a log file");
    }
    if output.stderr.is_empty() {
        context.fail("initialization failure was not reported on stderr");
    }
}

#[test]
fn runtime_write_errors_are_reported() {
    let context = TestContext::new("runtime-error");
    let paused = context.root.join("paused");
    let continue_file = context.root.join("continue");
    let child = writer_command(
        &context,
        1024,
        3,
        "runtime-error",
        2,
        16,
        &[
            ("AH_LOG_TEST_PAUSED_FILE", &paused),
            ("AH_LOG_TEST_CONTINUE_FILE", &continue_file),
        ],
    )
    .spawn()
    .expect("spawn runtime error fixture");

    wait_for_path(&context, &paused);
    wait_for_content(&context, "AH_LOG_TEST:runtime-error:0:");
    fs::remove_file(&context.log_path).expect("remove active log before fault injection");
    fs::create_dir(&context.log_path).expect("replace active log with a directory");
    fs::write(&continue_file, b"continue").expect("release runtime error fixture");

    let output = finish_child(&context, "writer", child);
    if !output.status.success() {
        context.fail("runtime error fixture process failed");
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stderr.contains("ah-logging: file logging failed") {
        context.fail("background file write failure was not reported on stderr");
    }
}

#[cfg(unix)]
#[test]
fn runtime_directory_replacement_is_reported_without_redirecting_writes() {
    let mut context = TestContext::new("runtime-directory-replacement");
    let managed_directory = context.root.join("managed");
    fs::create_dir(&managed_directory).expect("create managed log directory");
    context.log_path = managed_directory.join("application.log");
    let paused = context.root.join("paused");
    let continue_file = context.root.join("continue");
    let child = writer_command(
        &context,
        1024,
        3,
        "directory-replacement",
        2,
        16,
        &[
            ("AH_LOG_TEST_PAUSED_FILE", &paused),
            ("AH_LOG_TEST_CONTINUE_FILE", &continue_file),
        ],
    )
    .spawn()
    .expect("spawn directory replacement fixture");

    wait_for_path(&context, &paused);
    wait_for_content(&context, "AH_LOG_TEST:directory-replacement:0:");
    let displaced_directory = context.root.join("displaced");
    fs::rename(&managed_directory, &displaced_directory).expect("displace log directory");
    fs::create_dir(&managed_directory).expect("create replacement log directory");
    fs::write(&continue_file, b"continue").expect("release directory replacement fixture");

    let output = finish_child(&context, "writer", child);
    if !output.status.success() {
        context.fail("directory replacement fixture process failed");
    }
    if context.log_path.exists() {
        context.fail("background writer redirected output into replacement directory");
    }
    let displaced_log = displaced_directory.join("application.log");
    let content = fs::read_to_string(&displaced_log).expect("read displaced active log");
    if !content.contains("AH_LOG_TEST:directory-replacement:0:")
        || content.contains("AH_LOG_TEST:directory-replacement:1:")
    {
        context.fail("directory replacement did not stop subsequent writes");
    }
    if !String::from_utf8_lossy(&output.stderr).contains("ah-logging: file logging failed") {
        context.fail("directory replacement failure was not reported on stderr");
    }
}

#[test]
fn oversized_json_records_are_bounded_parseable_and_reported() {
    let context = TestContext::new("oversized-json-record");
    let mut command = writer_command(&context, 512, 3, "oversized", 1, 2048, &[]);
    let output = command
        .env("AH_LOG_TEST_FORMAT", "json")
        .reliable_output()
        .expect("run oversized JSON fixture");
    context.record_output("writer", &output);
    if !output.status.success() {
        context.fail("oversized JSON fixture failed");
    }
    if file_size(&context.log_path) > 512 {
        context.fail("oversized JSON record exceeded the configured file limit");
    }

    let content = fs::read_to_string(&context.log_path).expect("read oversized record marker");
    let records: Vec<serde_json::Value> = content
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| context.fail(format!("invalid JSON marker: {error}")))
        })
        .collect();
    if records.len() != 1
        || !content.contains("oversized log record omitted")
        || content.contains("AH_LOG_TEST:oversized:0:")
    {
        context.fail("oversized record was not replaced by one valid JSON marker");
    }
    if !String::from_utf8_lossy(&output.stderr).contains("omitted oversized log record") {
        context.fail("oversized record was not reported on stderr");
    }
}
