// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Explicit native process creation, with Job ownership established by Windows
//! before a process can exist outside that ownership. This deliberately does
//! not inspect Rust's opaque `Command`/`Stdio` representation.
//!
//! `PROC_THREAD_ATTRIBUTE_JOB_LIST` applies Jobs in listed order. The anonymous
//! kill-on-close ancestor precedes the query-only classifier; retaining the
//! latter cannot retain the former's lifetime authority.
//! <https://devblogs.microsoft.com/oldnewthing/20230209-00/?p=107812>
//! <https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute>

use super::*;
use std::cmp::Ordering;
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle};
use windows_sys::Win32::Globalization::{
    CSTR_EQUAL, CSTR_GREATER_THAN, CSTR_LESS_THAN, CompareStringOrdinal,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_TYPE_CHAR, FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType,
};
use windows_sys::Win32::System::Environment::{FreeEnvironmentStringsW, GetEnvironmentStringsW};
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
    PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOEXW,
    UpdateProcThreadAttribute,
};

const MAX_COMMAND_UNITS: usize = 32_767;
// An explicit API bound, not a claimed modern Windows environment-block limit.
const MAX_ENV_UNITS: usize = 1_048_576;
const MAX_ENV_ENTRIES: usize = 16_384;

/// Environment policy without mutating the spawner's process-global environment.
/// Names compare using Windows ordinal, case-insensitive Unicode ordering.
/// Inherit preserves native hidden drive-directory entries (`=C:`); Replace
/// contains exactly the supplied entries, including any explicit drive entries.
/// No value is included in launch errors or this type's diagnostics.
pub enum WindowsEnvironment {
    /// Snapshot the native block, then apply overrides in order; `None` removes.
    Inherit(Vec<(OsString, Option<OsString>)>),
    /// Replace the environment, including an empty block. Later duplicate keys win.
    Replace(Vec<(OsString, OsString)>),
}

/// Explicit child stdio. Handle ownership is consumed by the launch spec; callers
/// that need to retain their endpoint should pass a noninheritable duplicate.
/// The launch never changes the inheritance flags on the supplied handle.
pub enum WindowsStdio {
    /// A private handle to the Windows null device (read for stdin, write otherwise).
    Null,
    /// File, pipe, or other valid synchronous standard-I/O handle.
    Handle(OwnedHandle),
}

/// Headless native executable launch with no PATH search, shell, raw command-line
/// fragments, breakaway flags, elevation, or process-global environment changes.
/// Paths must be absolute existing native paths; only `.exe` executables are
/// supported. Arguments follow Microsoft's C-runtime quoting convention.
///
/// **Concurrency boundary:** HANDLE_LIST excludes unrelated handles from this
/// child, including concurrent launches through this API. Windows still requires
/// short-lived inheritable stdio duplicates in the spawner. An unrelated legacy
/// launch using unrestricted inheritance can acquire those duplicates. For
/// whole-workload EOF isolation use a dedicated spawner with no concurrent legacy
/// inheriting launches; this API cannot acquire Rust's private creation lock.
/// Job/administrative handles are never inheritable. Atomic Job ownership does
/// not depend on that stdio qualification.
/// <https://github.com/rust-lang/rust/blob/1.92.0/library/std/src/sys/process/windows.rs>
pub struct WindowsAtomicCommand {
    /// Resolved absolute native `.exe` path. No implicit resolution is performed.
    pub executable: PathBuf,
    /// Arguments excluding `argv[0]`, which is derived from the executable path.
    pub args: Vec<OsString>,
    /// Explicit absolute existing working directory.
    pub cwd: PathBuf,
    /// Explicit environment inheritance/replacement policy.
    pub environment: WindowsEnvironment,
    /// Explicit stdin source.
    pub stdin: WindowsStdio,
    /// Explicit stdout destination.
    pub stdout: WindowsStdio,
    /// Explicit stderr destination.
    pub stderr: WindowsStdio,
    // Per-launch observation only: tests exercise the public entrypoint without
    // replacing the classifier inventory or mutating process-global state.
    #[cfg(test)]
    publication_reached: Option<Arc<std::sync::atomic::AtomicBool>>,
}

/// Native child with independently retained exact process/Job ownership. Parent
/// pipe endpoints are owned by the caller, not hidden inside this object. Root
/// exit is not whole-workload retirement; retain `control` through reader joins.
pub struct WindowsAtomicProcess {
    /// Exact whole-workload termination and confirmed-retirement capability.
    pub control: WindowsCommandJob,
    pid: u32,
}

impl WindowsAtomicProcess {
    /// Diagnostic PID only; never a termination authority.
    pub fn id(&self) -> u32 {
        self.pid
    }

    /// Observe the retained process object without consuming descendant ownership.
    pub fn try_wait(&self) -> io::Result<Option<std::process::ExitStatus>> {
        // Reuse the exact-object wait contract, without constructing a std Child.
        WindowsCommandProcess {
            stdin: None,
            stdout: None,
            stderr: None,
            control: self.control.clone(),
            pid: self.pid,
        }
        .try_wait()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AtomicStep {
    BeforeCreate,
    CreatedSuspended,
    PublishedBeforeResume,
}

impl WindowsAtomicCommand {
    /// Start an explicitly private workload. All syntax/native input validation
    /// precedes classifier publication and process allocation. Post-allocation
    /// errors retain the exact Job/process through `WindowsCommandSpawnError`.
    pub fn spawn_private_workload(
        self,
        scope: PrivateWorkloadScope,
    ) -> Result<WindowsAtomicProcess, WindowsCommandSpawnError> {
        self.spawn_with(scope, |_, _, _| Ok(()))
    }

    fn spawn_with(
        self,
        scope: PrivateWorkloadScope,
        boundary: impl FnMut(AtomicStep, &SessionClassifier, Option<&OwnedHandle>) -> io::Result<()>,
    ) -> Result<WindowsAtomicProcess, WindowsCommandSpawnError> {
        self.spawn_with_resumer(scope, boundary, resume_primary)
    }

    fn spawn_with_resumer(
        self,
        scope: PrivateWorkloadScope,
        mut boundary: impl FnMut(AtomicStep, &SessionClassifier, Option<&OwnedHandle>) -> io::Result<()>,
        resume: impl FnOnce(&OwnedHandle) -> io::Result<()>,
    ) -> Result<WindowsAtomicProcess, WindowsCommandSpawnError> {
        #[cfg(test)]
        let publication_reached = self.publication_reached.clone();
        let prepared = Prepared::new(self)?;
        #[cfg(test)]
        if let Some(reached) = publication_reached {
            reached.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let mut classifier = SessionClassifier::publish_private(scope)?;
        let job = Arc::new(owned(unsafe {
            CreateJobObjectW(std::ptr::null(), std::ptr::null())
        })?);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        let native = create_native(prepared, &job, classifier.creation_job(), || {
            boundary(AtomicStep::BeforeCreate, &classifier, None)
        })?;
        classifier.execution_allocated();
        let root = Arc::new(native.process);
        let termination = Arc::new(TerminationCapability {
            job: job.clone(),
            root: root.clone(),
            assigned: std::sync::atomic::AtomicBool::new(true),
        });
        let control = WindowsCommandJob(
            Arc::new(Mutex::new(JobState {
                job,
                classifier: Some(classifier),
                root: root.clone(),
                members: BTreeMap::new(),
                termination_requested: false,
                assigned: true,
                retired: false,
            })),
            termination,
        );
        let initialize = (|| {
            let mut state =
                control.0.lock().map_err(|_| io::Error::other("command Job lock poisoned"))?;
            let classifier = state
                .classifier
                .as_mut()
                .ok_or_else(|| io::Error::other("atomic classifier missing"))?;
            boundary(AtomicStep::CreatedSuspended, classifier, Some(&root))?;
            classifier.publish_root(&root)?;
            boundary(AtomicStep::PublishedBeforeResume, classifier, Some(&root))?;
            // Use the exact primary-thread creation handle, never an enumerated
            // PID/thread search. The child has remained suspended since creation.
            resume(&native.thread)
        })();
        if let Err(cause) = initialize {
            return Err(WindowsCommandSpawnError {
                cause,
                pending: Some(control),
            });
        }
        Ok(WindowsAtomicProcess {
            control,
            pid: native.pid,
        })
    }
}

fn resume_primary(thread: &OwnedHandle) -> io::Result<()> {
    match unsafe { ResumeThread(thread.as_raw_handle()) } {
        1 => Ok(()),
        u32::MAX => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other(
            "atomic primary thread had unexpected suspend count",
        )),
    }
}

struct Prepared {
    executable: Vec<u16>,
    command: Vec<u16>,
    cwd: Vec<u16>,
    environment: Vec<u16>,
    stdio: [OwnedHandle; 3],
}
impl Prepared {
    fn new(command: WindowsAtomicCommand) -> io::Result<Self> {
        let executable = validate_path(&command.executable, false)?;
        let cwd = validate_path(&command.cwd, true)?;
        let line = encode_command_line(&command.executable, &command.args)?;
        let environment = environment_block(command.environment)?;
        // Open/validate original endpoints before classifier publication. The
        // inheritable copies are made only inside the native creation scope.
        let stdio = [
            stdio_handle(command.stdin, true)?,
            stdio_handle(command.stdout, false)?,
            stdio_handle(command.stderr, false)?,
        ];
        Ok(Self {
            executable,
            command: line,
            cwd,
            environment,
            stdio,
        })
    }
}

fn units(value: &OsStr) -> io::Result<Vec<u16>> {
    let value: Vec<_> = value.encode_wide().take(MAX_ENV_UNITS + 1).collect();
    if value.len() > MAX_ENV_UNITS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native launch string exceeds preparation bound",
        ));
    }
    if value.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native launch string contains NUL",
        ));
    }
    Ok(value)
}
fn validate_path(path: &Path, directory: bool) -> io::Result<Vec<u16>> {
    let mut encoded = units(path.as_os_str())?;
    if !path.is_absolute()
        || encoded.len() >= MAX_COMMAND_UNITS
        || encoded.contains(&u16::from(b'"'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native launch requires an absolute bounded path",
        ));
    }
    if !directory
        && path.extension().map(units).transpose()?.is_none_or(|ext| {
            ext.len() != 3
                || !ext
                    .iter()
                    .zip(b"exe")
                    .all(|(&a, b)| a == u16::from(*b) || a == u16::from(b.to_ascii_uppercase()))
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native launch supports only resolved .exe files",
        ));
    }
    let metadata = path.metadata()?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native launch path has wrong file type",
        ));
    }
    encoded.push(0);
    Ok(encoded)
}
/// Measure the exact C-runtime-quoted UTF-16 command line used by native atomic
/// launch, including `argv[0]` and the terminating NUL. Rejects embedded NULs and
/// the same Windows length limit, without creating a process or opening paths.
/// Callers splitting a large argument inventory can use this rather than a
/// lossy character count or an independent quoting implementation.
pub fn native_command_line_length(executable: &Path, arguments: &[OsString]) -> io::Result<usize> {
    Ok(encode_command_line(executable, arguments)?.len())
}

fn encode_command_line(executable: &Path, arguments: &[OsString]) -> io::Result<Vec<u16>> {
    let mut line = Vec::new();
    quote_arg(&mut line, &units(executable.as_os_str())?)?;
    for argument in arguments {
        push_bounded(&mut line, u16::from(b' '))?;
        quote_arg(&mut line, &units(argument)?)?;
    }
    push_bounded(&mut line, 0)?;
    Ok(line)
}

fn push_bounded(output: &mut Vec<u16>, unit: u16) -> io::Result<()> {
    if output.len() == MAX_COMMAND_UNITS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native command line exceeds Windows limit",
        ));
    }
    output.push(unit);
    Ok(())
}
/// Always quote arguments, preserving runs of backslashes before quotes and
/// before the closing quote. No shell metacharacter expansion takes place.
/// <https://learn.microsoft.com/en-us/cpp/c-language/parsing-c-command-line-arguments>
fn quote_arg(output: &mut Vec<u16>, value: &[u16]) -> io::Result<()> {
    push_bounded(output, 34)?;
    let mut slashes = 0;
    for &unit in value {
        if unit == 92 {
            slashes += 1;
            continue;
        }
        let count = if unit == 34 { slashes * 2 + 1 } else { slashes };
        for _ in 0..count {
            push_bounded(output, 92)?;
        }
        slashes = 0;
        push_bounded(output, unit)?;
    }
    for _ in 0..slashes * 2 {
        push_bounded(output, 92)?;
    }
    push_bounded(output, 34)
}

fn compare_names(left: &[u16], right: &[u16]) -> io::Result<Ordering> {
    match unsafe {
        CompareStringOrdinal(
            left.as_ptr(),
            left.len() as i32,
            right.as_ptr(),
            right.len() as i32,
            1,
        )
    } {
        CSTR_LESS_THAN => Ok(Ordering::Less),
        CSTR_EQUAL => Ok(Ordering::Equal),
        CSTR_GREATER_THAN => Ok(Ordering::Greater),
        _ => Err(io::Error::last_os_error()),
    }
}
/// Whether `name` can stand as the name half of a `name=value` block entry.
///
/// A leading `=` is legal and common: Windows keeps hidden variables such as
/// the per-drive working directories (`=C:`), `=ExitCode`, `=ExitCodeAscii` and
/// `=::`, and PowerShell- or `cmd`-launched processes inherit them. What the
/// block format cannot express is a `=` AFTER the first unit, because the
/// separator is the first `=` past index 0 (see `inherited_environment`). So
/// the rule is: non-empty, no NUL, and no `=` beyond an optional leading one,
/// with something after it.
///
/// This used to admit only the `=X:` drive form, so every workload inherited
/// from PowerShell failed with "invalid native environment entry" on
/// `=ExitCode`.
fn valid_name(name: &[u16]) -> bool {
    let rest = name.strip_prefix(&[61]).unwrap_or(name);
    !rest.is_empty() && name.len() < MAX_ENV_UNITS && !name.contains(&0) && !rest.contains(&61)
}
fn insert_env(
    entries: &mut Vec<(Vec<u16>, Vec<u16>)>,
    name: Vec<u16>,
    value: Option<Vec<u16>>,
) -> io::Result<()> {
    if !valid_name(&name)
        || value
            .as_ref()
            .is_some_and(|value| value.len() >= MAX_ENV_UNITS || value.contains(&0))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid native environment entry",
        ));
    }
    let (mut low, mut high) = (0, entries.len());
    while low < high {
        let mid = low + (high - low) / 2;
        match compare_names(&entries[mid].0, &name)? {
            Ordering::Less => low = mid + 1,
            Ordering::Greater => high = mid,
            Ordering::Equal => {
                if let Some(value) = value {
                    check_env_size(entries, &name, &value, Some(mid))?;
                    entries[mid] = (name, value);
                } else {
                    entries.remove(mid);
                }
                return Ok(());
            }
        }
    }
    if let Some(value) = value {
        if entries.len() >= MAX_ENV_ENTRIES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "native environment has too many entries",
            ));
        }
        check_env_size(entries, &name, &value, None)?;
        entries.insert(low, (name, value));
    }
    Ok(())
}
fn check_env_size(
    entries: &[(Vec<u16>, Vec<u16>)],
    name: &[u16],
    value: &[u16],
    replacing: Option<usize>,
) -> io::Result<()> {
    let mut total = name.len().checked_add(value.len()).and_then(|n| n.checked_add(3));
    for (index, (name, value)) in entries.iter().enumerate() {
        if Some(index) != replacing {
            total = total.and_then(|n| n.checked_add(name.len() + value.len() + 2));
        }
    }
    if total.is_none_or(|n| n > MAX_ENV_UNITS) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native environment exceeds preparation bound",
        ));
    }
    Ok(())
}

/// Bounded, fallible native snapshot. Rust's Windows `std::env::vars_os` also
/// preserves leading-equals entries; this parser exists for this API's explicit
/// validation/bounds and recoverable errors, not to recover entries Rust hides.
/// The returned OS allocation remains owned throughout scanning, including errors.
/// <https://github.com/rust-lang/rust/blob/1.92.0/library/std/src/sys/env/windows.rs>
fn inherited_environment() -> io::Result<Vec<(Vec<u16>, Vec<u16>)>> {
    struct Block(*mut u16);
    impl Drop for Block {
        fn drop(&mut self) {
            unsafe {
                FreeEnvironmentStringsW(self.0);
            }
        }
    }
    let block = Block(unsafe { GetEnvironmentStringsW() });
    if block.0.is_null() {
        return Err(io::Error::last_os_error());
    }
    let mut entries = Vec::new();
    let mut offset = 0;
    loop {
        if offset >= MAX_ENV_UNITS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "inherited native environment exceeds bound",
            ));
        }
        // SAFETY: Windows returns a double-NUL-terminated allocation; scanning
        // stops at that terminator and imposes a bound before copying entries.
        if unsafe { *block.0.add(offset) } == 0 {
            break;
        }
        let start = offset;
        while unsafe { *block.0.add(offset) } != 0 {
            offset += 1;
            if offset >= MAX_ENV_UNITS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "inherited native environment exceeds bound",
                ));
            }
        }
        let entry = unsafe { std::slice::from_raw_parts(block.0.add(start), offset - start) };
        let split = entry
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, value)| **value == 61)
            .map(|(i, _)| i)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "malformed inherited native environment entry",
                )
            })?;
        insert_env(
            &mut entries,
            entry[..split].to_vec(),
            Some(entry[split + 1..].to_vec()),
        )?;
        offset += 1;
    }
    Ok(entries)
}
/// Windows requires case-insensitive Unicode (not locale) ordering.
/// <https://learn.microsoft.com/en-us/windows/win32/procthread/changing-environment-variables>
fn environment_block(policy: WindowsEnvironment) -> io::Result<Vec<u16>> {
    let mut entries;
    match policy {
        WindowsEnvironment::Inherit(changes) => {
            entries = inherited_environment()?;
            for (name, value) in changes {
                insert_env(
                    &mut entries,
                    units(&name)?,
                    value.as_deref().map(units).transpose()?,
                )?;
            }
        }
        WindowsEnvironment::Replace(values) => {
            entries = Vec::new();
            for (name, value) in values {
                insert_env(&mut entries, units(&name)?, Some(units(&value)?))?;
            }
        }
    }
    let mut block = Vec::new();
    for (name, value) in entries {
        if block
            .len()
            .checked_add(name.len())
            .and_then(|size| size.checked_add(value.len() + 3))
            .is_none_or(|size| size > MAX_ENV_UNITS)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "native environment exceeds bound",
            ));
        }
        block.extend(name);
        block.push(61);
        block.extend(value);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    Ok(block)
}
fn stdio_handle(stdio: WindowsStdio, input: bool) -> io::Result<OwnedHandle> {
    let handle = match stdio {
        WindowsStdio::Handle(handle) => handle,
        WindowsStdio::Null => {
            OwnedHandle::from(OpenOptions::new().read(input).write(!input).open("NUL")?)
        }
    };
    // An arbitrary kernel handle is not a stdio capability. Reject events/Jobs
    // before classifier publication, rather than inheriting administration.
    // https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfiletype
    match unsafe { GetFileType(handle.as_raw_handle()) } {
        FILE_TYPE_DISK | FILE_TYPE_PIPE | FILE_TYPE_CHAR => Ok(handle),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "native stdio requires a file, pipe, or character-device handle",
        )),
    }
}
fn inheritable_copy(handle: &OwnedHandle) -> io::Result<OwnedHandle> {
    let mut copy = std::ptr::null_mut();
    if unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            handle.as_raw_handle(),
            GetCurrentProcess(),
            &mut copy,
            0,
            1,
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    owned(copy)
}

struct Attributes {
    storage: Vec<u128>,
    initialized: bool,
}
impl Attributes {
    fn new() -> io::Result<Self> {
        let mut bytes = 0;
        unsafe {
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 2, 0, &mut bytes);
        }
        if bytes == 0 || bytes > 65_536 {
            return Err(io::Error::other("invalid native attribute-list size"));
        }
        let mut attributes = Self {
            storage: vec![0; bytes.div_ceil(16)],
            initialized: false,
        };
        if unsafe { InitializeProcThreadAttributeList(attributes.pointer(), 2, 0, &mut bytes) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        attributes.initialized = true;
        Ok(attributes)
    }
    fn pointer(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.storage.as_mut_ptr().cast()
    }
    fn handles(&mut self, kind: u32, values: &[HANDLE]) -> io::Result<()> {
        if unsafe {
            UpdateProcThreadAttribute(
                self.pointer(),
                0,
                kind as usize,
                values.as_ptr().cast(),
                std::mem::size_of_val(values),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
impl Drop for Attributes {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                DeleteProcThreadAttributeList(self.pointer());
            }
        }
    }
}

struct NativeChild {
    process: OwnedHandle,
    thread: OwnedHandle,
    pid: u32,
}
fn create_native(
    mut prepared: Prepared,
    job: &OwnedHandle,
    classifier: &OwnedHandle,
    before_create: impl FnOnce() -> io::Result<()>,
) -> io::Result<NativeChild> {
    let copies = [
        inheritable_copy(&prepared.stdio[0])?,
        inheritable_copy(&prepared.stdio[1])?,
        inheritable_copy(&prepared.stdio[2])?,
    ];
    let handles = copies.each_ref().map(AsRawHandle::as_raw_handle);
    let jobs = [job.as_raw_handle(), classifier.as_raw_handle()];
    // Declare attributes last: backing arrays and handles outlive destruction
    // on every success/error path. No caller handle's flags are toggled.
    let mut attributes = Attributes::new()?;
    attributes.handles(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)?;
    attributes.handles(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &handles)?;
    let mut startup: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
    startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    startup.StartupInfo.hStdInput = handles[0];
    startup.StartupInfo.hStdOutput = handles[1];
    startup.StartupInfo.hStdError = handles[2];
    startup.lpAttributeList = attributes.pointer();
    let mut info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    before_create()?;
    let success = unsafe {
        CreateProcessW(
            prepared.executable.as_ptr(),
            prepared.command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            prepared.environment.as_ptr().cast(),
            prepared.cwd.as_ptr(),
            &startup.StartupInfo,
            &mut info,
        )
    };
    // Capture immediately: attribute/handle destruction must not replace the
    // original Windows error. On success Windows transfers both valid handles.
    let error = if success == 0 {
        Some(io::Error::last_os_error())
    } else {
        None
    };
    drop(attributes);
    drop(copies);
    drop(prepared);
    if let Some(error) = error {
        return Err(error);
    }
    // SAFETY: successful CreateProcessW returned owned, valid process/thread
    // handles. No fallible duplication occurs after process allocation.
    Ok(NativeChild {
        process: unsafe { OwnedHandle::from_raw_handle(info.hProcess) },
        thread: unsafe { OwnedHandle::from_raw_handle(info.hThread) },
        pid: info.dwProcessId,
    })
}

#[cfg(test)]
mod tests;
