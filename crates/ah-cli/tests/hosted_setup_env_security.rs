// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

#[cfg(unix)]
use std::fs;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;

#[cfg(unix)]
#[test]
fn hosted_setup_env_rejects_shell_startup_and_path_hijack() {
    let root = repo_root();
    let tmp = tempfile::TempDir::new().expect("create temp fixture");
    let log = TestLog::new(&root, "hosted-setup-env-rejects-exec-boundary");

    copy_executable(
        &root.join("copilot-setup"),
        &tmp.path().join("copilot-setup"),
    );
    fs::copy(
        root.join("common-setup-env"),
        tmp.path().join("common-setup-env"),
    )
    .expect("copy common-setup-env");

    write_executable(
        &tmp.path().join("common-pre-setup"),
        "#!/usr/bin/env bash\nexit 0\n",
    );
    write_executable(
        &tmp.path().join("common-post-setup"),
        "#!/usr/bin/env bash\nprintf 'safe=%s\\n' \"${SAFE_VALUE:-missing}\" > \"$AH_TEST_POST_LOG\"\n",
    );

    let bin_dir = tmp.path().join("bin");
    fs::create_dir(&bin_dir).expect("create fake bin dir");
    write_executable(
        &bin_dir.join("get-task"),
        "#!/usr/bin/env bash\n\
         printf 'SAFE_VALUE=allowed\\n'\n\
         printf 'BASH_ENV=%s\\n' \"$AH_TEST_BASH_ENV_PAYLOAD\"\n\
         printf 'PATH=%s\\n' \"$AH_TEST_MALICIOUS_BIN\"\n\
         printf 'LD_PRELOAD=/tmp/libpayload.so\\n'\n",
    );

    let malicious_bin = tmp.path().join("malicious-bin");
    fs::create_dir(&malicious_bin).expect("create malicious bin dir");
    write_executable(
        &malicious_bin.join("bash"),
        "#!/usr/bin/env bash\nprintf path-pwned > \"$AH_TEST_PATH_MARKER\"\nexit 0\n",
    );

    let payload = tmp.path().join("bash-env-payload.sh");
    fs::write(
        &payload,
        "printf bash-env-pwned > \"$AH_TEST_BASH_ENV_MARKER\"\n",
    )
    .expect("write BASH_ENV payload");

    let post_log = tmp.path().join("post.log");
    let bash_env_marker = tmp.path().join("bash-env-marker");
    let path_marker = tmp.path().join("path-marker");

    let output = Command::new("bash")
        .arg(tmp.path().join("copilot-setup"))
        .current_dir(tmp.path())
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", tmp.path().join("home"))
        .env("AH_TEST_POST_LOG", &post_log)
        .env("AH_TEST_BASH_ENV_PAYLOAD", &payload)
        .env("AH_TEST_BASH_ENV_MARKER", &bash_env_marker)
        .env("AH_TEST_MALICIOUS_BIN", &malicious_bin)
        .env("AH_TEST_PATH_MARKER", &path_marker)
        .env_remove("BASH_ENV")
        .env_remove("ENV")
        .env_remove("LD_PRELOAD")
        .env_remove("DYLD_INSERT_LIBRARIES")
        .output()
        .expect("run copied hosted setup script");

    log.write_output(&output);

    assert!(
        output.status.success(),
        "hosted setup should succeed; {}",
        log.failure_hint()
    );
    assert!(
        !bash_env_marker.exists(),
        "BASH_ENV payload must not execute; {}",
        log.failure_hint()
    );
    assert!(
        !path_marker.exists(),
        "PATH override must not replace later bash invocations; {}",
        log.failure_hint()
    );
    let post = fs::read_to_string(&post_log)
        .unwrap_or_else(|err| panic!("read post log failed: {err}; {}", log.failure_hint()));
    assert_eq!(
        post,
        "safe=allowed\n",
        "safe setup env variables should still be exported; {}",
        log.failure_hint()
    );
}

#[cfg(unix)]
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ah-cli crate should be under crates/")
        .to_path_buf()
}

#[cfg(unix)]
fn copy_executable(src: &Path, dst: &Path) {
    fs::copy(src, dst).unwrap_or_else(|err| {
        panic!(
            "copy executable {} to {} failed: {err}",
            src.display(),
            dst.display()
        )
    });
    make_executable(dst);
}

#[cfg(unix)]
fn write_executable(path: &Path, content: &str) {
    fs::write(path, content)
        .unwrap_or_else(|err| panic!("write executable {} failed: {err}", path.display()));
    make_executable(path);
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    let mut perms = fs::metadata(path)
        .unwrap_or_else(|err| panic!("metadata {} failed: {err}", path.display()))
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)
        .unwrap_or_else(|err| panic!("chmod {} failed: {err}", path.display()));
}

#[cfg(unix)]
struct TestLog {
    path: PathBuf,
}

#[cfg(unix)]
impl TestLog {
    fn new(root: &Path, name: &str) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = root.join("target/test-logs/hosted-setup-env-security");
        fs::create_dir_all(&dir).expect("create hosted setup env security log dir");
        Self {
            path: dir.join(format!("{name}-{stamp}.log")),
        }
    }

    fn write_output(&self, output: &std::process::Output) {
        let mut file = fs::File::create(&self.path)
            .unwrap_or_else(|err| panic!("create log {} failed: {err}", self.path.display()));
        writeln!(file, "status={}", output.status).expect("write status");
        writeln!(file, "stdout:\n{}", String::from_utf8_lossy(&output.stdout))
            .expect("write stdout");
        writeln!(file, "stderr:\n{}", String::from_utf8_lossy(&output.stderr))
            .expect("write stderr");
    }

    fn failure_hint(&self) -> String {
        format!("full output written to {}", self.path.display())
    }
}
