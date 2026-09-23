// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use crate::windows::report_test_diagnostic;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsHandle;
use std::process::Stdio;
use std::sync::mpsc;
use windows_sys::Win32::Foundation::{FILETIME, GetHandleInformation, HANDLE_FLAG_INHERIT};
use windows_sys::Win32::System::JobObjects::{
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JobObjectBasicAccountingInformation, OpenJobObjectW,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;
use windows_sys::Win32::System::Threading::{GetProcessTimes, QueryFullProcessImageNameW};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;
const ROLE: &str = "AH_ATOMIC_TEST_ROLE";
const DIRECTORY: &str = "AH_ATOMIC_TEST_DIRECTORY";
const TEST: &str = "AH_ATOMIC_TEST_NAME";
const TIMEOUT: Duration = Duration::from_secs(10);

struct Evidence {
    directory: PathBuf,
    file: File,
    path: PathBuf,
    passed: bool,
}
impl Evidence {
    fn new(test: &str) -> Result<Self> {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-proc-contain");
        std::fs::create_dir_all(&base)?;
        let directory = tempfile::Builder::new()
            .prefix("atomic-")
            .tempdir_in(base)?
            .keep()
            .canonicalize()?;
        Self::in_directory(directory, test)
    }
    fn in_directory(directory: PathBuf, role: &str) -> Result<Self> {
        let directory = directory.canonicalize()?;
        let path = directory.join(format!(
            "{role}-{}-{}.log",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let file = OpenOptions::new().write(true).create_new(true).open(&path)?;
        let mut evidence = Self {
            directory,
            file,
            path,
            passed: false,
        };
        evidence.record(format!("role={role}; test process={}", std::process::id()))?;
        Ok(evidence)
    }
    fn record(&mut self, value: impl std::fmt::Display) -> Result {
        writeln!(self.file, "{value}")?;
        self.file.flush()?;
        Ok(())
    }
}
impl Drop for Evidence {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if !self.passed || std::thread::panicking() {
            report_test_diagnostic(format_args!(
                "Atomic workload log: {} ({} bytes)",
                self.path.display(),
                self.file.metadata().map(|m| m.len()).unwrap_or(0)
            ));
        }
    }
}

fn publish(path: &Path, value: &serde_json::Value) -> Result {
    let pending = path.with_extension(format!("{}.pending", uuid::Uuid::new_v4()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&pending)?;
    serde_json::to_writer(&mut file, value)?;
    file.flush()?;
    drop(file);
    std::fs::rename(pending, path)?;
    Ok(())
}
fn wait_file(path: &Path) -> Result<serde_json::Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match std::fs::read(path) {
            Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if Instant::now() >= deadline {
            return Err(format!("fixture barrier deadline: {}", path.display()).into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn held_barrier(directory: &Path) -> Result {
    // The parent acts only after explicit readiness publication. This is a
    // watchdog, never a sleep-based selection of a crash boundary.
    wait_file(&directory.join("release-held"))?;
    Ok(())
}
fn wait_native_ready(
    path: &Path,
    child: &WindowsAtomicProcess,
    log: &mut Evidence,
) -> Result<serde_json::Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match std::fs::read(path) {
            Ok(bytes) => return Ok(serde_json::from_slice(&bytes)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        if let Some(status) = child.try_wait()? {
            log.record(format!("native root={} exited before readiness: {status}; owned child stdout/stderr retained in {}",child.id(),path.parent().ok_or("barrier parent missing")?.display()))?;
            return Err("native fixture exited before readiness".into());
        }
        if Instant::now() >= deadline {
            log.record(format!(
                "native root={} still live at readiness deadline",
                child.id()
            ))?;
            return Err("native fixture readiness deadline".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn pipe() -> io::Result<(File, OwnedHandle)> {
    let (mut read, mut write) = (std::ptr::null_mut(), std::ptr::null_mut());
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((File::from(owned(read)?), owned(write)?))
}
struct Reader {
    result: mpsc::Receiver<io::Result<Vec<u8>>>,
    join: Option<std::thread::JoinHandle<()>>,
    cleanup: Vec<WindowsCommandJob>,
    evidence: PathBuf,
}
impl Reader {
    fn start(mut pipe: impl Read + Send + 'static) -> io::Result<Self> {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-proc-contain")
            .canonicalize()?;
        let (mut output, evidence) = tempfile::Builder::new()
            .prefix("atomic-pipe-")
            .suffix(".log")
            .tempfile_in(base)?
            .keep()
            .map_err(|error| error.error)?;
        let (tx, result) = mpsc::channel();
        let join = std::thread::spawn(move || {
            let mut data = Vec::new();
            let result = (|| -> io::Result<Vec<u8>> {
                let mut buffer = [0; 4096];
                loop {
                    let count = pipe.read(&mut buffer)?;
                    if count == 0 {
                        break;
                    }
                    output.write_all(&buffer[..count])?;
                    output.flush()?;
                    data.extend_from_slice(&buffer[..count]);
                }
                Ok(data)
            })();
            let _ = tx.send(result);
        });
        Ok(Self {
            result,
            join: Some(join),
            cleanup: Vec::new(),
            evidence,
        })
    }
    fn bind(&mut self, owner: &WindowsCommandJob) {
        self.cleanup.push(owner.clone());
    }
    fn finish(&mut self) -> Result<Vec<u8>> {
        let data = match self.result.recv_timeout(TIMEOUT) {
            Ok(data) => data,
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(
                "pipe reader stopped without returning a result",
            )),
            Err(mpsc::RecvTimeoutError::Timeout) => return Err("owned pipe reader deadline".into()),
        };
        if let Some(join) = self.join.take() {
            let joined = join.join();
            if data.is_ok() && joined.is_err() {
                return Err("owned pipe reader panicked".into());
            }
        }
        Ok(data?)
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        if self.join.is_some() {
            report_test_diagnostic(format_args!(
                "Atomic pipe output: {} ({} bytes)",
                self.evidence.display(),
                self.evidence.metadata().map(|m| m.len()).unwrap_or(0)
            ));
            // A test assertion/setup/read failure is still an owned cleanup
            // path. Request and confirm exact work retirement before reader
            // join; never count this fallback as the primary observation.
            for owner in &self.cleanup {
                if let Err(error) = owner.terminate_and_wait(TIMEOUT) {
                    report_test_diagnostic(format_args!(
                        "atomic reader fallback retirement failed: {error}"
                    ));
                }
            }
            if let Err(error) = self.finish() {
                report_test_diagnostic(format_args!(
                    "atomic reader fallback join failed: {error}; NOT retirement evidence"
                ));
            }
        }
    }
}
struct Live(WindowsAtomicProcess);
impl Drop for Live {
    fn drop(&mut self) {
        if let Err(error) = self.0.control.terminate_and_wait(TIMEOUT) {
            report_test_diagnostic(format_args!("exact atomic fixture fallback: {error}"));
        }
    }
}
struct Outer(WindowsCommandProcess);
impl Drop for Outer {
    fn drop(&mut self) {
        if let Err(error) = self.0.control.terminate_and_wait(TIMEOUT) {
            report_test_diagnostic(format_args!("exact outer fixture fallback: {error}"));
        }
    }
}
fn guard_spawn(
    result: std::result::Result<WindowsAtomicProcess, WindowsCommandSpawnError>,
) -> Result<Live> {
    match result {
        Ok(child) => Ok(Live(child)),
        Err(error) => {
            error.retire(TIMEOUT)?;
            Err(error.into())
        }
    }
}
fn scope(directory: &Path) -> io::Result<PrivateWorkloadScope> {
    PrivateWorkloadScope::new([directory.to_path_buf()])
}
fn args(test: &str) -> Vec<OsString> {
    [
        "--exact",
        "--nocapture",
        "--test-threads=1",
        "--color=never",
        "--",
        test,
    ]
    .map(OsString::from)
    .to_vec()
}
fn command(test: &str, role: &str, directory: &Path) -> Result<WindowsAtomicCommand> {
    let directory = directory.canonicalize()?;
    let output = |suffix: &str| -> io::Result<WindowsStdio> {
        Ok(WindowsStdio::Handle(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(directory.join(format!("child-{role}-{}.{suffix}", uuid::Uuid::new_v4())))?
                .into(),
        ))
    };
    Ok(WindowsAtomicCommand {
        executable: std::env::current_exe()?.canonicalize()?,
        args: args(test),
        cwd: directory.canonicalize()?,
        environment: WindowsEnvironment::Inherit(vec![
            // libtest1.92 probes terminfo before honoring --color. These are
            // headless fixture roles, not terminal-discovery tests. Remove only
            // this fixture input; production environment inheritance is intact.
            // https://github.com/rust-lang/rust/blob/1.92.0/library/test/src/console.rs#L265
            // https://github.com/rust-lang/rust/blob/1.92.0/library/test/src/term/terminfo/mod.rs#L59
            ("TERM".into(), None),
            (ROLE.into(), Some(role.into())),
            (DIRECTORY.into(), Some(directory.as_os_str().to_owned())),
            (TEST.into(), Some(test.into())),
        ]),
        stdin: WindowsStdio::Null,
        stdout: output("stdout")?,
        stderr: output("stderr")?,
        publication_reached: None,
    })
}
fn observe_publication(command: &mut WindowsAtomicCommand) -> Arc<std::sync::atomic::AtomicBool> {
    let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
    command.publication_reached = Some(reached.clone());
    reached
}
fn add_env(command: &mut WindowsAtomicCommand, name: &str, value: OsString) {
    match &mut command.environment {
        WindowsEnvironment::Inherit(values) => values.push((name.into(), Some(value))),
        WindowsEnvironment::Replace(values) => values.push((name.into(), value)),
    }
}
fn child_context() -> Result<Option<(String, String, PathBuf, Evidence)>> {
    let Some(role) = std::env::var_os(ROLE) else {
        let args: Vec<_> = std::env::args_os().collect();
        if let Some(index) = args.iter().position(|arg| arg == "AH_ATOMIC_EMPTY_CHILD") {
            let directory = PathBuf::from(args.get(index + 1).ok_or("empty-env directory absent")?);
            let test = args
                .iter()
                .find_map(|arg| {
                    arg.to_str().filter(|arg| arg.starts_with("windows::atomic_launch::tests::"))
                })
                .ok_or("empty-env test absent")?
                .to_owned();
            let log = Evidence::in_directory(directory.clone(), "empty-env")?;
            return Ok(Some(("semantics".into(), test, directory, log)));
        }
        return Ok(None);
    };
    let role = role.into_string().map_err(|_| "bad fixture role")?;
    let directory = PathBuf::from(std::env::var_os(DIRECTORY).ok_or("fixture directory absent")?);
    let test = std::env::var(TEST)?;
    let log = Evidence::in_directory(directory.clone(), &role)?;
    Ok(Some((role, test, directory, log)))
}
fn birth(process: &OwnedHandle) -> Result<u64> {
    let mut created = FILETIME::default();
    let mut exited = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    if unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}
fn image_name(process: &OwnedHandle) -> Result<PathBuf> {
    let mut value = vec![0; 32768];
    let mut len = value.len() as u32;
    if unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, value.as_mut_ptr(), &mut len)
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(PathBuf::from(OsString::from_wide(&value[..len as usize])))
}
fn exact_member(pid: u32, job: &OwnedHandle, expected_birth: Option<u64>) -> Result<OwnedHandle> {
    let process = owned(unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            pid,
        )
    })?;
    assert_membership(&process, job, true)?;
    assert_eq!(
        unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    if let Some(expected) = expected_birth {
        assert_eq!(birth(&process)?, expected);
    }
    assert_eq!(
        image_name(&process)?.canonicalize()?,
        std::env::current_exe()?.canonicalize()?
    );
    Ok(process)
}
fn assert_membership(process: &OwnedHandle, job: &OwnedHandle, expected: bool) -> Result {
    let mut member = 0;
    if unsafe { IsProcessInJob(process.as_raw_handle(), job.as_raw_handle(), &mut member) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    assert_eq!(
        member != 0,
        expected,
        "exact retained process/Job membership"
    );
    Ok(())
}
fn query_job(classifier: &SessionClassifier) -> Result<(OwnedHandle, PathBuf)> {
    let (record, name) = classifier.test_publication()?;
    let wide: Vec<_> = name.encode_utf16().chain([0]).collect();
    Ok((
        owned(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide.as_ptr()) })?,
        record.to_path_buf(),
    ))
}
fn assert_empty(job: &OwnedHandle) -> Result {
    assert!(query_members(job.as_raw_handle(), Instant::now() + TIMEOUT)?.is_empty());
    Ok(())
}
fn accounting(job: &OwnedHandle) -> Result<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    if unsafe {
        QueryInformationJobObject(
            job.as_raw_handle(),
            JobObjectBasicAccountingInformation,
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
            std::mem::size_of_val(&info) as u32,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    Ok(info)
}

struct AmbientSentinel {
    child: NativeChild,
    subdivision: OwnedHandle,
    reader: Reader,
}
fn ambient_sentinel(
    test: &str,
    directory: &Path,
    outer: &WindowsCommandJob,
) -> Result<AmbientSentinel> {
    let directory = directory.join("ambient-sentinel");
    std::fs::create_dir(&directory)?;
    let mut command = command(test, "sentinel", &directory)?;
    let (read, write) = pipe()?;
    command.stdout = WindowsStdio::Handle(write);
    let mut reader = Reader::start(read)?;
    reader.bind(outer);
    // Reuse native creation and its explicit stdio allowlist. This neutral
    // unnamed subdivision is a sibling of the tested inner Job, not a new
    // kill-on-close owner. Only the retained ambient outer owner retires it.
    // A legacy inheriting spawn could acquire the tested spawner's pipe even
    // when its own stdout was redirected; HANDLE_LIST prevents that here.
    let subdivision = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
    let child = create_native(Prepared::new(command)?, &outer.1.job, &subdivision, || {
        Ok(())
    })?;
    resume_primary(&child.thread)?;
    let ready = wait_file(&directory.join("sentinel-ready"))?;
    assert_eq!(ready["pid"].as_u64(), Some(u64::from(child.pid)));
    // Open against the exact ambient Job and check live object, image and birth
    // before treating a published PID as this sentinel's identity.
    let witness = exact_member(child.pid, &outer.1.job, Some(birth(&child.process)?))?;
    assert_membership(&witness, &subdivision, true)?;
    Ok(AmbientSentinel {
        child,
        subdivision,
        reader,
    })
}

fn ordinary_role(role: &str, test: &str, directory: &Path, log: &mut Evidence) -> Result {
    if role == "leaf" {
        // Readiness covers the tail bytes too: the controller may retire the
        // owned tree immediately after observing this barrier.
        std::io::stdout().write_all(b"owned-leaf-tail\n")?;
        std::io::stdout().flush()?;
        publish(
            &directory.join("leaf-ready"),
            &serde_json::json!({"pid":std::process::id()}),
        )?;
        held_barrier(directory)?;
        return Ok(());
    }
    if role == "sentinel" {
        std::io::stdout().write_all(b"ambient-sentinel-tail\n")?;
        std::io::stdout().flush()?;
        publish(
            &directory.join("sentinel-ready"),
            &serde_json::json!({"pid":std::process::id()}),
        )?;
        held_barrier(directory)?;
        return Ok(());
    }
    if role == "root" || role == "root-exits" {
        let descendant_stderr = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join(format!("leaf-{}.stderr", uuid::Uuid::new_v4())))?;
        let mut descendant = Command::new(std::env::current_exe()?);
        descendant
            .args(args(test))
            .env(ROLE, "leaf")
            .env(TEST, test)
            .env(DIRECTORY, directory)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::from(descendant_stderr))
            .creation_flags(CREATE_NO_WINDOW);
        let mut descendant = descendant.spawn()?;
        wait_file(&directory.join("leaf-ready"))?;
        publish(
            &directory.join("root-ready"),
            &serde_json::json!({"root":std::process::id(), "leaf":descendant.id()}),
        )?;
        log.record(format!(
            "root live; exact created descendant={}",
            descendant.id()
        ))?;
        if role == "root-exits" {
            wait_file(&directory.join("allow-root-exit"))?;
            return Ok(());
        }
        let result = held_barrier(directory);
        let _ = descendant.kill();
        let _ = descendant.wait();
        result?;
        return Ok(());
    }
    if role == "semantics" {
        let mut input = String::new();
        std::io::stdin().read_to_string(&mut input)?;
        let tested_args: Vec<_> =
            std::env::args_os().map(|a| a.encode_wide().collect::<Vec<_>>()).collect();
        let env = inherited_environment()?;
        let mut expected_block = Vec::new();
        for (name, value) in &env {
            expected_block.extend(name);
            expected_block.push(61);
            expected_block.extend(value);
            expected_block.push(0);
        }
        if expected_block.is_empty() {
            expected_block.push(0);
        }
        expected_block.push(0);
        assert!(
            environment_block(WindowsEnvironment::Inherit(Vec::new()))? == expected_block,
            "native inherited snapshot must preserve hidden drive entries as well as ordinary entries"
        );
        // Inspect only synthetic entries; never record the ambient environment.
        let selected: Vec<_> = env
            .iter()
            .filter(|(name, _)| {
                let name = String::from_utf16_lossy(name);
                matches!(
                    name.to_ascii_lowercase().as_str(),
                    "ah_atomic_test_role"
                        | "ah_atomic_test_directory"
                        | "ah_atomic_test_name"
                        | "ah_atomic_case"
                ) || name == "=Q:"
                    || name == "ÉCASE"
                    || name == "écase"
            })
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        publish(
            &directory.join("semantics.json"),
            &serde_json::json!({"args":tested_args,"cwd":std::env::current_dir()?,"input":input,"selected":selected,"entry_count":env.len()}),
        )?;
        std::io::stdout().write_all(b"atomic stdout exact\n")?;
        std::io::stdout().flush()?;
        std::io::stderr().write_all(b"atomic stderr exact\n")?;
        std::io::stderr().flush()?;
        return Ok(());
    }
    if role == "membership" {
        // First fixture action after the test harness enters the child: kernel
        // membership and published private-root policy, before releasing work.
        assert!(current_process_is_session_member()?);
        assert!(current_private_service_scope(&[directory.join("private-service")])?.is_some());
        let denied: usize = std::env::var("AH_ATOMIC_DENIED_HANDLE")?.parse()?;
        let mut flags = 0;
        let unrelated_inherited =
            unsafe { GetHandleInformation(denied as HANDLE, &mut flags) } != 0;
        // A numerical slot may be reused by the runtime; testing the pipe's
        // identity is done by EOF after dropping the spawner's original writer.
        publish(
            &directory.join("membership-ready"),
            &serde_json::json!({"pid":std::process::id(),"slot_present":unrelated_inherited}),
        )?;
        held_barrier(directory)?;
        return Ok(());
    }
    Err(format!("unknown atomic fixture role {role}").into())
}

#[test]
fn test_windows_workload_atomic_launch_preserves_argv_env_cwd_stdio() -> Result {
    const NAME: &str = "windows::atomic_launch::tests::test_windows_workload_atomic_launch_preserves_argv_env_cwd_stdio";
    if let Some((role, test, directory, mut log)) = child_context()? {
        ordinary_role(&role, &test, &directory, &mut log)?;
        log.passed = true;
        return Ok(());
    }
    let mut log = Evidence::new("semantics")?;
    let synthetic: Vec<OsString> = [
        "",
        "spaces in argument",
        "quote\"here",
        "trailing\\",
        "two\\\\\"quote",
        "🦀 Ελληνικά",
        "& | < > %PATH% $()",
    ]
    .map(Into::into)
    .to_vec();
    for replace in [false, true] {
        let directory = log.directory.join(if replace { "replace" } else { "inherit" });
        std::fs::create_dir(&directory)?;
        let mut command = command(NAME, "semantics", &directory)?;
        command.args.extend(synthetic.clone());
        if replace {
            command.environment = WindowsEnvironment::Replace(vec![
                (ROLE.into(), "semantics".into()),
                (TEST.into(), NAME.into()),
                (DIRECTORY.into(), directory.as_os_str().into()),
            ]);
        }
        add_env(&mut command, "AH_ATOMIC_CASE", "old".into());
        add_env(&mut command, "ah_atomic_case", "new".into());
        add_env(&mut command, "ÉCASE", "old".into());
        add_env(&mut command, "écase", "new-unicode".into());
        add_env(&mut command, "=Q:", directory.as_os_str().into());
        let (input, input_writer) = pipe()?;
        let mut input_writer = File::from(input_writer);
        let (output, output_writer) = pipe()?;
        let (error, error_writer) = pipe()?;
        command.stdin = WindowsStdio::Handle(input.into());
        command.stdout = WindowsStdio::Handle(output_writer);
        command.stderr = WindowsStdio::Handle(error_writer);
        let mut stdout = Reader::start(output)?;
        let mut stderr = Reader::start(error)?;
        let publication = observe_publication(&mut command);
        let live = guard_spawn(command.spawn_private_workload(scope(&directory)?))?;
        stdout.bind(&live.0.control);
        stderr.bind(&live.0.control);
        assert!(publication.load(std::sync::atomic::Ordering::SeqCst));
        input_writer.write_all(b"synthetic stdin bytes")?;
        drop(input_writer);
        let result = (|| -> Result {
            let observed = wait_file(&directory.join("semantics.json"))?;
            let actual_args: Vec<Vec<u16>> = serde_json::from_value(observed["args"].clone())?;
            assert_eq!(
                &actual_args[actual_args.len() - synthetic.len()..],
                synthetic
                    .iter()
                    .map(|v| v.encode_wide().collect::<Vec<_>>())
                    .collect::<Vec<_>>()
            );
            assert_eq!(
                PathBuf::from(observed["cwd"].as_str().ok_or("cwd absent")?).canonicalize()?,
                directory.canonicalize()?
            );
            assert_eq!(observed["input"], "synthetic stdin bytes");
            let entries: Vec<(Vec<u16>, Vec<u16>)> =
                serde_json::from_value(observed["selected"].clone())?;
            for (name, value) in [("ah_atomic_case", "new"), ("écase", "new-unicode")] {
                let matching: Vec<_> = entries
                    .iter()
                    .filter(|(key, _)| {
                        compare_names(key, &name.encode_utf16().collect::<Vec<_>>())
                            .is_ok_and(|v| v == Ordering::Equal)
                    })
                    .collect();
                assert_eq!(matching.len(), 1);
                assert_eq!(matching[0].1, value.encode_utf16().collect::<Vec<_>>());
            }
            assert!(
                entries
                    .iter()
                    .any(|(name, _)| name == &"=Q:".encode_utf16().collect::<Vec<_>>())
            );
            if replace {
                assert_eq!(observed["entry_count"], 6);
            }
            let root = live.0.control.1.root.clone();
            wait_until(&root, Instant::now() + TIMEOUT)?;
            assert_eq!(live.0.try_wait()?.and_then(|s| s.code()), Some(0));
            let out = stdout.finish()?;
            let err = stderr.finish()?;
            assert!(
                out.windows(b"atomic stdout exact\n".len())
                    .any(|s| s == b"atomic stdout exact\n")
            );
            assert_eq!(err, b"atomic stderr exact\n");
            live.0.control.terminate_and_wait(TIMEOUT)?;
            log.record(format!("replace={replace}: argv/cwd/stdio/ordinal-case/drive-entry pass; exact root exit0; EOF readers joined; Job retired"))?;
            Ok(())
        })();
        if result.is_err() {
            live.0.control.terminate_and_wait(TIMEOUT)?;
            if stdout.join.is_some() {
                let _ = stdout.finish();
            }
            if stderr.join.is_some() {
                let _ = stderr.finish();
            }
        }
        result?;
    }
    // Syntax denial is before classifier publication or process allocation.
    let empty_directory = log.directory.join("empty");
    std::fs::create_dir(&empty_directory)?;
    let mut empty = command(NAME, "semantics", &empty_directory)?;
    empty.environment = WindowsEnvironment::Replace(Vec::new());
    empty.args.extend([
        OsString::from("AH_ATOMIC_EMPTY_CHILD"),
        empty_directory.as_os_str().to_owned(),
    ]);
    let (read, write) = pipe()?;
    empty.stdout = WindowsStdio::Handle(write);
    let mut reader = Reader::start(read)?;
    let child = guard_spawn(empty.spawn_private_workload(scope(&empty_directory)?))?;
    reader.bind(&child.0.control);
    let observed = wait_file(&empty_directory.join("semantics.json"))?;
    assert_eq!(observed["entry_count"], 0);
    wait_until(&child.0.control.1.root, Instant::now() + TIMEOUT)?;
    assert_eq!(child.0.try_wait()?.and_then(|s| s.code()), Some(0));
    reader.finish()?;
    child.0.control.terminate_and_wait(TIMEOUT)?;
    log.record("actual cleared native environment: zero entries; natural exit0, EOF reader joined and Job retired")?;
    for (case, expected) in [
        (
            "relative",
            "native launch requires an absolute bounded path",
        ),
        ("shell", "native launch supports only resolved .exe files"),
        ("nul-arg", "native launch string contains NUL"),
        ("bad-key", "invalid native environment entry"),
        ("long-command", "native command line exceeds Windows limit"),
        ("nul-value", "native launch string contains NUL"),
        (
            "aggregate-env",
            "native environment exceeds preparation bound",
        ),
    ] {
        let mut command = command(NAME, "semantics", &log.directory)?;
        match case {
            "relative" => command.executable = PathBuf::from("relative.exe"),
            "shell" => {
                command.executable.set_extension("cmd");
            }
            "nul-arg" => command.args.push(OsString::from_wide(&[97, 0, 98])),
            "bad-key" => add_env(&mut command, "BAD=KEY", "x".into()),
            "long-command" => command.args.push("x".repeat(MAX_COMMAND_UNITS).into()),
            "aggregate-env" => {
                add_env(
                    &mut command,
                    "AH_ATOMIC_BIG_A",
                    "x".repeat(MAX_ENV_UNITS / 2).into(),
                );
                add_env(
                    &mut command,
                    "AH_ATOMIC_BIG_B",
                    "x".repeat(MAX_ENV_UNITS / 2).into(),
                );
            }
            _ => add_env(&mut command, "VALID", OsString::from_wide(&[0])),
        }
        let publication = observe_publication(&mut command);
        let error = match command.spawn_private_workload(scope(&log.directory)?) {
            Err(error) => error,
            Ok(child) => {
                child.control.terminate_and_wait(TIMEOUT)?;
                return Err("invalid native input was accepted".into());
            }
        };
        assert!(error.pending.is_none());
        assert_eq!(error.cause.kind(), io::ErrorKind::InvalidInput, "{case}");
        assert_eq!(error.cause.raw_os_error(), None, "{case}");
        assert_eq!(error.cause.to_string(), expected, "{case}");
        assert!(
            !publication.load(std::sync::atomic::Ordering::SeqCst),
            "{case}"
        );
        log.record(format!(
            "invalid {case}: exact InvalidInput/no OS error; publication not reached; no allocated cleanup capability; {}",
            error.cause
        ))?;
    }
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_workload_atomic_launch_owned_before_first_instruction() -> Result {
    const NAME: &str = "windows::atomic_launch::tests::test_windows_workload_atomic_launch_owned_before_first_instruction";
    if let Some((role, test, directory, mut log)) = child_context()? {
        ordinary_role(&role, &test, &directory, &mut log)?;
        log.passed = true;
        return Ok(());
    }
    let mut log = Evidence::new("membership")?;
    // Retain a genuinely inheritable unrelated pipe writer. Inbound HANDLE_LIST
    // must exclude it, even while the native child remains live at its barrier.
    let (unrelated_reader, unrelated_writer) = pipe()?;
    let inheritable = inheritable_copy(&unrelated_writer)?;
    let mut flags = 0;
    assert_ne!(
        unsafe { GetHandleInformation(inheritable.as_raw_handle(), &mut flags) },
        0
    );
    assert_ne!(flags & HANDLE_FLAG_INHERIT, 0);
    let mut launch = command(NAME, "membership", &log.directory)?;
    add_env(
        &mut launch,
        "AH_ATOMIC_DENIED_HANDLE",
        (inheritable.as_raw_handle() as usize).to_string().into(),
    );
    let mut phases = Vec::new();
    let mut retained = None;
    let live = guard_spawn(
        launch.spawn_with(scope(&log.directory)?, |step, classifier, root| {
            phases.push(step);
            // Inspect the actual administrative creation handle, not the
            // query-only observer opened below, at every publication boundary.
            let mut classifier_flags = 0;
            assert_ne!(
                unsafe {
                    GetHandleInformation(
                        classifier.creation_job().as_raw_handle(),
                        &mut classifier_flags,
                    )
                },
                0
            );
            assert_eq!(classifier_flags & HANDLE_FLAG_INHERIT, 0);
            let (query, record) =
                query_job(classifier).map_err(|e| io::Error::other(e.to_string()))?;
            if step == AtomicStep::BeforeCreate {
                assert_eq!(
                    accounting(&query).map_err(|e| io::Error::other(e.to_string()))?.TotalProcesses,
                    0
                );
            }
            if let Some(root) = root {
                let mut member = 0;
                assert_ne!(
                    unsafe {
                        IsProcessInJob(root.as_raw_handle(), query.as_raw_handle(), &mut member)
                    },
                    0
                );
                assert_ne!(member, 0);
                assert_eq!(
                    unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
                    WAIT_TIMEOUT
                );
            }
            if step == AtomicStep::PublishedBeforeResume {
                super::super::session_classifier::test_validate_witness(&record)?;
                retained = Some(query);
            }
            Ok(())
        }),
    )?;
    wait_native_ready(&log.directory.join("membership-ready"), &live.0, &mut log)?;
    assert_eq!(
        phases,
        vec![
            AtomicStep::BeforeCreate,
            AtomicStep::CreatedSuspended,
            AtomicStep::PublishedBeforeResume
        ]
    );
    let query = retained.ok_or("query missing")?;
    let root = exact_member(live.0.id(), &query, Some(birth(&live.0.control.1.root)?))?;
    // Original handle flags never changed; duplicate and original dropped while
    // exact child remains live. EOF proves no alias of this unrelated writer.
    let mut original_flags = 0;
    assert_ne!(
        unsafe { GetHandleInformation(unrelated_writer.as_raw_handle(), &mut original_flags) },
        0
    );
    assert_eq!(original_flags & HANDLE_FLAG_INHERIT, 0);
    drop(inheritable);
    drop(unrelated_writer);
    let mut unrelated = Reader::start(unrelated_reader)?;
    unrelated.bind(&live.0.control);
    assert!(unrelated.finish()?.is_empty());
    assert_eq!(
        unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    // The classifier creation handle was checked at each boundary above;
    // also inspect the retained kill-on-close ancestor capability here.
    {
        let handle = &live.0.control.1.job;
        let mut flags = 0;
        assert_ne!(
            unsafe { GetHandleInformation(handle.as_raw_handle(), &mut flags) },
            0
        );
        assert_eq!(flags & HANDLE_FLAG_INHERIT, 0);
    }
    live.0.control.terminate_and_wait(TIMEOUT)?;
    wait_until(&root, Instant::now() + TIMEOUT)?;
    assert_empty(&query)?;
    log.record("exact live child observed in kernel classifier before resume and after publication; classifier creation handle and kill-on-close ancestor noninheritable; unrelated inheritable pipe EOF joined while child live; private Job retired")?;
    // Two actual new-path launches overlap while BOTH sets of inheritable
    // duplicates exist. Retiring one must yield EOF with its sibling still live.
    // This does not claim isolation from concurrent legacy inheriting launchers.
    let (tx_a, rx_a) = mpsc::channel();
    let (tx_b, rx_b) = mpsc::channel();
    let mut jobs = Vec::new();
    for (label, tx, rx) in [("concurrent-a", tx_a, rx_b), ("concurrent-b", tx_b, rx_a)] {
        let directory = log.directory.join(label);
        std::fs::create_dir(&directory)?;
        let mut command = command(NAME, "membership", &directory)?;
        add_env(&mut command, "AH_ATOMIC_DENIED_HANDLE", "0".into());
        let (read, write) = pipe()?;
        command.stdout = WindowsStdio::Handle(write);
        let scope = scope(&directory)?;
        jobs.push((
            directory,
            std::thread::spawn(move || -> io::Result<(WindowsAtomicProcess, Reader)> {
                let mut reader = Reader::start(read)?;
                let result = command.spawn_with(scope, |step, _, _| {
                    if step == AtomicStep::BeforeCreate {
                        tx.send(())
                            .map_err(|_| io::Error::other("concurrent launch peer absent"))?;
                        rx.recv_timeout(TIMEOUT)
                            .map_err(|_| io::Error::other("concurrent launch overlap deadline"))?;
                    }
                    Ok(())
                });
                match result {
                    Ok(child) => {
                        reader.bind(&child.control);
                        Ok((child, reader))
                    }
                    Err(error) => {
                        error.retire(TIMEOUT)?;
                        Err(io::Error::other(error.to_string()))
                    }
                }
            }),
        ));
    }
    let mut concurrent = Vec::new();
    let mut creation_errors = Vec::new();
    for (directory, join) in jobs {
        match join.join() {
            Ok(Ok((child, reader))) => concurrent.push((Live(child), reader, directory)),
            Ok(Err(error)) => creation_errors.push(error.to_string()),
            Err(_) => creation_errors.push("concurrent creator panic".into()),
        }
    }
    if !creation_errors.is_empty() {
        return Err(format!("concurrent creation failures: {creation_errors:?}").into());
    }
    for (child, _, directory) in &concurrent {
        wait_native_ready(&directory.join("membership-ready"), &child.0, &mut log)?;
    }
    assert_eq!(concurrent.len(), 2);
    concurrent[0].0.0.control.terminate_and_wait(TIMEOUT)?;
    concurrent[0].1.finish()?;
    assert_eq!(
        unsafe { WaitForSingleObject(concurrent[1].0.0.control.1.root.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    concurrent[1].0.0.control.terminate_and_wait(TIMEOUT)?;
    concurrent[1].1.finish()?;
    log.record("two concurrent native launches overlapped at final pre-CreateProcess barrier; first output EOF joined while exact second root live; both retired/joined")?;
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_workload_atomic_launch_failure_retains_cleanup() -> Result {
    const NAME: &str = "windows::atomic_launch::tests::test_windows_workload_atomic_launch_failure_retains_cleanup";
    if let Some((role, test, directory, mut log)) = child_context()? {
        ordinary_role(&role, &test, &directory, &mut log)?;
        log.passed = true;
        return Ok(());
    }
    let mut log = Evidence::new("failure")?;
    for failure in [
        AtomicStep::BeforeCreate,
        AtomicStep::CreatedSuspended,
        AtomicStep::PublishedBeforeResume,
    ] {
        let mut command = command(NAME, "membership", &log.directory)?;
        let (read, write) = pipe()?;
        command.stdout = WindowsStdio::Handle(write);
        let mut reader = Reader::start(read)?;
        let mut witness = None;
        let mut query = None;
        let mut record = None;
        let result = command.spawn_with(scope(&log.directory)?, |step, classifier, root| {
            if step == failure {
                let (held, path) =
                    query_job(classifier).map_err(|e| io::Error::other(e.to_string()))?;
                query = Some(held);
                record = Some(path);
                if let Some(root) = root {
                    witness = Some(root.try_clone()?);
                }
                return Err(io::Error::from_raw_os_error(1234));
            }
            Ok(())
        });
        let error = match result {
            Err(error) => error,
            Ok(child) => {
                child.control.terminate_and_wait(TIMEOUT)?;
                return Err("fault not injected".into());
            }
        };
        if let Some(owner) = &error.pending {
            reader.bind(owner);
        }
        assert_eq!(error.cause.raw_os_error(), Some(1234));
        if let Some(root) = &witness {
            assert_eq!(
                unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
            assert!(error.pending.is_some());
        } else {
            assert!(error.pending.is_none());
        }
        error.retire(TIMEOUT)?;
        error.retire(TIMEOUT)?;
        if let Some(root) = &witness {
            wait_until(root, Instant::now() + TIMEOUT)?;
        }
        let query = query.ok_or("failure query missing")?;
        assert_empty(&query)?;
        if failure == AtomicStep::BeforeCreate {
            assert_eq!(accounting(&query)?.TotalProcesses, 0);
        }
        assert!(reader.finish()?.is_empty());
        assert!(!record.ok_or("record missing")?.exists());
        log.record(format!("fault={failure:?}; original OS1234 retained; allocated={}; exact retirement/empty query/reader EOF join before fallback",witness.is_some()))?;
    }
    // Genuine CreateProcess error (not a Rust hook): a non-PE .exe passes native
    // filename validation but Windows rejects allocation. Preserve its OS cause.
    let bad = log.directory.join("not-a-pe.exe");
    std::fs::write(&bad, b"not an executable")?;
    let mut invalid_pe = command(NAME, "membership", &log.directory)?;
    invalid_pe.executable = bad;
    let error = match invalid_pe.spawn_private_workload(scope(&log.directory)?) {
        Err(error) => error,
        Ok(child) => {
            child.control.terminate_and_wait(TIMEOUT)?;
            return Err("invalid PE launched".into());
        }
    };
    let mut control_command = Command::new(log.directory.join("not-a-pe.exe"));
    control_command
        .current_dir(&log.directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let native_error = match WindowsCommandJob::spawn(control_command) {
        Err(error) => {
            error.retire(TIMEOUT)?;
            error.cause.raw_os_error().ok_or("native invalid-PE control omitted OS error")?
        }
        Ok(child) => {
            child.control.terminate_and_wait(TIMEOUT)?;
            return Err("native invalid-PE control unexpectedly allocated".into());
        }
    };
    assert_eq!(error.cause.raw_os_error(), Some(native_error));
    assert!(error.pending.is_none());
    log.record(format!("actual CreateProcessW invalid-PE OS{native_error} preserved exactly against independent std::Command native control; no process capability"))?;
    let mut bad_stdio = command(NAME, "membership", &log.directory)?;
    bad_stdio.stdout = WindowsStdio::Handle(owned(unsafe {
        CreateJobObjectW(std::ptr::null(), std::ptr::null())
    })?);
    let publication = observe_publication(&mut bad_stdio);
    let error = match bad_stdio.spawn_private_workload(scope(&log.directory)?) {
        Err(error) => error,
        Ok(child) => {
            child.control.terminate_and_wait(TIMEOUT)?;
            return Err("administrative handle accepted as stdio".into());
        }
    };
    assert!(error.pending.is_none());
    assert_eq!(error.cause.kind(), io::ErrorKind::InvalidInput);
    assert_eq!(error.cause.raw_os_error(), None);
    assert_eq!(
        error.cause.to_string(),
        "native stdio requires a file, pipe, or character-device handle"
    );
    assert!(!publication.load(std::sync::atomic::Ordering::SeqCst));
    log.record(
        "real Job-as-stdio exact InvalidInput cause; publication not reached; no allocation",
    )?;
    for case in ["invalid-handle", "count2", "count0"] {
        let directory = log.directory.join(case);
        std::fs::create_dir(&directory)?;
        let mut command = command(NAME, "leaf", &directory)?;
        let (read, write) = pipe()?;
        command.stdout = WindowsStdio::Handle(write);
        let mut reader = Reader::start(read)?;
        let result = command.spawn_with_resumer(
            scope(&directory)?,
            |_, _, _| Ok(()),
            |thread| {
                if case == "count2" {
                    assert_eq!(
                        unsafe {
                            windows_sys::Win32::System::Threading::SuspendThread(
                                thread.as_raw_handle(),
                            )
                        },
                        1
                    );
                    resume_primary(thread)
                } else if case == "count0" {
                    // Both resumes use the real exact primary-thread handle.
                    // Readiness proves execution (and flushed output) before
                    // ResumeThread must report an already-running count of 0.
                    resume_primary(thread)?;
                    wait_file(&directory.join("leaf-ready"))
                        .map_err(|error| io::Error::other(error.to_string()))?;
                    resume_primary(thread)
                } else {
                    // Real wrong-object ResumeThread error, not a fabricated errno.
                    let invalid =
                        owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
                    resume_primary(&invalid)
                }
            },
        );
        let error = match result {
            Err(error) => error,
            Ok(child) => {
                child.control.terminate_and_wait(TIMEOUT)?;
                return Err("invalid resume returned success".into());
            }
        };
        let pending = error.pending.as_ref().ok_or("resume error lost exact cleanup")?;
        reader.bind(pending);
        let root = pending.1.root.clone();
        assert_eq!(
            unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
            WAIT_TIMEOUT
        );
        if case != "invalid-handle" {
            assert_eq!(error.cause.kind(), io::ErrorKind::Other);
            assert_eq!(error.cause.raw_os_error(), None);
            assert_eq!(
                error.cause.to_string(),
                "atomic primary thread had unexpected suspend count"
            );
        } else {
            assert_eq!(error.cause.raw_os_error(), Some(6));
        }
        if case == "count0" {
            let ready = wait_file(&directory.join("leaf-ready"))?;
            assert_eq!(
                ready["pid"].as_u64(),
                Some(u64::from(unsafe { GetProcessId(root.as_raw_handle()) }))
            );
        }
        log.record(format!("actual ResumeThread {case}: exact error={}; retained live root={} birth={}; cleanup pending before retirement",error.cause,unsafe { GetProcessId(root.as_raw_handle()) },birth(&root)?))?;
        error.retire(TIMEOUT)?;
        wait_until(&root, Instant::now() + TIMEOUT)?;
        assert_empty(&pending.1.job)?;
        let output = reader.finish()?;
        if case == "count0" {
            assert_eq!(
                output
                    .windows(b"owned-leaf-tail\n".len())
                    .filter(|bytes| *bytes == b"owned-leaf-tail\n")
                    .count(),
                1,
                "the running fixture flushed exactly one leaf tail before readiness"
            );
        } else {
            assert!(output.is_empty());
        }
        assert!(reader.join.is_none());
        log.record(format!("actual ResumeThread rejection {case}; original error retained; root signal/empty Job/EOF join before fallback; output={} bytes",output.len()))?;
    }
    let bad_reader = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(log.directory.join("write-only-reader"))?;
    let mut independent = bad_reader.try_clone()?;
    let expected = independent
        .read(&mut [0; 1])
        .err()
        .ok_or("write-only file unexpectedly readable")?;
    let mut reader = Reader::start(bad_reader)?;
    let error = reader.finish().err().ok_or("reader I/O error was swallowed")?;
    assert_eq!(
        error.downcast_ref::<io::Error>().and_then(io::Error::raw_os_error),
        expected.raw_os_error()
    );
    assert!(
        reader.join.is_none(),
        "completed I/O failure still requires joining its reader"
    );
    log.record("actual write-only file reader error preserves independent OS cause and joins completed reader before return")?;
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_workload_atomic_launch_descendants_retire_after_root_exit() -> Result {
    const NAME: &str = "windows::atomic_launch::tests::test_windows_workload_atomic_launch_descendants_retire_after_root_exit";
    if let Some((role, test, directory, mut log)) = child_context()? {
        ordinary_role(&role, &test, &directory, &mut log)?;
        log.passed = true;
        return Ok(());
    }
    let mut log = Evidence::new("root-exit")?;
    let mut root_command = command(NAME, "root-exits", &log.directory)?;
    let (read, write) = pipe()?;
    root_command.stdout = WindowsStdio::Handle(write);
    let mut reader = Reader::start(read)?;
    let live = guard_spawn(root_command.spawn_private_workload(scope(&log.directory)?))?;
    reader.bind(&live.0.control);
    let root = live.0.control.1.root.clone();
    let ready = wait_native_ready(&log.directory.join("root-ready"), &live.0, &mut log)?;
    let leaf = exact_member(
        ready["leaf"].as_u64().ok_or("leaf missing")? as u32,
        &live.0.control.1.job,
        None,
    )?;
    assert_eq!(
        unsafe { WaitForSingleObject(root.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    log.record(format!(
        "before normal exit: retained live root={} birth={} and descendant={}",
        live.0.id(),
        birth(&root)?,
        unsafe { GetProcessId(leaf.as_raw_handle()) }
    ))?;
    publish(
        &log.directory.join("allow-root-exit"),
        &serde_json::json!(true),
    )?;
    wait_until(&root, Instant::now() + TIMEOUT)?;
    assert_eq!(live.0.try_wait()?.and_then(|s| s.code()), Some(0));
    assert_eq!(
        unsafe { WaitForSingleObject(leaf.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    // Both roots share the same ambient test/CI ancestors. Only the precise
    // retained anonymous Job may accept its descendant after launcher exit.
    assert!(live.0.control.contains_process(&leaf)?);
    let foreign_directory = log.directory.join("foreign-job");
    std::fs::create_dir(&foreign_directory)?;
    let foreign = guard_spawn(
        command(NAME, "sentinel", &foreign_directory)?
            .spawn_private_workload(scope(&foreign_directory)?),
    )?;
    wait_native_ready(
        &foreign_directory.join("sentinel-ready"),
        &foreign.0,
        &mut log,
    )?;
    assert!(!live.0.control.contains_process(&foreign.0.control.1.root)?);
    assert!(!foreign.0.control.contains_process(&leaf)?);
    let nonprocess: OwnedHandle = File::open(&log.path)?.into();
    let query_error = live.0.control.contains_process(&nonprocess).unwrap_err();
    assert_eq!(query_error.raw_os_error(), Some(6));
    log.record(format!("exact Job accepts live descendant AFTER launcher exit, rejects same-outer foreign root, and preserves real non-process-handle query error={query_error:?}"))?;
    assert!(
        matches!(reader.result.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "live descendant retains output pipe"
    );
    live.0.control.terminate_and_wait(TIMEOUT)?;
    wait_until(&leaf, Instant::now() + TIMEOUT)?;
    assert_eq!(
        unsafe { WaitForSingleObject(foreign.0.control.1.root.as_raw_handle(), 0) },
        WAIT_TIMEOUT
    );
    foreign.0.control.terminate_and_wait(TIMEOUT)?;
    assert_empty(&live.0.control.1.job)?;
    let output = reader.finish()?;
    assert!(output.windows(b"owned-leaf-tail".len()).any(|w| w == b"owned-leaf-tail"));
    log.record("root natural exit0; exact descendant was live with inherited pipe; explicit native Job retirement signalled both, empty Job and EOF reader joined before fallback")?;
    log.passed = true;
    Ok(())
}

#[test]
fn test_windows_workload_atomic_launch_spawner_crash_boundaries() -> Result {
    const NAME: &str = "windows::atomic_launch::tests::test_windows_workload_atomic_launch_spawner_crash_boundaries";
    if let Some((role, test, directory, mut log)) = child_context()? {
        if role == "spawner" {
            let stage = std::env::var("AH_ATOMIC_CRASH_STAGE")?;
            let mut command = command(&test, "root", &directory)?;
            command.stdout =
                WindowsStdio::Handle(std::io::stdout().as_handle().try_clone_to_owned()?);
            let mut saved = None;
            let child=guard_spawn(command.spawn_with(scope(&directory)?,|step,classifier,root|{
                let (path,name)=classifier.test_publication()?;
                if step==AtomicStep::BeforeCreate {
                    publish(&directory.join("allocation.json"),&serde_json::json!({"record":path,"name":name})).map_err(|e|io::Error::other(e.to_string()))?;
                }
                let matches=matches!((stage.as_str(),step),("before-create",AtomicStep::BeforeCreate)|("created",AtomicStep::CreatedSuspended)|("published",AtomicStep::PublishedBeforeResume));
                if matches {
                    let witness=root.map(|root|->Result<serde_json::Value>{Ok(serde_json::json!({"pid":unsafe{GetProcessId(root.as_raw_handle())},"birth":birth(root)?}))}).transpose().map_err(|e|io::Error::other(e.to_string()))?;
                    publish(&directory.join("crash-ready"),&serde_json::json!({"stage":stage,"record":path,"name":name,"root":witness,"leaf":null})).map_err(|e|io::Error::other(e.to_string()))?;
                    held_barrier(&directory).map_err(|e|io::Error::other(e.to_string()))?;
                }
                if step==AtomicStep::PublishedBeforeResume {saved=Some((path.to_path_buf(),name));} Ok(())
            }))?;
            if stage == "live" {
                let ready = wait_file(&directory.join("root-ready"))?;
                let (path, name) = saved.ok_or("saved classifier missing")?;
                publish(
                    &directory.join("crash-ready"),
                    &serde_json::json!({"stage":stage,"record":path,"name":name,"root":{"pid":child.0.id(),"birth":birth(&child.0.control.1.root)?},"leaf":ready["leaf"]}),
                )?;
                held_barrier(&directory)?;
            }
            return Err("parent failed to terminate spawner at barrier".into());
        }
        ordinary_role(&role, &test, &directory, &mut log)?;
        log.passed = true;
        return Ok(());
    }
    let mut log = Evidence::new("crash-parent")?;
    for stage in ["before-create", "created", "published", "live"] {
        let directory = log.directory.join(stage);
        std::fs::create_dir(&directory)?;
        let stderr = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(directory.join("spawner.stderr"))?;
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args(args(NAME))
            .env(ROLE, "spawner")
            .env(TEST, NAME)
            .env(DIRECTORY, &directory)
            .env("AH_ATOMIC_CRASH_STAGE", stage)
            .env_remove("TERM")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(stderr));
        let mut outer = match WindowsCommandJob::spawn(command) {
            Ok(child) => Outer(child),
            Err(error) => {
                error.retire(TIMEOUT)?;
                return Err(error.into());
            }
        };
        let mut reader = Reader::start(outer.0.stdout.take().ok_or("outer pipe absent")?)?;
        reader.bind(&outer.0.control);
        let primary = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result {
            let ready = wait_file(&directory.join("crash-ready"))?;
            assert_eq!(ready["stage"], stage);
            let name: Vec<_> = ready["name"]
                .as_str()
                .ok_or("classifier name absent")?
                .encode_utf16()
                .chain([0])
                .collect();
            let query = owned(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr()) })?;
            let record = PathBuf::from(ready["record"].as_str().ok_or("record absent")?);
            let mut members = Vec::new();
            if stage == "before-create" {
                assert!(ready["root"].is_null());
                assert_empty(&query)?;
                assert_eq!(accounting(&query)?.TotalProcesses, 0);
            } else {
                members.push(exact_member(
                    ready["root"]["pid"].as_u64().ok_or("root pid absent")? as u32,
                    &query,
                    ready["root"]["birth"].as_u64(),
                )?);
            }
            if stage == "live" {
                members.push(exact_member(
                    ready["leaf"].as_u64().ok_or("leaf absent")? as u32,
                    &query,
                    None,
                )?);
                assert!(members.len() >= 2);
            } else {
                assert!(!directory.join("root-ready").exists());
                assert!(!directory.join("leaf-ready").exists());
            }
            let spawner = outer.0.control.1.root.clone();
            assert_eq!(
                unsafe { WaitForSingleObject(spawner.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
            assert_membership(&spawner, &outer.0.control.1.job, true)?;
            let mut sentinel = if stage == "live" {
                Some(ambient_sentinel(NAME, &directory, &outer.0.control)?)
            } else {
                None
            };
            if let Some(sentinel) = &sentinel {
                assert_membership(&sentinel.child.process, &outer.0.control.1.job, true)?;
                assert_membership(&sentinel.child.process, &query, false)?;
                assert_eq!(
                    unsafe { WaitForSingleObject(sentinel.child.process.as_raw_handle(), 0) },
                    WAIT_TIMEOUT
                );
                log.record(format!("stage=live; before spawner kill: retained sentinel={} birth={}; exact ambient Job member=true, inner classifier member=false; separate owned pipe",sentinel.child.pid,birth(&sentinel.child.process)?))?;
            }
            log.record(format!("stage={stage}; before exact spawner kill; retained live members={}; query-only classifier held; total-created={}",members.len(),accounting(&query)?.TotalProcesses))?;
            assert_ne!(unsafe { TerminateProcess(spawner.as_raw_handle(), 29) }, 0);
            wait_until(&spawner, Instant::now() + TIMEOUT)?;
            for member in &members {
                wait_until(member, Instant::now() + TIMEOUT)?;
            }
            assert_empty(&query)?;
            if stage == "before-create" {
                assert_eq!(accounting(&query)?.TotalProcesses, 0);
            }
            let bytes = reader.finish()?;
            if stage == "live" {
                assert!(bytes.windows(b"owned-leaf-tail".len()).any(|w| w == b"owned-leaf-tail"));
            }
            log.record(format!("stage={stage}; exact members signalled; classifier empty; inherited output EOF and reader JOINED BEFORE outer fallback"))?;
            if let Some(sentinel) = &mut sentinel {
                assert_membership(&sentinel.child.process, &outer.0.control.1.job, true)?;
                assert_membership(&sentinel.child.process, &query, false)?;
                assert_eq!(
                    unsafe { WaitForSingleObject(sentinel.child.process.as_raw_handle(), 0) },
                    WAIT_TIMEOUT
                );
                assert!(accounting(&outer.0.control.1.job)?.ActiveProcesses >= 1);
                assert!(matches!(
                    sentinel.reader.result.try_recv(),
                    Err(mpsc::TryRecvError::Empty)
                ));
                log.record(format!("stage=live; after spawner/inner signals + empty classifier + tested pipe EOF/join, BEFORE outer fallback: same sentinel={} live; exact ambient membership=true, inner membership=false; ambient Job active; independent sentinel reader still open",sentinel.child.pid))?;
                // This is explicit primary cleanup, after the preservation
                // proof. The unconditional outer fallback below cannot turn
                // an inner cleanup failure into successful primary evidence.
                outer.0.control.terminate_and_wait(TIMEOUT)?;
                wait_until(&sentinel.child.process, Instant::now() + TIMEOUT)?;
                assert_empty(&sentinel.subdivision)?;
                assert_empty(&outer.0.control.1.job)?;
                let output = sentinel.reader.finish()?;
                assert!(
                    output
                        .windows(b"ambient-sentinel-tail\n".len())
                        .any(|bytes| bytes == b"ambient-sentinel-tail\n")
                );
                assert!(sentinel.reader.join.is_none());
                log.record("stage=live; explicit exact outer-owner retirement signalled sentinel, emptied ambient/subdivision Jobs and joined separate sentinel EOF reader before fallback")?;
            }
            // Only this exact published record, only after its retained kernel
            // Job and reader proof. Never sweep the global classifier inventory.
            if record.exists() {
                super::super::session_classifier::test_remove_publication(&record)?;
            }
            Ok(())
        }));
        outer.0.control.terminate_and_wait(TIMEOUT)?;
        if reader.join.is_some() {
            reader.finish()?;
        }
        // Failure cleanup can use only the exact publication received from this
        // already-retired spawner. A query handle must report empty, or Windows
        // must report that this uniquely named Job no longer exists. No sweep.
        if let Ok(bytes) = std::fs::read(directory.join("allocation.json")) {
            let publication: serde_json::Value = serde_json::from_slice(&bytes)?;
            let name: Vec<_> = publication["name"]
                .as_str()
                .ok_or("cleanup name absent")?
                .encode_utf16()
                .chain([0])
                .collect();
            let handle = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, name.as_ptr()) };
            if handle.is_null() {
                let error = io::Error::last_os_error();
                if error.raw_os_error()
                    != Some(windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND as i32)
                {
                    return Err(error.into());
                }
            } else {
                assert_empty(&owned(handle)?)?;
            }
            let record =
                PathBuf::from(publication["record"].as_str().ok_or("cleanup record absent")?);
            match super::super::session_classifier::test_remove_publication(&record) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        match primary {
            Ok(result) => result?,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }
    log.passed = true;
    Ok(())
}

/// Hidden `=`-prefixed variables are ordinary on Windows and must be accepted,
/// while any name whose `=` would make the `name=value` split ambiguous must not.
///
/// Launched from PowerShell, the inherited block carries `=ExitCode`; before
/// this, every private workload started from PowerShell failed with "invalid
/// native environment entry" even though the same command worked from Git Bash.
#[test]
fn test_windows_environment_names_accept_hidden_entries_but_not_ambiguous_ones() {
    let name = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    for accepted in [
        "PATH",
        "=C:",
        "=d:",
        "=ExitCode",
        "=ExitCodeAscii",
        "=::",
        "A:",
    ] {
        assert!(
            valid_name(&name(accepted)),
            "{accepted:?} must be a valid name"
        );
    }
    for rejected in ["", "=", "A=B", "=A=B", "==C:", "NUL\0NAME"] {
        assert!(
            !valid_name(&name(rejected)),
            "{rejected:?} must be rejected"
        );
    }

    // Through the real insertion path, as `inherited_environment` would feed it.
    let mut entries = Vec::new();
    insert_env(&mut entries, name("=ExitCode"), Some(name("00000025")))
        .expect("PowerShell's hidden =ExitCode must be insertable");
    insert_env(&mut entries, name("=C:"), Some(name(r"C:\work")))
        .expect("a drive entry must stay insertable");
    assert!(
        insert_env(&mut entries, name("A=B"), Some(name("x"))).is_err(),
        "an embedded '=' must still be refused"
    );
    assert_eq!(entries.len(), 2);
}
