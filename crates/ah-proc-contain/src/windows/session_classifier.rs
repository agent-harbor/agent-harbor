// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Discoverable classification, separate from private process-lifetime authority.
//!
//! A named, query-readable kill-on-close Job would be unsafe: even a query-only
//! handle pins that Job and can prevent crash cleanup. The classifier is instead
//! a child of the anonymous owner Job. Windows propagates termination through
//! nested Jobs, independently of handles to the child:
//! <https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs>.

use super::owned;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, LocalFree};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_FLAG_DELETE,
    FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, FileDispositionInfoEx, GetFileInformationByHandle,
    SetFileInformationByHandle,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, OpenJobObjectW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_QUERY;
use windows_sys::Win32::System::Threading::GetCurrentProcess;
use windows_sys::Win32::UI::Shell::{FOLDERID_Profile, SHGetKnownFolderPath};

const CONTENT_PREFIX: &str = "ah-session-classifier-v1\n";
const RECORD_LIMIT: u64 = 128;

mod private_scope;
use private_scope::PrivateScopeRecord;
pub use private_scope::{
    PrivateServiceScopeAccess, PrivateWorkloadScope, current_execution_domain,
    current_private_service_scope, process_is_private_workload_member,
};

/// Determine membership in an AH session's exact classifier Job, not merely in
/// any Windows Job. Marker/environment absence never authorizes cold shared
/// service creation. Errors mean uncertainty and must fail closed at that seam.
///
/// This same-user inventory is not an authorization boundary against code that
/// can rewrite the supervisor's state. It conveys no Job administration handles.
pub fn current_process_is_session_member() -> io::Result<bool> {
    let mut in_any_job = 0;
    if unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_any_job) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if in_any_job == 0 {
        // This is positive kernel evidence, independent of inventory state.
        return Ok(false);
    }
    let directory = inventory_directory()?;
    inspect_inventory(&directory)
}

fn inspect_inventory(directory: &Path) -> io::Result<bool> {
    // A Job member cannot distinguish a pristine directory from a lost or
    // different-identity inventory. It must not initialize an empty one to
    // manufacture negative evidence. Only session owners publish this store.
    let entries = std::fs::read_dir(directory)?;
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !file_type.is_file() || file_type.is_symlink() {
            return Err(io::Error::other(
                "invalid session classifier inventory entry",
            ));
        }
        let name = read_registered_name(&entry.path())?;
        let wide = wide(&name);
        // QUERY is intentionally the only reopened right. The authoritative
        // anonymous ancestor is neither named nor made inheritable.
        let handle = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide.as_ptr()) };
        if handle.is_null() {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_FILE_NOT_FOUND as i32) {
                // Only this exact, validated record names a nonexistent Job.
                // Do not remove the record or classify any read/access failure
                // as absence. Owner-crash records are independently retryable.
                continue;
            }
            return Err(error);
        }
        let handle = owned(handle)?;
        let mut member = 0;
        if unsafe { IsProcessInJob(GetCurrentProcess(), handle.as_raw_handle(), &mut member) } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if member != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Resolve only this OS runtime-ownership inventory from the registered user
/// profile, never AH_HOME, HOME, USERPROFILE, or a test discovery override.
/// FOLDERID_LocalAppData is unsuitable: Windows expands an inherited USERPROFILE
/// into it in a new process. FOLDERID_Profile reads the registered profile itself.
/// This is not an application-data/configuration/credential home resolver; those
/// writes must continue to honor project and test isolation. Local Job names are
/// OS-session scoped, so each OS session gets its own inventory directory.
fn inventory_directory() -> io::Result<PathBuf> {
    let mut directory = std::ptr::null_mut();
    let result =
        unsafe { SHGetKnownFolderPath(&FOLDERID_Profile, 0, std::ptr::null_mut(), &mut directory) };
    if result < 0 {
        // The API's contract requires freeing a non-null output even on error.
        if !directory.is_null() {
            unsafe { CoTaskMemFree(directory.cast()) };
        }
        return Err(io::Error::other(format!(
            "resolve session inventory directory: HRESULT {result:#x}"
        )));
    }
    if directory.is_null() {
        return Err(io::Error::other(
            "Windows returned no session inventory directory",
        ));
    }
    // SHGetKnownFolderPath returns an allocated NUL-terminated UTF-16 string.
    let path = unsafe {
        let mut length = 0;
        while *directory.add(length) != 0 {
            length += 1;
        }
        use std::os::windows::ffi::OsStringExt;
        let path = PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(
            directory, length,
        )));
        CoTaskMemFree(directory.cast());
        path
    };
    let mut session = 0;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(path
        .join("AppData")
        .join("Local")
        .join("AgentHarbor")
        .join("session-containment-v1")
        .join(session.to_string()))
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn name_for_id(id: uuid::Uuid) -> String {
    format!("Local\\ah-session-classifier-{id}")
}

fn read_registered_name(path: &Path) -> io::Result<String> {
    read_registered_record(path).map(|(name, _)| name)
}

fn read_registered_record(path: &Path) -> io::Result<(String, Option<PrivateScopeRecord>)> {
    let (name, private) = read_record_file(path, path)?;
    let companion = witness_path(path)?;
    let companion = match std::fs::symlink_metadata(&companion) {
        Ok(metadata) => {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(io::Error::other("invalid private witness inventory entry"));
            }
            Some(read_record_file(&companion, path)?)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    match companion {
        None => Ok((name, private)),
        Some((witness_name, Some(witness))) => {
            let declaration =
                private.ok_or_else(|| io::Error::other("private witness lacks a declaration"))?;
            if witness_name != name || !declaration.accepts_witness(&witness) {
                return Err(io::Error::other("conflicting private witness publication"));
            }
            Ok((name, Some(witness)))
        }
        Some(_) => Err(io::Error::other(
            "private witness publication lacks ownership",
        )),
    }
}

/// Staging is never enumerated. Its bytes are validated against the eventual
/// committed filename before the only namespace operation that publishes them.
fn read_record_file(
    path: &Path,
    identity: &Path,
) -> io::Result<(String, Option<PrivateScopeRecord>)> {
    let mut data = String::new();
    const PRIVATE_RECORD_LIMIT: u64 = 16 * 1024;
    File::open(path)?.take(PRIVATE_RECORD_LIMIT + 1).read_to_string(&mut data)?;
    if data.len() as u64 > PRIVATE_RECORD_LIMIT {
        return Err(io::Error::other("oversized session classifier record"));
    }
    let (id, private) = data
        .strip_prefix(CONTENT_PREFIX)
        .and_then(|rest| rest.split_once('\n'))
        .ok_or_else(|| io::Error::other("incomplete session classifier record"))?;
    let parsed = uuid::Uuid::parse_str(id)
        .map_err(|_| io::Error::other("invalid session classifier identity"))?;
    if parsed.to_string() != id
        || identity.file_name().and_then(|name| name.to_str()) != Some(&format!("{id}.job"))
    {
        return Err(io::Error::other("mismatched session classifier identity"));
    }
    let private = if private.is_empty() {
        if data.len() as u64 > RECORD_LIMIT {
            return Err(io::Error::other("oversized session classifier record"));
        }
        None
    } else {
        let private: PrivateScopeRecord = serde_json::from_str(private)
            .map_err(|error| io::Error::other(format!("invalid private scope record: {error}")))?;
        private.validate()?;
        Some(private)
    };
    Ok((name_for_id(parsed), private))
}

/// A sibling namespace keeps the v1 inventory exclusively compatible .job
/// declarations. Older readers still classify these Jobs and deny private
/// admission when the embedded witness is null; they cannot consume the new
/// companion. This is conservative coexistence, not full rolling-version
/// private-service compatibility. Embedded v1 witnesses remain supported.
fn witness_path(record: &Path) -> io::Result<PathBuf> {
    let directory = record.parent().ok_or_else(|| io::Error::other("inventory parent missing"))?;
    let mut name = directory
        .file_name()
        .ok_or_else(|| io::Error::other("inventory name missing"))?
        .to_os_string();
    name.push(".private-witness-v1");
    Ok(directory.with_file_name(name).join(
        record
            .file_name()
            .ok_or_else(|| io::Error::other("classifier identity missing"))?,
    ))
}

fn staging_path(record: &Path) -> io::Result<PathBuf> {
    let directory = record.parent().ok_or_else(|| io::Error::other("inventory parent missing"))?;
    let mut name = directory
        .file_name()
        .ok_or_else(|| io::Error::other("inventory name missing"))?
        .to_os_string();
    name.push(".");
    name.push(
        record
            .file_stem()
            .ok_or_else(|| io::Error::other("classifier identity missing"))?,
    );
    name.push(".pending");
    Ok(directory.with_file_name(name))
}

/// Call only after the fixture's exact native owner/Job retirement proof.
#[cfg(test)]
pub(super) fn test_remove_publication(record: &Path) -> io::Result<()> {
    let witness = witness_path(record)?;
    for path in [
        witness.clone(),
        staging_path(&witness)?,
        record.to_path_buf(),
        staging_path(record)?,
    ] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn test_validate_witness(record: &Path) -> io::Result<()> {
    let (_, embedded) = read_record_file(record, record)?;
    let path = witness_path(record)?;
    let (_, companion) = read_record_file(&path, record)?;
    if embedded.as_ref().is_none_or(PrivateScopeRecord::has_witness)
        || companion.as_ref().is_none_or(|scope| !scope.has_witness())
        || read_registered_record(record)?.1 != companion
    {
        return Err(io::Error::other("durable private witness proof incomplete"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublicationStep {
    StagedHeader,
    StagedComplete,
    Linked,
    Committed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RemovalStep {
    Verified,
    Resolved,
}

/// Publish complete bytes by linking the retained file object, then pin the
/// final name before publication returns. Each name needs its own no-delete
/// handle: the staging handle alone does not protect a new hard-link alias.
/// Both exact aliases/handles remain owned until physical retirement. The root
/// cannot execute until this final-name protection has been established.
#[derive(Debug)]
struct ProtectedRecord {
    path: PathBuf,
    staging: PathBuf,
    lock: Option<File>,
    final_lock: Option<File>,
    // Unlike a cached file ID, a retained object prevents identity reuse after
    // both names disappear. Attribute-only access allows alias retirement.
    retirement_anchor: Option<File>,
    committed: bool,
    staging_pending: bool,
}

impl ProtectedRecord {
    fn new(path: PathBuf) -> io::Result<Self> {
        let staging = staging_path(&path)?;
        let lock = OpenOptions::new()
            .create_new(true)
            .write(true)
            .share_mode(FILE_SHARE_READ)
            .open(&staging)?;
        Ok(Self {
            path,
            staging,
            lock: Some(lock),
            final_lock: None,
            retirement_anchor: None,
            committed: false,
            staging_pending: true,
        })
    }

    fn publish(
        &mut self,
        private: Option<&PrivateScopeRecord>,
        mut boundary: impl FnMut(PublicationStep, &Self) -> io::Result<()>,
    ) -> io::Result<()> {
        let id = self
            .path
            .file_stem()
            .and_then(|id| id.to_str())
            .ok_or_else(|| io::Error::other("classifier identity missing"))?;
        let file =
            self.lock.as_mut().ok_or_else(|| io::Error::other("publication lock missing"))?;
        writeln!(file, "{CONTENT_PREFIX}{id}")?;
        boundary(PublicationStep::StagedHeader, self)?;
        let file =
            self.lock.as_mut().ok_or_else(|| io::Error::other("publication lock missing"))?;
        if let Some(private) = private {
            serde_json::to_writer(&mut *file, private).map_err(io::Error::other)?;
        }
        file.sync_all()?;
        let (_, actual) = read_record_file(&self.staging, &self.path)?;
        if actual.as_ref() != private {
            return Err(io::Error::other("staged classifier publication differs"));
        }
        boundary(PublicationStep::StagedComplete, self)?;
        // CreateHardLink publishes a directory entry for the already synced,
        // validated file object without releasing its sharing protection. A
        // buffered write is not an atomic publication. Unsupported filesystems
        // fail closed; never fall back to copying/truncating a visible record.
        // https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-createhardlinkw
        std::fs::hard_link(&self.staging, &self.path)?;
        self.committed = true;
        boundary(PublicationStep::Linked, self)?;
        self.pin_final()?;
        boundary(PublicationStep::Committed, self)
    }

    fn pin_final(&mut self) -> io::Result<()> {
        // Keep the original write-denying handle throughout. This second read
        // handle pins the final name and must share the first handle's existing
        // write access, but does not grant another writer any access.
        let final_file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            // Identity must describe the named object, not a replacement
            // reparse point followed back to our original staging object.
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.path)
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("pin final classifier publication: {error}"),
                )
            })?;
        let source = file_identity(
            self.lock.as_ref().ok_or_else(|| io::Error::other("publication lock missing"))?,
        )?;
        if file_identity(&final_file)? != source {
            // The just-linked alias was replaced before its final-name pin.
            // It no longer belongs to us: retirement may remove our staging
            // object, but must preserve this different object at the target.
            self.committed = false;
            return Err(io::Error::other(format!(
                "classifier publication file identity changed; replacement retained at {}",
                self.path.display()
            )));
        }
        self.final_lock = Some(final_file);
        Ok(())
    }

    fn remove(&mut self) -> io::Result<()> {
        self.remove_at(|_, _| Ok(()))
    }

    fn remove_at(
        &mut self,
        mut boundary: impl FnMut(RemovalStep, &Path) -> io::Result<()>,
    ) -> io::Result<()> {
        if !self.committed && !self.staging_pending {
            self.retirement_anchor.take();
            return Ok(());
        }
        if self.retirement_anchor.is_none() {
            // Acquire while the original writer still protects the staging
            // name. Never release publication protection on an uncertain open.
            let source =
                self.lock.as_ref().ok_or_else(|| io::Error::other("publication lock missing"))?;
            let anchor = OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(&self.staging)?;
            if file_identity(&anchor)? != file_identity(source)? {
                return Err(io::Error::other("classifier retirement anchor differs"));
            }
            self.retirement_anchor = Some(anchor);
        }
        let identity = file_identity(
            self.retirement_anchor
                .as_ref()
                .ok_or_else(|| io::Error::other("retirement anchor missing"))?,
        )?;
        // Only called after the caller's exact native retirement proof (or
        // before allocation). Retain the anchor across every failed retry.
        self.lock.take();
        self.final_lock.take();
        for (path, pending) in [
            (&self.path, &mut self.committed),
            (&self.staging, &mut self.staging_pending),
        ] {
            if !*pending {
                continue;
            }
            let file = match OpenOptions::new()
                .access_mode(DELETE | FILE_READ_ATTRIBUTES)
                // Deny rename/unlink between identity verification and the
                // disposition of this exact opened name. Existing no-delete
                // readers still block the DELETE open, retaining retry state.
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    *pending = false;
                    boundary(RemovalStep::Resolved, path)?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            if file_identity(&file)? == identity {
                boundary(RemovalStep::Verified, path)?;
                // POSIX disposition removes this hard-link alias when this
                // handle closes, without closing the original-object anchor.
                // No path-based delete follows the identity check. Unsupported
                // filesystems fail closed rather than falling back to a race.
                // https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-setfileinformationbyhandle
                // https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex
                let disposition = FILE_DISPOSITION_INFO_EX {
                    Flags: FILE_DISPOSITION_FLAG_DELETE | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS,
                };
                if unsafe {
                    SetFileInformationByHandle(
                        file.as_raw_handle(),
                        FileDispositionInfoEx,
                        std::ptr::from_ref(&disposition).cast(),
                        std::mem::size_of_val(&disposition) as u32,
                    )
                } == 0
                {
                    return Err(io::Error::last_os_error());
                }
            }
            drop(file);
            // A removed, absent, or positively foreign alias is resolved for
            // good. A later retry must not touch a recreated name, even when
            // cleanup of the other alias failed in this same attempt.
            *pending = false;
            boundary(RemovalStep::Resolved, path)?;
        }
        self.retirement_anchor.take();
        Ok(())
    }
}

fn file_identity(file: &File) -> io::Result<(u32, u32, u32)> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    ))
}

#[derive(Debug)]
pub(super) struct SessionClassifier {
    handle: OwnedHandle,
    record: PathBuf,
    record_lock: ProtectedRecord,
    witness: Option<ProtectedRecord>,
    // Pin both the resolved namespace and each ancestor against ordinary
    // delete/rename while execution/publication can still be live.
    directory_locks: Vec<File>,
    private_scope: Option<PrivateScopeRecord>,
    execution_allocated: bool,
    retired: bool,
}

impl SessionClassifier {
    pub(super) fn publish() -> io::Result<Self> {
        Self::publish_in(&inventory_directory()?)
    }

    fn publish_in(directory: &Path) -> io::Result<Self> {
        Self::publish_with_scope(directory, None)
    }

    pub(super) fn publish_private(scope: PrivateWorkloadScope) -> io::Result<Self> {
        Self::publish_with_scope(&inventory_directory()?, Some(scope.into_record()))
    }

    fn publish_with_scope(
        directory: &Path,
        private_scope: Option<PrivateScopeRecord>,
    ) -> io::Result<Self> {
        Self::publish_with_scope_at(directory, private_scope, |_, _| Ok(()))
    }

    fn publish_with_scope_at(
        directory: &Path,
        private_scope: Option<PrivateScopeRecord>,
        boundary: impl FnMut(PublicationStep, &ProtectedRecord) -> io::Result<()>,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let directory_locks = protect_inventory_namespace(directory)?;
        let id = uuid::Uuid::new_v4();
        let record = directory.join(format!("{id}.job"));
        let mut publication = ProtectedRecord::new(record.clone())?;
        let publish = (|| {
            publication.publish(private_scope.as_ref(), boundary)?;
            create_classifier(&name_for_id(id))
        })();
        match publish {
            Ok(handle) => Ok(Self {
                handle,
                record,
                record_lock: publication,
                witness: None,
                directory_locks,
                private_scope,
                execution_allocated: false,
                retired: false,
            }),
            Err(error) => {
                // No process allocation is possible until publication returns.
                if let Err(cleanup) = publication.remove() {
                    return Err(io::Error::other(format!(
                        "classifier publication failed: {error}; cleanup retained {} and {}: {cleanup}",
                        publication.path.display(),
                        publication.staging.display()
                    )));
                }
                Err(error)
            }
        }
    }

    pub(super) fn execution_allocated(&mut self) {
        self.execution_allocated = true;
    }

    pub(super) fn assign(&mut self, process: &OwnedHandle) -> io::Result<()> {
        self.publish_root(process)?;
        if unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), process.as_raw_handle()) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Borrowed only while preparing the native creation attribute list. This
    /// administrative handle is never made inheritable or exposed publicly.
    pub(super) fn creation_job(&self) -> &OwnedHandle {
        &self.handle
    }

    #[cfg(test)]
    pub(super) fn test_publication(&self) -> io::Result<(&Path, String)> {
        Ok((&self.record, read_registered_name(&self.record)?))
    }

    /// Publish the exact suspended root after kernel Job-list assignment in the
    /// native path, or before legacy assignment. Publication is not allocation.
    pub(super) fn publish_root(&mut self, process: &OwnedHandle) -> io::Result<()> {
        self.publish_root_at(process, |_, _| Ok(()))
    }

    fn publish_root_at(
        &mut self,
        process: &OwnedHandle,
        boundary: impl FnMut(PublicationStep, &ProtectedRecord) -> io::Result<()>,
    ) -> io::Result<()> {
        if let Some(declaration) = &self.private_scope {
            if self.witness.is_some() || declaration.has_witness() {
                return Err(io::Error::other("private witness publication is one-time"));
            }
            let mut private = declaration.clone();
            private.record_suspended_root(process)?;
            private.validate()?;
            let path = witness_path(&self.record)?;
            let directory =
                path.parent().ok_or_else(|| io::Error::other("witness parent missing"))?;
            std::fs::create_dir_all(directory)?;
            self.directory_locks.extend(protect_inventory_namespace(directory)?);
            // Store all cleanup capability before the first fallible write.
            // Native and legacy callers retain this owner on failure and never
            // resume the suspended root without a complete protected witness.
            self.witness = Some(ProtectedRecord::new(path)?);
            self.witness
                .as_mut()
                .ok_or_else(|| io::Error::other("witness state missing"))?
                .publish(Some(&private), boundary)?;
            if read_registered_record(&self.record)?.1.as_ref() != Some(&private) {
                return Err(io::Error::other("committed private witness differs"));
            }
            self.private_scope = Some(private);
        }
        Ok(())
    }

    /// Physical Job retirement precedes publication cleanup. Error reporting
    /// must not equate the first phase with removal/unpinning being complete.
    pub(super) fn retirement_confirmed(&self) -> bool {
        self.retired
    }

    pub(super) fn confirm_retirement(&mut self) -> io::Result<()> {
        // Caller has already obtained the authoritative ancestor's empty-Job
        // receipt, so releasing write/delete protection can no longer hide a
        // live session. Failed removal remains retryable through JobState.
        if let Some(witness) = &mut self.witness {
            witness.remove()?;
        }
        self.record_lock.remove()?;
        self.retired = true;
        self.directory_locks.clear();
        Ok(())
    }
}

/// Protect each component, not merely the record's immediate parent. An open
/// record does not by itself establish an invariant for every ancestor rename.
/// FILE_SHARE_DELETE is intentionally absent; BACKUP_SEMANTICS opens directories.
/// https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew
fn protect_inventory_namespace(directory: &Path) -> io::Result<Vec<File>> {
    let mut paths = Vec::new();
    for spelling in [std::path::absolute(directory)?, directory.canonicalize()?] {
        for ancestor in spelling.ancestors() {
            // Volume roots cannot be renamed and may require unrelated rights.
            if ancestor.components().count() > 2 {
                paths.push(ancestor.to_path_buf());
            }
        }
    }
    paths.sort_by_key(|path| path.components().count());
    paths.dedup();
    let mut locks = Vec::with_capacity(paths.len());
    for path in paths {
        let file = OpenOptions::new()
            // Attribute-only opens do not participate in Windows share checks.
            // Directory read access makes the no-SHARE_DELETE lock effective.
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if !file.metadata()?.is_dir() {
            return Err(io::Error::other(
                "session inventory ancestor is not a directory",
            ));
        }
        locks.push(file);
    }
    Ok(locks)
}

/// An owner publication before shared-service preparation, without any process
/// allocation. Existing live classifications are never removed or ignored.
/// Retaining this reservation bridges pristine CI-Job startup to session spawn.
#[derive(Debug)]
pub struct SessionPreparationReservation {
    _classifier: SessionClassifier,
}

impl SessionPreparationReservation {
    /// Reserve discovery lifetime only; no root process exists at this point.
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            _classifier: SessionClassifier::publish()?,
        })
    }
}

impl Drop for SessionClassifier {
    fn drop(&mut self) {
        // A crash or an unconfirmed live owner may leave the record, and a query
        // handle may keep this classifier object alive. Neither can retain the
        // anonymous ancestor or prevent its kill-on-close cleanup.
        if !self.execution_allocated && !self.retired {
            for publication in self.witness.iter_mut().chain(std::iter::once(&mut self.record_lock))
            {
                if let Err(error) = publication.remove() {
                    // Drop cannot return an error. Explicit retirement returns
                    // it and retains retry state; unallocated best-effort drop
                    // reports both exact residual names rather than hiding it.
                    let _ = writeln!(
                        io::stderr().lock(),
                        "unallocated classifier cleanup retained {} and {}: {error}",
                        publication.path.display(),
                        publication.staging.display()
                    );
                }
            }
        }
    }
}

fn create_classifier(name: &str) -> io::Result<OwnedHandle> {
    // OWNER RIGHTS suppresses the owner's implicit WRITE_DAC access. An
    // ordinary same-user descendant can query but cannot change the DACL,
    // reassign processes, change limits, or terminate this Job. The original
    // creator gets ALL_ACCESS from CreateJobObjectW; that handle never escapes.
    // https://learn.microsoft.com/en-us/windows/win32/procthread/job-object-security-and-access-rights
    // https://learn.microsoft.com/en-us/windows-server/identity/ad-ds/manage/understand-security-identifiers
    let sddl = wide("D:P(D;;0x000C0000;;;OW)(A;;0x00000004;;;OW)");
    let mut descriptor = std::ptr::null_mut();
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    let name = wide(name);
    let handle = unsafe { CreateJobObjectW(&attributes, name.as_ptr()) };
    let error = io::Error::last_os_error();
    unsafe { LocalFree(descriptor) };
    if handle.is_null() {
        return Err(error);
    }
    let handle = owned(handle)?;
    if error.raw_os_error() == Some(ERROR_ALREADY_EXISTS as i32) {
        return Err(io::Error::other("session classifier name already exists"));
    }
    Ok(handle)
}

#[cfg(test)]
mod tests {
    mod publication;
    use super::super::{
        StartStep, WindowsCommandJob, WindowsCommandProcess, WindowsCommandSpawnError,
        query_members, wait_until,
    };
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, TerminateProcess,
        WaitForSingleObject,
    };

    type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;
    const ROLE: &str = "AH_CLASSIFIER_FIXTURE_ROLE";
    const DIRECTORY: &str = "AH_CLASSIFIER_FIXTURE_DIRECTORY";
    const MEMBER_TEST: &str = "windows::session_classifier::tests::test_windows_session_classifier_recognizes_scrubbed_nested_members";
    const CRASH_TEST: &str = "windows::session_classifier::tests::test_windows_session_classifier_query_handle_cannot_pin_crashed_owner";
    const IMMEDIATE_TEST: &str = "windows::session_classifier::tests::test_windows_session_classifier_does_not_hide_shorter_generic_job_lifetime";
    const PRIVATE_TEST: &str = "windows::session_classifier::tests::test_windows_private_service_scope_distinguishes_warm_use_from_cold_creation";
    const RESERVATION_TEST: &str = "windows::session_classifier::tests::test_windows_session_preparation_reserves_pristine_inventory_without_hiding_live_owners";
    const NESTED_PRIVATE_TEST: &str = "windows::session_classifier::tests::test_windows_outer_private_owner_cannot_adopt_a_nested_private_service";

    struct Evidence {
        directory: PathBuf,
        path: PathBuf,
        file: File,
        passed: bool,
    }
    impl Evidence {
        fn new(label: &str) -> TestResult<Self> {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/session-classifier")
                .join(uuid::Uuid::new_v4().to_string());
            Self::in_directory(directory, label)
        }
        fn in_directory(directory: PathBuf, label: &str) -> TestResult<Self> {
            std::fs::create_dir_all(&directory)?;
            let directory = directory.canonicalize()?;
            let path = directory.join(format!("{label}.log"));
            let mut file = OpenOptions::new().create_new(true).write(true).open(&path)?;
            writeln!(file, "pid={} phase=before-setup", std::process::id())?;
            file.flush()?;
            Ok(Self {
                directory,
                path,
                file,
                passed: false,
            })
        }
        fn record(&mut self, value: impl std::fmt::Display) -> io::Result<()> {
            writeln!(self.file, "{value}")?;
            self.file.flush()
        }
    }
    impl Drop for Evidence {
        fn drop(&mut self) {
            let _ = self.file.flush();
            if !self.passed || std::thread::panicking() {
                crate::windows::report_test_diagnostic(format_args!(
                    "classifier test log: {} ({} bytes)",
                    self.path.display(),
                    self.file.metadata().map_or(0, |m| m.len())
                ));
            }
        }
    }

    #[test]
    fn test_windows_private_scope_complete_coverage_is_fail_closed() -> TestResult {
        let mut log = Evidence::new("private-scope-checked-coverage")?;
        for (coverage, expected) in [
            (vec![], None),
            (vec![None, None], None),
            (vec![Some(9), None], None),
            (vec![None, Some(9)], None),
            (vec![Some(9), Some(3)], Some((3, vec![9, 3]))),
            (vec![Some(3), Some(9)], Some((3, vec![3, 9]))),
        ] {
            let actual = private_scope::complete_coverage(&coverage);
            log.record(format!(
                "coverage={coverage:?}; selected={actual:?}; expected={expected:?}"
            ))?;
            assert_eq!(actual, expected);
        }
        log.passed = true;
        Ok(())
    }

    struct Workload(WindowsCommandProcess);
    impl Drop for Workload {
        fn drop(&mut self) {
            if let Err(error) = self.0.control.terminate_and_wait(Duration::from_secs(10)) {
                crate::windows::report_test_diagnostic(format_args!(
                    "classifier fixture retained cleanup failure: {error}"
                ));
            }
        }
    }
    fn guard_spawn(
        result: Result<WindowsCommandProcess, WindowsCommandSpawnError>,
    ) -> TestResult<Workload> {
        match result {
            Ok(child) => Ok(Workload(child)),
            Err(error) => {
                error.retire(Duration::from_secs(10))?;
                Err(error.into())
            }
        }
    }
    fn command_workload() -> Command {
        let mut command = Command::new("cmd.exe");
        command
            .args(["/d", "/c", "ping -t 127.0.0.1 >nul"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    #[test]
    fn test_windows_spawn_error_keeps_classifier_cleanup_pending_after_process_retirement()
    -> TestResult {
        use windows_sys::Win32::Foundation::{ERROR_SHARING_VIOLATION, WAIT_OBJECT_0};
        let mut log = Evidence::new("retirement-reporting")?;
        let inventory = log.directory.join("inventory");
        std::fs::create_dir(&inventory)?;
        let classifier = SessionClassifier::publish_in(&inventory)?;
        let record = classifier.record.clone();
        // This exact test-owned file handle deliberately denies deletion while
        // permitting the existing publisher's read/write access. No global
        // inventory permissions or foreign record are changed.
        let blocker = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&record)?;
        let error = match WindowsCommandJob::spawn_classified_with(
            command_workload(),
            Some(classifier),
            |step| {
                if step == StartStep::Resume {
                    Err(io::Error::other("original classified startup failure"))
                } else {
                    Ok(())
                }
            },
        ) {
            Err(error) => error,
            Ok(process) => {
                drop(blocker);
                let process = Workload(process);
                process.0.control.terminate_and_wait(Duration::from_secs(10))?;
                return Err("injected classified startup unexpectedly succeeded".into());
            }
        };
        let observations = (|| -> TestResult<_> {
            let cleanup = error.retire(Duration::from_secs(10));
            let job = error.pending.as_ref().ok_or("classified startup owner lost")?;
            let (physical, signalled, empty, pinned) = {
                let state = job.0.lock().map_err(|_| "test Job lock poisoned")?;
                (
                    state.retired,
                    unsafe { WaitForSingleObject(state.root.as_raw_handle(), 0) },
                    query_members(
                        state.job.as_raw_handle(),
                        Instant::now() + Duration::from_secs(1),
                    )?
                    .is_empty(),
                    state.classifier.as_ref().is_some_and(|classifier| {
                        !classifier.retirement_confirmed() && !classifier.directory_locks.is_empty()
                    }),
                )
            };
            Ok((
                cleanup,
                physical,
                signalled,
                empty,
                pinned,
                format!("{error}"),
                record.exists(),
            ))
        })();
        // Release the real denial and confirm exact retirement before every
        // assertion, including an old-diagnostic RED. Never mask a live leak.
        drop(blocker);
        error.retire(Duration::from_secs(10))?;
        let (cleanup, physical, signalled, empty, pinned, before, record_before) = observations?;
        let after = format!("{error}");
        log.record(format!("first_cleanup={cleanup:?}; physical={physical}; root_signal={signalled}; empty_job={empty}; namespace_pins_retained={pinned}; record_before={record_before}; record_after={}; before={before}; after={after}", record.exists()))?;
        assert_eq!(
            cleanup.expect_err("record deletion must be denied").raw_os_error(),
            Some(ERROR_SHARING_VIOLATION as i32)
        );
        assert!(physical && empty && pinned && record_before);
        assert_eq!(signalled, WAIT_OBJECT_0);
        assert!(before.contains("original classified startup failure"));
        assert!(before.contains("cleanup pending: true"));
        assert!(after.contains("original classified startup failure"));
        assert!(after.contains("cleanup pending: false"));
        assert!(!record.exists());
        log.passed = true;
        Ok(())
    }
    fn fixture_command(test: &str, role: &str, directory: &Path) -> TestResult<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        let output = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(directory.join(format!("{role}-output.log")))?;
        command
            .args(["--exact", test, "--nocapture"])
            .env(ROLE, role)
            .env(DIRECTORY, directory)
            .stdin(Stdio::null())
            .stdout(Stdio::from(output.try_clone()?))
            .stderr(Stdio::from(output));
        Ok(command)
    }
    fn wait_file(path: &Path) -> TestResult {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !path.exists() {
            if Instant::now() >= deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("fixture readiness {}", path.display()),
                )
                .into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }
    fn wait_descendants(child: &WindowsCommandProcess) -> TestResult<Vec<u32>> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = child
                .control
                .0
                .lock()
                .map_err(|_| io::Error::other("fixture Job lock poisoned"))?;
            let ids = query_members(state.job.as_raw_handle(), deadline)?;
            if ids.len() >= 2 {
                return Ok(ids);
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("fixture descendant absent").into());
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn test_windows_session_preparation_reserves_pristine_inventory_without_hiding_live_owners()
    -> TestResult {
        fn joined_root(child: &WindowsCommandProcess) -> TestResult<std::process::ExitStatus> {
            let state = child
                .control
                .0
                .lock()
                .map_err(|_| io::Error::other("fixture owner lock poisoned"))?;
            let root = state.root.try_clone()?;
            drop(state);
            wait_until(&root, Instant::now() + Duration::from_secs(10))?;
            Ok(child.wait()?)
        }
        let role = std::env::var(ROLE).unwrap_or_else(|_| "parent".into());
        let mut log = match std::env::var_os(DIRECTORY) {
            Some(directory) => Evidence::in_directory(PathBuf::from(directory), &role)?,
            None => Evidence::new("reservation-parent")?,
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> TestResult {
            let directory = log.directory.clone();
            let inventory = directory.join("runtime/owner/inventory");
            if role == "parent" {
                assert!(!inventory.exists());
                let command = fixture_command(RESERVATION_TEST, "fresh-generic", &directory)?;
                let child = guard_spawn(WindowsCommandJob::spawn(command))?;
                let status = joined_root(&child.0)?;
                log.record(format!("fresh unrelated-Job child status={status}"))?;
                assert!(
                    status.success(),
                    "fresh generic Job fixture failed; inspect fresh-generic-output.log"
                );
                child.0.control.terminate_and_wait(Duration::from_secs(10))?;
                assert!(inventory.is_dir());
                assert!(std::fs::read_dir(&inventory)?.next().is_none());
                // After proven retirement ordinary cleanup can rename again.
                std::fs::rename(directory.join("runtime"), directory.join("retired-runtime"))?;
            } else if role == "fresh-generic" {
                let mut member = 0;
                assert_ne!(
                    unsafe {
                        IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut member)
                    },
                    0
                );
                assert_ne!(
                    member, 0,
                    "fixture must actually run under an unrelated Job"
                );
                assert!(
                    inspect_inventory(&inventory).is_err(),
                    "missing inventory is uncertainty"
                );
                let reservation = SessionPreparationReservation {
                    _classifier: SessionClassifier::publish_in(&inventory)?,
                };
                assert!(
                    !inspect_inventory(&inventory)?,
                    "empty owner publication is not execution"
                );
                let classifier = SessionClassifier::publish_in(&inventory)?;
                let record = classifier.record.clone();
                let command = fixture_command(RESERVATION_TEST, "live-classified", &directory)?;
                let child = guard_spawn(WindowsCommandJob::spawn_classified_with(
                    command,
                    Some(classifier),
                    |_| Ok(()),
                ))?;
                assert!(
                    joined_root(&child.0)?.success(),
                    "live-classified-output.log contains nested failure"
                );
                child.0.control.terminate_and_wait(Duration::from_secs(10))?;
                assert!(
                    !record.exists(),
                    "classified root retirement must prune only its own record"
                );
                assert!(reservation._classifier.record.exists());
                drop(reservation);
                log.record("fresh generic Job: reservation before preparation succeeds; nested membership and retirement confirmed")?;
            } else if role == "live-classified" {
                assert!(
                    inspect_inventory(&inventory)?,
                    "the parent reservation cannot hide this live classifier"
                );
                for target in [
                    &inventory,
                    &directory.join("runtime/owner"),
                    &directory.join("runtime"),
                ] {
                    let replacement = target.with_extension("moved");
                    let renamed = std::fs::rename(target, &replacement);
                    log.record(format!(
                        "ordinary rename target={} result={renamed:?}",
                        target.display()
                    ))?;
                    assert!(
                        renamed.is_err(),
                        "live inventory ancestry must not be renamed"
                    );
                    assert!(!replacement.exists());
                    // DELETE access is necessary even for POSIX rename flags.
                    // Denial before obtaining that handle is the tested bound;
                    // we make no claim against an administrator changing ACLs.
                    let delete = OpenOptions::new()
                        .access_mode(0x0001_0000)
                        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | 4)
                        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                        .open(target);
                    log.record(format!(
                        "DELETE-open target={} denied={}",
                        target.display(),
                        delete.is_err()
                    ))?;
                    assert!(delete.is_err());
                }
                let extra = SessionPreparationReservation {
                    _classifier: SessionClassifier::publish_in(&inventory)?,
                };
                assert!(
                    inspect_inventory(&inventory)?,
                    "a descendant's reservation cannot manufacture outside status"
                );
                drop(extra);
                let corrupt = inventory.join(format!("{}.job", uuid::Uuid::new_v4()));
                std::fs::write(&corrupt, b"partial")?;
                assert!(read_registered_record(&corrupt).is_err());
                std::fs::remove_file(&corrupt)?;
                log.record("live containment persists through attempted rename, replacement, and nested reservation")?;
            } else {
                return Err(format!("unexpected reservation role {role}").into());
            }
            Ok(())
        }));
        match outcome {
            Ok(Ok(())) => {
                log.passed = true;
                Ok(())
            }
            Ok(Err(error)) => {
                log.record(format!("FAILED: {error}"))?;
                Err(error)
            }
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic");
                let _ = log.record(format!("PANIC: {message}"));
                std::panic::resume_unwind(payload)
            }
        }
    }

    #[test]
    fn test_windows_session_classifier_publishes_before_assignment_and_denies_administration()
    -> TestResult {
        let mut log = Evidence::new("publication-and-rights")?;
        let classifier = SessionClassifier::publish()?;
        let record = classifier.record.clone();
        let name = read_registered_name(&record)?;
        assert!(
            std::fs::remove_file(&record).is_err(),
            "live publication must resist deletion"
        );
        assert!(
            std::fs::write(&record, b"replacement").is_err(),
            "live publication must resist replacement"
        );
        let wide_name = wide(&name);
        let query = owned(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide_name.as_ptr()) })?;
        for access in [
            0x0001,
            0x0002,
            0x0008,
            0x0004_0000,
            0x0008_0000,
            0x001f_001f,
        ] {
            let denied = unsafe { OpenJobObjectW(access, 0, wide_name.as_ptr()) };
            let error = io::Error::last_os_error();
            if !denied.is_null() {
                drop(owned(denied)?);
            }
            log.record(format!("access={access:#x} error={error}"))?;
            assert!(
                denied.is_null(),
                "administrative classifier open was granted"
            );
            assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
        }
        let mut observed_before_assign = false;
        let child = guard_spawn(WindowsCommandJob::spawn_classified_with(
            command_workload(),
            Some(classifier),
            |step| {
                if step == StartStep::Assign {
                    assert_eq!(read_registered_name(&record)?, name);
                    assert!(
                        query_members(
                            query.as_raw_handle(),
                            Instant::now() + Duration::from_secs(1)
                        )?
                        .is_empty()
                    );
                    observed_before_assign = true;
                }
                Ok(())
            },
        ))?;
        let members = wait_descendants(&child.0)?;
        log.record(format!(
            "before_assignment={observed_before_assign}; members={members:?}"
        ))?;
        assert!(observed_before_assign);
        assert!(record.exists());
        child.0.control.terminate_and_wait(Duration::from_secs(10))?;
        assert!(
            !record.exists(),
            "receipt must retire the exact inventory entry"
        );
        assert!(
            query_members(
                query.as_raw_handle(),
                Instant::now() + Duration::from_secs(1)
            )?
            .is_empty()
        );
        log.passed = true;
        Ok(())
    }

    #[test]
    fn test_windows_session_classifier_recognizes_scrubbed_nested_members() -> TestResult {
        if let Some(role) = std::env::var_os(ROLE) {
            let role = role.to_str().ok_or("invalid fixture role")?;
            let directory =
                PathBuf::from(std::env::var_os(DIRECTORY).ok_or("missing fixture directory")?);
            let mut log = Evidence::in_directory(directory.clone(), role)?;
            let before = inventory_directory()?;
            let before_member = current_process_is_session_member()?;
            let inherited_member: bool = serde_json::from_slice(&std::fs::read(
                directory.join("inherited-membership.json"),
            )?)?;
            let scoped_inventory = directory.join("exact-classifier-inventory");
            let records = std::fs::read_dir(&scoped_inventory)?
                .map(|entry| entry.map(|entry| entry.path()))
                .collect::<io::Result<Vec<_>>>()?;
            assert_eq!(records.len(), 1);
            let name = read_registered_name(&records[0])?;
            let exact =
                owned(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide(&name).as_ptr()) })?;
            // This process has one test and owns its environment. No marker or
            // home override may hide its actual enclosing session classifier.
            for key in [
                "AH_HOME",
                "HOME",
                "USERPROFILE",
                "LOCALAPPDATA",
                "AH_SESSION_ID",
                "AH_DAEMON_PID_FILE",
                "AH_DAEMON_CONTROL_SOCK",
            ] {
                unsafe {
                    std::env::set_var(key, directory.join("unrelated-projected-home"));
                }
            }
            let after = inventory_directory()?;
            let member = current_process_is_session_member()?;
            let mut native_member = 0;
            if unsafe {
                IsProcessInJob(
                    GetCurrentProcess(),
                    exact.as_raw_handle(),
                    &mut native_member,
                )
            } == 0
            {
                return Err(io::Error::last_os_error().into());
            }
            let scoped_member = inspect_inventory(&scoped_inventory)?;
            log.record(format!(
                "role={role} before={before:?} after={after:?} member={member}; inherited={inherited_member}; exact native={native_member}; actual scoped inspector={scoped_member}; classifier={name}"
            ))?;
            assert_eq!(
                before, after,
                "ownership discovery must not use projected home"
            );
            assert_eq!(
                before_member, member,
                "home scrubbing changed global membership"
            );
            // An ordinary CI Job does not erase a canonical runner's ancestor
            // classifier. Compare its inherited global result, then separately
            // prove the exact fresh classifier's positive/negative membership.
            // The actual inspector reads a byte-identical real published record
            // in the scoped inventory; this preserves a genuine false control
            // even when the global inventory correctly reports the outer owner.
            assert_eq!(member, inherited_member || role != "unrelated-ci");
            assert_eq!(native_member != 0, role != "unrelated-ci");
            assert_eq!(scoped_member, role != "unrelated-ci");
            if role == "unrelated-ci" {
                let missing = directory.join("never-initialized-inventory");
                let missing_error = inspect_inventory(&missing)
                    .err()
                    .ok_or("missing inventory incorrectly proved absence")?;
                assert_eq!(missing_error.kind(), io::ErrorKind::NotFound);
                assert!(
                    !missing.exists(),
                    "classification must not initialize unknown state"
                );
                log.record(
                    "initialized CI inventory allowed; missing concrete inventory is uncertainty",
                )?;
            }
            if role == "session-root" {
                let mut child =
                    fixture_command(MEMBER_TEST, "nested-member", &directory)?.spawn()?;
                let deadline = Instant::now() + Duration::from_secs(10);
                let status = loop {
                    if let Some(status) = child.try_wait()? {
                        break status;
                    }
                    if Instant::now() >= deadline {
                        child.kill()?;
                        child.wait()?;
                        return Err("nested fixture deadline".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                assert!(status.success());
            }
            log.passed = true;
            return Ok(());
        }
        let mut log = Evidence::new("membership-parent")?;
        // Publishing this still-empty owned classifier initializes a pristine
        // inventory without changing the parent's actual inherited membership.
        let mut classifier = Some(SessionClassifier::publish()?);
        let inherited_member = current_process_is_session_member()?;
        std::fs::write(
            log.directory.join("inherited-membership.json"),
            serde_json::to_vec(&inherited_member)?,
        )?;
        let published = classifier.as_ref().unwrap();
        let name = read_registered_name(&published.record)?;
        // Hold only QUERY across explicit session-root retirement so the
        // unrelated-CI negative examines that exact still-existing empty Job,
        // not a missing name. This handle is not process-lifetime authority.
        let exact = owned(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide(&name).as_ptr()) })?;
        let scoped_inventory = log.directory.join("exact-classifier-inventory");
        std::fs::create_dir(&scoped_inventory)?;
        let copied_record = scoped_inventory.join(published.record.file_name().unwrap());
        std::fs::copy(&published.record, &copied_record)?;
        assert_eq!(
            std::fs::read(&published.record)?,
            std::fs::read(&copied_record)?
        );
        log.record(format!(
            "inherited global membership={inherited_member}; exact published classifier={name}; byte-identical scoped record={}",
            copied_record.display()
        ))?;
        for role in ["session-root", "unrelated-ci"] {
            log.record(format!("phase=before-{role}"))?;
            let command = fixture_command(MEMBER_TEST, role, &log.directory)?;
            let child = guard_spawn(if role == "session-root" {
                WindowsCommandJob::spawn_classified_with(command, classifier.take(), |_| Ok(()))
            } else {
                WindowsCommandJob::spawn(command)
            })?;
            let state = child.0.control.0.lock().map_err(|_| io::Error::other("fixture lock"))?;
            let root = state.root.try_clone()?;
            drop(state);
            wait_until(&root, Instant::now() + Duration::from_secs(10))?;
            assert!(
                child.0.wait()?.success(),
                "membership child failed; inspect role/output logs"
            );
            child.0.control.terminate_and_wait(Duration::from_secs(10))?;
        }
        assert!(
            query_members(
                exact.as_raw_handle(),
                Instant::now() + Duration::from_secs(1)
            )?
            .is_empty()
        );
        log.passed = true;
        Ok(())
    }

    #[test]
    fn test_windows_session_classifier_query_handle_cannot_pin_crashed_owner() -> TestResult {
        let role = std::env::var(ROLE).ok();
        if matches!(role.as_deref(), Some("member-root" | "member-leaf")) {
            let directory =
                PathBuf::from(std::env::var_os(DIRECTORY).ok_or("missing fixture directory")?);
            let role = role.as_deref().ok_or("missing role")?;
            let mut log = Evidence::in_directory(directory.clone(), role)?;
            log.record(format!(
                "held exact test executable: {}",
                std::env::current_exe()?.display()
            ))?;
            if role == "member-leaf" {
                std::fs::write(
                    directory.join("leaf-ready.pending"),
                    std::process::id().to_string(),
                )?;
                std::fs::rename(
                    directory.join("leaf-ready.pending"),
                    directory.join("leaf-ready"),
                )?;
                std::thread::sleep(Duration::from_secs(30));
                return Err("held leaf survived owner-crash watchdog".into());
            }
            // This ordinary direct child inherits the already established
            // session Job. No second kill-on-close owner masks ancestor death.
            let mut command = fixture_command(CRASH_TEST, "member-leaf", &directory)?;
            command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
            let mut leaf = command.spawn()?;
            wait_file(&directory.join("leaf-ready"))?;
            log.record(format!("held descendant test executable pid={}", leaf.id()))?;
            std::fs::write(
                directory.join("member-root-ready"),
                std::process::id().to_string(),
            )?;
            std::thread::sleep(Duration::from_secs(30));
            let _ = leaf.kill();
            let _ = leaf.wait();
            return Err("held root survived owner-crash watchdog".into());
        }
        if role.as_deref() == Some("owner") {
            let directory =
                PathBuf::from(std::env::var_os(DIRECTORY).ok_or("missing fixture directory")?);
            let mut log = Evidence::in_directory(directory.clone(), "crash-owner")?;
            let command = fixture_command(CRASH_TEST, "member-root", &directory)?;
            let child = guard_spawn(WindowsCommandJob::spawn_session(command))?;
            wait_file(&directory.join("member-root-ready"))?;
            let leaf: u32 = std::fs::read_to_string(directory.join("leaf-ready"))?.parse()?;
            let members = vec![child.0.id(), leaf];
            let state = child.0.control.0.lock().map_err(|_| io::Error::other("fixture lock"))?;
            let classifier = state.classifier.as_ref().ok_or("classifier absent")?;
            let name = read_registered_name(&classifier.record)?;
            let manifest =
                serde_json::json!({"record": classifier.record, "name": name, "members": members});
            drop(state);
            log.record(&manifest)?;
            std::fs::write(
                directory.join("manifest.json"),
                serde_json::to_vec(&manifest)?,
            )?;
            std::fs::write(directory.join("owner-ready"), b"ready")?;
            // The parent kills this exact process handle; no Drop-based cleanup
            // may be counted as evidence for the anonymous owner's crash path.
            std::thread::sleep(Duration::from_secs(30));
            return Err("owner was not abruptly terminated before watchdog".into());
        }
        let mut log = Evidence::new("crash-parent")?;
        let owner = guard_spawn(WindowsCommandJob::spawn(fixture_command(
            CRASH_TEST,
            "owner",
            &log.directory,
        )?))?;
        wait_file(&log.directory.join("owner-ready"))?;
        let manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(log.directory.join("manifest.json"))?)?;
        let name = manifest["name"].as_str().ok_or("missing classifier name")?;
        let query = owned(unsafe { OpenJobObjectW(JOB_OBJECT_QUERY, 0, wide(name).as_ptr()) })?;
        let mut members = Vec::new();
        for pid in manifest["members"].as_array().ok_or("missing members")? {
            let pid = u32::try_from(pid.as_u64().ok_or("invalid PID")?)?;
            let process = owned(unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                    0,
                    pid,
                )
            })?;
            let mut in_job = 0;
            let mut exit_code = 0;
            let queried = unsafe {
                windows_sys::Win32::System::Threading::GetExitCodeProcess(
                    process.as_raw_handle(),
                    &mut exit_code,
                )
            };
            log.record(format!("phase=before-owner-crash; candidate_pid={pid}; exit_code_query={queried}; exit_code={exit_code}"))?;
            assert_ne!(
                unsafe {
                    IsProcessInJob(process.as_raw_handle(), query.as_raw_handle(), &mut in_job)
                },
                0
            );
            assert_ne!(in_job, 0, "PID reuse cannot identify a fixture member");
            assert_eq!(
                unsafe { WaitForSingleObject(process.as_raw_handle(), 0) },
                WAIT_TIMEOUT
            );
            members.push(process);
        }
        assert!(members.len() >= 2);
        let state = owner.0.control.0.lock().map_err(|_| io::Error::other("fixture lock"))?;
        let owner_process = state.root.try_clone()?;
        drop(state);
        log.record(format!(
            "phase=before-owner-crash; actual_live_members={}; query_handle_held=true",
            members.len()
        ))?;
        assert_ne!(
            unsafe { TerminateProcess(owner_process.as_raw_handle(), 19) },
            0
        );
        wait_until(&owner_process, Instant::now() + Duration::from_secs(5))?;
        // Do not retire the fixture's generic outer Job until observations are
        // frozen: that would conceal a broken anonymous session-owner lifetime.
        for process in &members {
            wait_until(process, Instant::now() + Duration::from_secs(5))?;
        }
        let empty = query_members(
            query.as_raw_handle(),
            Instant::now() + Duration::from_secs(1),
        )?
        .is_empty();
        log.record(format!("phase=before-private-cleanup; exact_members_exited=true; classifier_empty={empty}; query_handle_held=true"))?;
        assert!(empty);
        let record = PathBuf::from(manifest["record"].as_str().ok_or("missing record")?);
        assert!(
            record.exists(),
            "owner crash must not claim a durable retirement receipt"
        );
        // This exact test-owned record is removed only after the retained
        // object waits and empty-classifier proof above, never by a PID sweep.
        test_remove_publication(&record)?;
        owner.0.control.terminate_and_wait(Duration::from_secs(10))?;
        log.passed = true;
        Ok(())
    }

    /// A private scope must not authorize cold service creation merely because
    /// the AH classifier set matches: an anonymous terminal/recorder Job can
    /// shorten that lifetime without adding another AH classifier. The fixed
    /// scope root stays alive as a witness outside the generic child Job.
    #[test]
    fn test_windows_session_classifier_does_not_hide_shorter_generic_job_lifetime() -> TestResult {
        run_immediate_job_case(false)
    }

    #[test]
    fn test_windows_private_service_scope_distinguishes_warm_use_from_cold_creation() -> TestResult
    {
        run_immediate_job_case(true)
    }

    fn run_immediate_job_case(private: bool) -> TestResult {
        let test_name = if private {
            PRIVATE_TEST
        } else {
            IMMEDIATE_TEST
        };
        if let Some(role) = std::env::var_os(ROLE) {
            let role = role.to_str().ok_or("invalid immediate-Job fixture role")?;
            let directory =
                PathBuf::from(std::env::var_os(DIRECTORY).ok_or("missing fixture directory")?);
            let mut log = Evidence::in_directory(directory.clone(), role)?;
            if private && role == "foreign-owner" {
                std::fs::write(directory.join("foreign-ready"), b"ready")?;
                wait_file(&directory.join("foreign-release"))?;
                log.passed = true;
                return Ok(());
            }
            if role == "scope-witness" {
                if private {
                    let access = current_private_service_scope(&[
                        directory.join("state/service.pid"),
                        directory.join("sockets/control.sock"),
                    ])?
                    .ok_or("private owner scope missing")?;
                    access.require_current_process_is_owner()?;
                    assert!(access.is_cold_start_owner()?);
                }
                for child_role in ["raw-descendant", "generic-job-descendant"] {
                    let mut command = fixture_command(test_name, child_role, &directory)?;
                    command.env(
                        "AH_CLASSIFIER_FIXTURE_WITNESS_PID",
                        std::process::id().to_string(),
                    );
                    if child_role == "generic-job-descendant" {
                        let child = guard_spawn(WindowsCommandJob::spawn(command))?;
                        let state = child
                            .0
                            .control
                            .0
                            .lock()
                            .map_err(|_| io::Error::other("fixture lock"))?;
                        let root = state.root.try_clone()?;
                        drop(state);
                        wait_until(&root, Instant::now() + Duration::from_secs(10))?;
                        assert!(
                            child.0.wait()?.success(),
                            "generic child failed; inspect its full output log"
                        );
                        if private {
                            let access = current_private_service_scope(&[
                                directory.join("state/service.pid"),
                                directory.join("sockets/control.sock"),
                            ])?
                            .ok_or("private scope missing after client exit")?;
                            assert!(
                                access.validate_service_process(&root).is_err(),
                                "retained exited in-scope handle must not prove a live service"
                            );
                            log.record("retained exited in-scope candidate rejected before child Job teardown")?;
                        }
                        child.0.control.terminate_and_wait(Duration::from_secs(10))?;
                    } else {
                        let mut child = command.spawn()?;
                        let deadline = Instant::now() + Duration::from_secs(10);
                        let status = loop {
                            match child.try_wait() {
                                Ok(Some(status)) => break status,
                                Ok(None) if Instant::now() < deadline => {
                                    std::thread::sleep(Duration::from_millis(10))
                                }
                                result => {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    return Err(format!(
                                        "raw witness child did not finish: {result:?}"
                                    )
                                    .into());
                                }
                            }
                        };
                        assert!(
                            status.success(),
                            "raw child failed; inspect its full output log"
                        );
                    }
                }
            } else {
                let witness_pid: u32 =
                    std::env::var("AH_CLASSIFIER_FIXTURE_WITNESS_PID")?.parse()?;
                let witness = owned(unsafe {
                    OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                        0,
                        witness_pid,
                    )
                })?;
                assert_eq!(
                    unsafe { WaitForSingleObject(witness.as_raw_handle(), 0) },
                    WAIT_TIMEOUT,
                    "the independently retained scope root must remain live"
                );
                let session_member = current_process_is_session_member()?;
                // NULL is specifically the calling process's immediate Job,
                // not an arbitrary ancestor. No lifetime handle is reopened.
                // https://learn.microsoft.com/en-us/windows/win32/api/jobapi2/nf-jobapi2-queryinformationjobobject
                let immediate = query_members(
                    std::ptr::null_mut(),
                    Instant::now() + Duration::from_secs(1),
                )?;
                let contains_witness = immediate.contains(&witness_pid);
                log.record(format!("session_member={session_member}; scope_witness_live=true; immediate_job_members={immediate:?}; immediate_contains_scope_witness={contains_witness}"))?;
                assert!(
                    session_member,
                    "both topologies inherit the exact AH classifier"
                );
                assert_eq!(
                    contains_witness,
                    role == "raw-descendant",
                    "generic child Job must not borrow the longer private scope lifetime"
                );
                if private {
                    let paths = [
                        directory.join("state/service.pid"),
                        directory.join("sockets/control.sock"),
                    ];
                    let access = current_private_service_scope(&paths)?
                        .ok_or("actual private scope discovery returned no lease")?;
                    access.validate_service_process(&witness)?;
                    access.validate_owner_process(&witness)?;
                    assert!(
                        access.require_current_process_is_owner().is_err(),
                        "a descendant must not impersonate its exact owner"
                    );
                    let foreign_pid: u32 =
                        std::env::var("AH_CLASSIFIER_FIXTURE_FOREIGN_PID")?.parse()?;
                    let foreign = owned(unsafe {
                        OpenProcess(
                            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                            0,
                            foreign_pid,
                        )
                    })?;
                    assert_eq!(
                        unsafe { WaitForSingleObject(foreign.as_raw_handle(), 0) },
                        WAIT_TIMEOUT
                    );
                    assert!(
                        access.validate_service_process(&foreign).is_err(),
                        "same-path foreign service must not become usable"
                    );
                    assert!(access.validate_owner_process(&foreign).is_err());
                    let cold = access.require_cold_start_owner();
                    log.record(format!(
                        "private_warm_use=true; private_cold_allowed={}; scope_id={}",
                        cold.is_ok(),
                        access.scope_id()
                    ))?;
                    assert_eq!(
                        cold.is_ok(),
                        role == "raw-descendant",
                        "actual private creation API must reject the shorter generic Job"
                    );
                    let unrelated = directory
                        .parent()
                        .ok_or("fixture directory parent missing")?
                        .join("unowned-service.pid");
                    assert!(
                        current_private_service_scope(&[unrelated])?.is_none(),
                        "scope must not cover sibling state"
                    );
                }
            }
            log.passed = true;
            return Ok(());
        }
        let mut log = Evidence::new("immediate-job-parent")?;
        let mut command = fixture_command(test_name, "scope-witness", &log.directory)?;
        let roots = [log.directory.join("state"), log.directory.join("sockets")];
        // The foreign owner is genuinely live while the current scope queries
        // the same paths. Its exact handle remains held through all assertions.
        let foreign = if private {
            for root in &roots {
                std::fs::create_dir(root)?;
            }
            let child = guard_spawn(WindowsCommandJob::spawn_private_workload(
                fixture_command(test_name, "foreign-owner", &log.directory)?,
                PrivateWorkloadScope::new(roots.clone())?,
            ))?;
            wait_file(&log.directory.join("foreign-ready"))?;
            command.env(
                "AH_CLASSIFIER_FIXTURE_FOREIGN_PID",
                child.0.id().to_string(),
            );
            Some(child)
        } else {
            None
        };
        // A concrete crash-stale private record has no live kernel object. It
        // must not shadow either live scope, and discovery must not prune it.
        let stale = if private {
            let mut classifier =
                SessionClassifier::publish_private(PrivateWorkloadScope::new(roots.clone())?)?;
            let record = classifier.record.clone();
            classifier.execution_allocated();
            drop(classifier);
            Some(TestOwnedStaleRecord(record))
        } else {
            None
        };
        let scope = guard_spawn(if private {
            WindowsCommandJob::spawn_private_workload(command, PrivateWorkloadScope::new(roots)?)
        } else {
            WindowsCommandJob::spawn_session(command)
        })?;
        let state = scope.0.control.0.lock().map_err(|_| io::Error::other("fixture lock"))?;
        let root = state.root.try_clone()?;
        drop(state);
        wait_until(&root, Instant::now() + Duration::from_secs(10))?;
        assert!(
            scope.0.wait()?.success(),
            "scope fixture failed; inspect per-role full output"
        );
        if private {
            assert!(
                current_private_service_scope(&[log.directory.join("state/service.pid")]).is_err(),
                "a client outside the private lifetime must not reuse it"
            );
            assert!(
                stale.as_ref().ok_or("stale record guard absent")?.0.exists(),
                "discovery must not prune stale records"
            );
        }
        scope.0.control.terminate_and_wait(Duration::from_secs(10))?;
        if let Some(foreign) = foreign {
            std::fs::write(log.directory.join("foreign-release"), b"released")?;
            foreign.0.control.terminate_and_wait(Duration::from_secs(10))?;
        }
        log.record("both lifetime topologies passed before final owner return")?;
        log.passed = true;
        Ok(())
    }

    struct TestOwnedStaleRecord(PathBuf);
    impl Drop for TestOwnedStaleRecord {
        fn drop(&mut self) {
            if let Err(error) = test_remove_publication(&self.0) {
                crate::windows::report_test_diagnostic(format_args!(
                    "test-owned stale record cleanup failed at {}: {error}",
                    self.0.display()
                ));
            }
        }
    }

    #[test]
    fn test_windows_session_classifier_inventory_uncertainty_is_not_absence() -> TestResult {
        let mut log = Evidence::new("inventory-uncertainty")?;
        let directory = tempfile::tempdir()?;
        assert!(!inspect_inventory(directory.path())?);
        let id = uuid::Uuid::new_v4();
        let record = directory.path().join(format!("{id}.job"));
        for data in [
            String::new(),
            CONTENT_PREFIX.to_string(),
            format!("{CONTENT_PREFIX}{id}"),
            "x".repeat(129),
        ] {
            std::fs::write(&record, &data)?;
            let result = inspect_inventory(directory.path());
            log.record(format!(
                "partial_length={} rejected={}",
                data.len(),
                result.is_err()
            ))?;
            assert!(result.is_err());
        }
        std::fs::write(&record, format!("{CONTENT_PREFIX}{id}\n"))?;
        assert!(
            !inspect_inventory(directory.path())?,
            "only the exact absent classifier is stale"
        );
        use std::os::windows::fs::OpenOptionsExt;
        let exclusive = OpenOptions::new().read(true).share_mode(0).open(&record)?;
        assert!(
            inspect_inventory(directory.path()).is_err(),
            "unreadable record must block"
        );
        drop(exclusive);
        assert!(
            record.exists(),
            "inspection must never prune an unassigned intent"
        );
        std::fs::remove_file(&record)?;
        std::fs::create_dir(&record)?;
        assert!(inspect_inventory(directory.path()).is_err());
        log.passed = true;
        Ok(())
    }

    #[test]
    fn test_windows_outer_private_owner_cannot_adopt_a_nested_private_service() -> TestResult {
        let role = std::env::var(ROLE).unwrap_or_else(|_| "parent".into());
        let mut log = match std::env::var_os(DIRECTORY) {
            Some(directory) => Evidence::in_directory(PathBuf::from(directory), &role)?,
            None => Evidence::new("nested-private-parent")?,
        };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> TestResult {
            let directory = log.directory.clone();
            let inner_root = directory.join("inner");
            std::fs::create_dir_all(&inner_root)?;
            if role == "inner-owner" {
                let inner = current_private_service_scope(&[inner_root.join("service.pid")])?
                    .ok_or("inner private lease missing")?;
                inner.require_current_process_is_owner()?;
                let outer = current_private_service_scope(&[directory.join("outer.pid")])?
                    .ok_or("longer-lived outer lease missing")?;
                let outer_pid: u32 = std::env::var("AH_CLASSIFIER_OUTER_PID")?.parse()?;
                let process = owned(unsafe {
                    OpenProcess(
                        PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                        0,
                        outer_pid,
                    )
                })?;
                outer.validate_service_process(&process)?;
                log.record("inner owner can consume longer-lived outer service")?;
                std::fs::write(inner_root.join("ready"), b"live inner owner")?;
                wait_file(&inner_root.join("release"))?;
            } else {
                let (child_role, roots) = if role == "parent" {
                    ("outer-owner", vec![directory.clone()])
                } else {
                    ("inner-owner", vec![inner_root.clone()])
                };
                let mut command = fixture_command(NESTED_PRIVATE_TEST, child_role, &directory)?;
                command.env("AH_CLASSIFIER_OUTER_PID", std::process::id().to_string());
                let child = guard_spawn(WindowsCommandJob::spawn_private_workload(
                    command,
                    PrivateWorkloadScope::new(roots)?,
                ))?;
                if role == "outer-owner" {
                    wait_file(&inner_root.join("ready"))?;
                    let state = child
                        .0
                        .control
                        .0
                        .lock()
                        .map_err(|_| io::Error::other("nested owner lock"))?;
                    let inner_process = state.root.try_clone()?;
                    drop(state);
                    let outer = current_private_service_scope(&[directory.join("outer.pid")])?
                        .ok_or("outer private lease missing")?;
                    let nested_path_denied =
                        current_private_service_scope(&[inner_root.join("service.pid")]).is_err();
                    // Every path keeps its live owner. B does not cover the
                    // outer socket, but that must not hide B's state ownership
                    // and authorize a mixed request under A instead.
                    let mixed_paths_denied = current_private_service_scope(&[
                        inner_root.join("service.pid"),
                        directory.join("outer.sock"),
                    ])
                    .is_err();
                    let nested_service_denied =
                        outer.validate_service_process(&inner_process).is_err();
                    let inner_still_live =
                        unsafe { WaitForSingleObject(inner_process.as_raw_handle(), 0) }
                            == WAIT_TIMEOUT;
                    log.record(format!("nested_path_denied={nested_path_denied}; mixed_paths_denied={mixed_paths_denied}; nested_service_denied={nested_service_denied}; inner_still_live={inner_still_live}"))?;
                    assert!(
                        nested_path_denied,
                        "outer client must not fall back to A for B's more-specific private paths"
                    );
                    assert!(
                        nested_service_denied,
                        "ancestor Job membership must not adopt a shorter private service"
                    );
                    assert!(
                        mixed_paths_denied,
                        "an A-only socket must not hide B's live ownership of a requested state path"
                    );
                    assert!(inner_still_live, "denial must not terminate either owner");
                    std::fs::write(inner_root.join("release"), b"complete")?;
                }
                let state =
                    child.0.control.0.lock().map_err(|_| io::Error::other("nested owner lock"))?;
                let root = state.root.try_clone()?;
                drop(state);
                wait_until(&root, Instant::now() + Duration::from_secs(10))?;
                assert!(
                    child.0.wait()?.success(),
                    "nested owner fixture failed; inspect its captured output"
                );
                child.0.control.terminate_and_wait(Duration::from_secs(10))?;
            }
            Ok(())
        }));
        match outcome {
            Ok(Ok(())) => {
                log.passed = true;
                Ok(())
            }
            Ok(Err(error)) => {
                log.record(format!("FAILED: {error}"))?;
                Err(error)
            }
            Err(payload) => {
                let message = payload
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| payload.downcast_ref::<&str>().copied())
                    .unwrap_or("non-string panic");
                let _ = log.record(format!("PANIC: {message}"));
                std::panic::resume_unwind(payload)
            }
        }
    }

    #[test]
    fn test_windows_session_classifier_failed_publication_and_assignment_keep_ownership()
    -> TestResult {
        let mut log = Evidence::new("failed-publication-assignment")?;
        let directory = tempfile::tempdir()?;
        let not_directory = directory.path().join("not-directory");
        std::fs::write(&not_directory, b"occupied")?;
        assert!(SessionClassifier::publish_in(&not_directory).is_err());
        assert_eq!(std::fs::read(&not_directory)?, b"occupied");
        for failed_step in [StartStep::Assign, StartStep::Classifier, StartStep::Resume] {
            log.record(format!("phase=before-spawn; failing={failed_step:?}"))?;
            let classifier = SessionClassifier::publish_in(directory.path())?;
            let record = classifier.record.clone();
            let failure = match WindowsCommandJob::spawn_classified_with(
                command_workload(),
                Some(classifier),
                |step| {
                    if step == failed_step {
                        Err(io::Error::other("injected initialization failure"))
                    } else {
                        Ok(())
                    }
                },
            ) {
                Ok(child) => {
                    drop(Workload(child));
                    return Err("expected assignment failure".into());
                }
                Err(failure) => failure,
            };
            assert!(record.exists(), "allocated root keeps its inventory intent");
            failure.retire(Duration::from_secs(10))?;
            assert!(!record.exists());
            failure.retire(Duration::from_secs(10))?;
        }
        let classifier = SessionClassifier::publish_in(directory.path())?;
        let record = classifier.record.clone();
        let command = Command::new(directory.path().join("missing-executable.exe"));
        let failure =
            WindowsCommandJob::spawn_classified_with(command, Some(classifier), |_| Ok(()));
        assert!(failure.is_err());
        assert!(
            !record.exists(),
            "confirmed no-allocation failure releases its entry"
        );
        log.passed = true;
        Ok(())
    }
}
