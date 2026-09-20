// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Private services are resources of a contained workload, not escaped shared
//! services. Discovery uses the same exact query-only classifier, and creation
//! additionally requires its retained live root in the caller's immediate Job.

use super::{inventory_directory, owned, read_registered_record, wide};
use serde::{Deserialize, Serialize};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, FILETIME, LocalFree, WAIT_TIMEOUT};
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
use windows_sys::Win32::System::JobObjects::{IsProcessInJob, OpenJobObjectW};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessId, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

/// Explicit private state roots owned by one contained workload. Construction
/// neither starts a service nor creates an outside-owner spawn capability.
#[derive(Debug)]
pub struct PrivateWorkloadScope {
    roots: Vec<PathBuf>,
}

impl PrivateWorkloadScope {
    /// Resolve explicit existing directories against the caller's working
    /// directory and bind their canonical paths. Volume roots and empty/broad
    /// implicit defaults are never accepted as private ownership.
    pub fn new(roots: impl IntoIterator<Item = PathBuf>) -> io::Result<Self> {
        let mut canonical = Vec::new();
        for root in roots {
            let root = root.canonicalize()?;
            if !root.is_dir() || !valid_root(&root) {
                return Err(io::Error::other(
                    "private service scope requires a specific existing directory",
                ));
            }
            canonical.push(root);
        }
        canonical.sort();
        canonical.dedup();
        if canonical.is_empty() || canonical.len() > 16 {
            return Err(io::Error::other(
                "private service scope requires one to sixteen explicit roots",
            ));
        }
        Ok(Self { roots: canonical })
    }

    pub(super) fn into_record(self) -> PrivateScopeRecord {
        PrivateScopeRecord {
            schema: 1,
            roots: self.roots,
            witness: None,
        }
    }
}

fn valid_root(path: &Path) -> bool {
    path.is_absolute()
        && path.components().count() > 2
        && path
            .components()
            .all(|part| !matches!(part, Component::ParentDir | Component::CurDir))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PrivateScopeRecord {
    schema: u32,
    roots: Vec<PathBuf>,
    witness: Option<ProcessIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProcessIdentity {
    pid: u32,
    created: u64,
    os_session: u32,
    user_sid: String,
}

impl PrivateScopeRecord {
    pub(super) fn has_witness(&self) -> bool {
        self.witness.is_some()
    }

    /// Companions supplement only an uncompleted, byte-equivalent declaration.
    /// Even an identical embedded witness plus companion is conflicting state:
    /// accepting it would hide an unintended second publication mechanism.
    pub(super) fn accepts_witness(&self, completed: &Self) -> bool {
        self.witness.is_none()
            && completed.witness.is_some()
            && self.schema == completed.schema
            && self.roots == completed.roots
    }

    pub(super) fn validate(&self) -> io::Result<()> {
        if self.schema != 1
            || self.roots.is_empty()
            || self.roots.len() > 16
            || self.roots.iter().any(|path| !valid_root(path))
            || self.witness.as_ref().is_some_and(|witness| {
                witness.pid == 0 || witness.created == 0 || !witness.user_sid.starts_with("S-1-")
            })
        {
            return Err(io::Error::other(
                "invalid private workload ownership declaration",
            ));
        }
        Ok(())
    }

    /// Called while the exact newly allocated root is still suspended. The
    /// record is synced before assignment/resume can expose service clients.
    pub(super) fn record_suspended_root(&mut self, root: &OwnedHandle) -> io::Result<()> {
        self.witness = Some(process_identity(root.as_raw_handle())?);
        Ok(())
    }
}

fn process_identity(handle: windows_sys::Win32::Foundation::HANDLE) -> io::Result<ProcessIdentity> {
    let pid = unsafe { GetProcessId(handle) };
    if pid == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut created: FILETIME = unsafe { std::mem::zeroed() };
    let mut exited: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    if unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut os_session = 0;
    if unsafe { ProcessIdToSessionId(pid, &mut os_session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ProcessIdentity {
        pid,
        created: (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime),
        os_session,
        user_sid: user_sid(handle)?,
    })
}

/// Supported same-user OS execution domain for a prepared service receipt.
/// This is diagnostic binding, not authority to cross identities or elevate.
pub fn current_execution_domain() -> io::Result<String> {
    let identity = process_identity(unsafe { GetCurrentProcess() })?;
    Ok(format!(
        "windows:{}:{}",
        identity.user_sid, identity.os_session
    ))
}

/// Recognize a candidate service's private workload independently of discovery
/// paths. Copying a private PID file elsewhere must not turn its actual peer
/// into a shared service. This same-domain check exposes no ownership handle.
pub fn process_is_private_workload_member(process: &OwnedHandle) -> io::Result<bool> {
    if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_TIMEOUT {
        return Err(io::Error::other("candidate service is not live"));
    }
    let mut in_job = 0;
    if unsafe { IsProcessInJob(process.as_raw_handle(), std::ptr::null_mut(), &mut in_job) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if in_job == 0 {
        return Ok(false);
    }
    let candidate = process_identity(process.as_raw_handle())?;
    let current = process_identity(unsafe { GetCurrentProcess() })?;
    if candidate.user_sid != current.user_sid || candidate.os_session != current.os_session {
        return Err(io::Error::other(
            "service requires explicit cross-domain owner handoff",
        ));
    }
    // Missing/unreadable inventory for a job-contained candidate is unknown,
    // not evidence that a copied discovery record describes a shared service.
    for entry in std::fs::read_dir(inventory_directory()?)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if !kind.is_file() || kind.is_symlink() {
            return Err(io::Error::other("invalid private-scope inventory entry"));
        }
        let (name, private) = read_registered_record(&entry.path())?;
        if private.is_none() {
            continue;
        }
        let handle = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide(&name).as_ptr()) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                continue;
            }
            return Err(error);
        }
        let classifier = owned(handle)?;
        let mut member = 0;
        if unsafe {
            IsProcessInJob(
                process.as_raw_handle(),
                classifier.as_raw_handle(),
                &mut member,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if member != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn user_sid(process: windows_sys::Win32::Foundation::HANDLE) -> io::Result<String> {
    let mut token = std::ptr::null_mut();
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = owned(token)?;
    let mut needed = 0;
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if needed < std::mem::size_of::<TOKEN_USER>() as u32 || needed > 65536 {
        return Err(io::Error::other("invalid OS token-user size"));
    }
    // TOKEN_USER requires pointer alignment; a byte Vec would not express it.
    let mut storage = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            storage.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let token_user = unsafe { &*storage.as_ptr().cast::<TOKEN_USER>() };
    let mut text = std::ptr::null_mut();
    if unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if text.is_null() {
        return Err(io::Error::other("OS returned no user SID"));
    }
    let result = unsafe {
        let mut length = 0;
        while *text.add(length) != 0 {
            length += 1;
        }
        let result = String::from_utf16(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        result
    };
    result.map_err(io::Error::other)
}

/// A query-only, live private-scope reference. It is not retirement authority.
/// Holding it cannot keep the anonymous owner Job or its processes alive.
#[derive(Debug)]
pub struct PrivateServiceScopeAccess {
    classifier: OwnedHandle,
    witness: OwnedHandle,
    identity: ProcessIdentity,
    name: String,
}

impl PrivateServiceScopeAccess {
    /// Stable logical classifier name for binding private discovery metadata.
    /// The named kernel object must also exist in this boot and contain the
    /// exact live witness; this string alone never authorizes reuse.
    pub fn scope_id(&self) -> &str {
        &self.name
    }

    /// Bind an IPC owner to the exact published witness, including creation
    /// time and OS identity. Membership alone would also accept a shorter child.
    pub fn validate_owner_process(&self, process: &OwnedHandle) -> io::Result<()> {
        self.validate_service_process(process)?;
        if process_identity(process.as_raw_handle())? != self.identity {
            return Err(io::Error::other(
                "private service IPC peer is not its exact owner",
            ));
        }
        Ok(())
    }

    /// A fixed workload helper may serve owner duties only as the published
    /// witness itself, not merely as another client in the same ancestor Job.
    pub fn require_current_process_is_owner(&self) -> io::Result<()> {
        self.ensure_witness_live()?;
        if process_identity(unsafe { GetCurrentProcess() })? != self.identity {
            return Err(io::Error::other(
                "private service helper is not the published owner",
            ));
        }
        Ok(())
    }

    /// Validate a candidate service by its actual process object, not a PID file
    /// assertion. Ancestor membership alone cannot keep a shorter nested private
    /// service alive when that service's own workload finishes.
    pub fn validate_service_process(&self, process: &OwnedHandle) -> io::Result<()> {
        self.validate_member_process(process)?;
        for (_, _, classifier) in live_private_classifiers()? {
            if process_in_job(process, &classifier)? && !process_in_job(&self.witness, &classifier)?
            {
                return Err(io::Error::other(
                    "private service belongs to a shorter nested workload lifetime",
                ));
            }
        }
        self.ensure_witness_live()
    }

    /// Validate a requesting client, which may belong to a shorter Job. This
    /// does not attest that the client's process is a service owned here.
    pub fn validate_member_process(&self, process: &OwnedHandle) -> io::Result<()> {
        self.ensure_witness_live()?;
        if unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(io::Error::other(
                "private service process is no longer live",
            ));
        }
        let mut member = 0;
        if unsafe {
            IsProcessInJob(
                process.as_raw_handle(),
                self.classifier.as_raw_handle(),
                &mut member,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if member == 0 {
            return Err(io::Error::other(
                "service process is outside its declared private scope",
            ));
        }
        Ok(())
    }

    fn ensure_witness_live(&self) -> io::Result<()> {
        if unsafe { WaitForSingleObject(self.witness.as_raw_handle(), 0) } != WAIT_TIMEOUT {
            return Err(io::Error::other(
                "private service scope owner is no longer live",
            ));
        }
        Ok(())
    }

    /// Creation is stricter than warm use: a descendant inside an additional
    /// anonymous terminal/recorder Job may consume the existing service, but
    /// cannot cold-start a service with that shorter lifetime. Query NULL asks
    /// Windows for the current process's immediate Job, not an ancestor.
    pub fn require_cold_start_owner(&self) -> io::Result<()> {
        if !self.is_cold_start_owner()? {
            return Err(io::Error::other(
                "private service must be prepared by its scope owner before entering a shorter command/session Job",
            ));
        }
        Ok(())
    }

    /// A definite shorter-Job result permits a typed owner handoff. Query or
    /// liveness errors remain uncertainty, never a cold-start authorization.
    pub fn is_cold_start_owner(&self) -> io::Result<bool> {
        self.ensure_witness_live()?;
        let members = super::super::query_members(
            std::ptr::null_mut(),
            Instant::now() + Duration::from_secs(1),
        )?;
        self.ensure_witness_live()?;
        Ok(members.contains(&self.identity.pid))
    }
}

/// Resolve an explicitly published private scope for exact service paths.
/// Paths are canonicalized through their nearest existing parent without
/// creating state. Unknown, dead, different-user and outside-scope cases fail
/// closed; environment markers are neither consulted nor accepted as proof.
pub fn current_private_service_scope(
    paths: &[PathBuf],
) -> io::Result<Option<PrivateServiceScopeAccess>> {
    if paths.is_empty() {
        return Err(io::Error::other("private service paths must be explicit"));
    }
    let paths = paths
        .iter()
        .map(|path| canonical_candidate(path))
        .collect::<io::Result<Vec<_>>>()?;
    let entries = match std::fs::read_dir(inventory_directory()?) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if super::current_process_is_session_member()? {
                return Err(error);
            }
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let mut selected: Option<(usize, String, PrivateScopeRecord, OwnedHandle, Vec<usize>)> = None;
    let mut ambiguous_depth = None;
    let mut saw_live_private_path = false;
    let mut candidates = Vec::new();
    for entry in entries {
        let entry = entry?;
        let kind = entry.file_type()?;
        if !kind.is_file() || kind.is_symlink() {
            return Err(io::Error::other("invalid private-scope inventory entry"));
        }
        let (name, private) = read_registered_record(&entry.path())?;
        let Some(private) = private else {
            continue;
        };
        // Roots form a union: socket and state paths may deliberately live in
        // different explicitly owned directories. Specificity is the least
        // specific coverage of any requested path, not an arbitrary first root.
        let coverage = paths
            .iter()
            .map(|path| {
                private
                    .roots
                    .iter()
                    .filter(|root| path.starts_with(root))
                    .map(|root| root.components().count())
                    .max()
            })
            .collect::<Vec<_>>();
        let matching = complete_coverage(&coverage);
        if coverage.iter().all(Option::is_none) {
            continue;
        }
        // A crash-stale record cannot compete with a live scope. Only absence
        // of this exact validated kernel name proves staleness; access denial,
        // partial publication and unreadable records remain uncertainty.
        let handle = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide(&name).as_ptr()) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                continue;
            }
            return Err(error);
        }
        let classifier = owned(handle)?;
        saw_live_private_path = true;
        let mut member = 0;
        if unsafe { IsProcessInJob(GetCurrentProcess(), classifier.as_raw_handle(), &mut member) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        if let Some((depth, checked_coverage)) = matching.filter(|_| member != 0) {
            if selected.as_ref().is_some_and(|(previous, _, _, _, _)| *previous == depth) {
                ambiguous_depth = Some(depth);
            }
            if selected.as_ref().is_none_or(|(previous, _, _, _, _)| *previous < depth) {
                selected = Some((
                    depth,
                    name,
                    private.clone(),
                    classifier.try_clone()?,
                    checked_coverage,
                ));
            }
        }
        // Retain partial coverage too. Adding an unrelated outer socket must
        // not erase a nested workload's live ownership of the requested state.
        candidates.push((coverage, private, classifier));
    }
    let Some((depth, name, private, classifier, selected_coverage)) = selected else {
        if saw_live_private_path {
            return Err(io::Error::other(
                "private service cannot be reused outside its workload lifetime",
            ));
        }
        return Ok(None);
    };
    if ambiguous_depth == Some(depth) {
        return Err(io::Error::other("ambiguous private service scope"));
    }
    let identity = private
        .witness
        .as_ref()
        .ok_or_else(|| io::Error::other("private service scope publication is not complete"))?;
    let selected_witness = open_exact_witness(identity)?;
    for (coverage, outside, outside_job) in candidates {
        if !coverage
            .iter()
            .zip(&selected_coverage)
            .any(|(candidate, selected)| candidate.is_some_and(|candidate| candidate >= *selected))
            || process_in_job(&selected_witness, &outside_job)?
        {
            continue;
        }
        let identity = outside
            .witness
            .as_ref()
            .ok_or_else(|| io::Error::other("private service scope publication is not complete"))?;
        let witness = open_exact_witness(identity)?;
        if !process_in_job(&witness, &outside_job)? {
            return Err(io::Error::other(
                "private owner witness changed containment",
            ));
        }
        if process_in_job(&witness, &classifier)? {
            return Err(io::Error::other(
                "private service cannot be reused outside its nested workload lifetime",
            ));
        }
    }
    let identity = private
        .witness
        .ok_or_else(|| io::Error::other("private service scope publication is not complete"))?;
    let current = process_identity(unsafe { GetCurrentProcess() })?;
    if current.user_sid != identity.user_sid || current.os_session != identity.os_session {
        return Err(io::Error::other(
            "private service requires explicit cross-identity owner handoff",
        ));
    }
    let witness = open_exact_witness(&identity)?;
    let access = PrivateServiceScopeAccess {
        classifier,
        witness,
        identity,
        name,
    };
    access.validate_service_process(&access.witness)?;
    Ok(Some(access))
}

/// Preserve the checked coverage used for selection instead of recomputing it
/// later. No paths or any uncovered path fails closed; the minimum retains the
/// existing union-of-roots specificity rule.
pub(super) fn complete_coverage(coverage: &[Option<usize>]) -> Option<(usize, Vec<usize>)> {
    let checked = coverage.iter().copied().collect::<Option<Vec<_>>>()?;
    let depth = checked.iter().copied().min()?;
    Some((depth, checked))
}

fn process_in_job(process: &OwnedHandle, job: &OwnedHandle) -> io::Result<bool> {
    let mut member = 0;
    if unsafe { IsProcessInJob(process.as_raw_handle(), job.as_raw_handle(), &mut member) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(member != 0)
}

fn open_exact_witness(identity: &ProcessIdentity) -> io::Result<OwnedHandle> {
    let witness = owned(unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            0,
            identity.pid,
        )
    })?;
    if process_identity(witness.as_raw_handle())? != *identity
        || unsafe { WaitForSingleObject(witness.as_raw_handle(), 0) } != WAIT_TIMEOUT
    {
        return Err(io::Error::other(
            "private service witness process identity changed or exited",
        ));
    }
    Ok(witness)
}

fn live_private_classifiers() -> io::Result<Vec<(String, PrivateScopeRecord, OwnedHandle)>> {
    let mut result = Vec::new();
    for entry in std::fs::read_dir(inventory_directory()?)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if !kind.is_file() || kind.is_symlink() {
            return Err(io::Error::other("invalid private-scope inventory entry"));
        }
        let (name, private) = read_registered_record(&entry.path())?;
        let Some(private) = private else {
            continue;
        };
        let handle = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide(&name).as_ptr()) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                continue;
            }
            return Err(error);
        }
        result.push((name, private, owned(handle)?));
    }
    Ok(result)
}

fn canonical_candidate(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
    {
        return Err(io::Error::other(
            "private service path must be absolute without parent traversal",
        ));
    }
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .ok_or_else(|| io::Error::other("private service path has no existing ancestor"))?;
            let name = path
                .file_name()
                .ok_or_else(|| io::Error::other("private service path has no file name"))?;
            Ok(canonical_candidate(parent)?.join(name))
        }
        Err(error) => Err(error),
    }
}
