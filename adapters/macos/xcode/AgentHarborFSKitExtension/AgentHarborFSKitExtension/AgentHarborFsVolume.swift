
@preconcurrency import Foundation
@preconcurrency import FSKit
import os
import Darwin
import AgentHarborFSOpenRecords

@_silgen_name("af_register_process")
func af_register_process(_ fs: UInt64, _ pid: UInt32, _ parent_pid: UInt32, _ uid: UInt32, _ gid: UInt32, _ out_pid: UnsafeMutablePointer<UInt32>?) -> Int32

@_silgen_name("agentharborfs_bridge_statfs")
func agentharborfs_bridge_statfs(_ core: UnsafeMutableRawPointer?, _ buffer: UnsafeMutablePointer<CChar>?, _ buffer_size: size_t) -> Int32

@_silgen_name("af_getattr")
func af_getattr(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ buffer: UnsafeMutablePointer<CChar>?, _ buffer_size: size_t) -> Int32

@_silgen_name("af_stats")
func af_stats(_ fs: UInt64, _ out_stats: UnsafeMutablePointer<UInt8>?, _ stats_size: size_t) -> Int32

@_silgen_name("af_mkdir")
func af_mkdir(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ mode: UInt32) -> Int32

@_silgen_name("af_readdir")
func af_readdir(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ buffer: UnsafeMutablePointer<CChar>?, _ buffer_size: size_t, _ out_len: UnsafeMutablePointer<size_t>?) -> Int32

@_silgen_name("af_open")
func af_open(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ options: UnsafePointer<CChar>?, _ handle: UnsafeMutablePointer<UInt64>?) -> Int32

@_silgen_name("af_open_by_id")
func af_open_by_id(_ fs: UInt64, _ pid: UInt32, _ node_id: UInt64, _ options: UnsafePointer<CChar>?, _ handle: UnsafeMutablePointer<UInt64>?) -> Int32

@_silgen_name("af_read")
func af_read(_ fs: UInt64, _ pid: UInt32, _ handle: UInt64, _ offset: UInt64, _ buffer: UnsafeMutableRawPointer?, _ length: UInt32, _ bytes_read: UnsafeMutablePointer<UInt32>?) -> Int32

@_silgen_name("af_write")
func af_write(_ fs: UInt64, _ pid: UInt32, _ handle: UInt64, _ offset: UInt64, _ buffer: UnsafeRawPointer?, _ length: UInt32, _ bytes_written: UnsafeMutablePointer<UInt32>?) -> Int32

@_silgen_name("af_close")
func af_close(_ fs: UInt64, _ pid: UInt32, _ handle: UInt64) -> Int32

@_silgen_name("af_symlink")
func af_symlink(_ fs: UInt64, _ pid: UInt32, _ target: UnsafePointer<CChar>?, _ linkpath: UnsafePointer<CChar>?) -> Int32

@_silgen_name("af_readlink")
func af_readlink(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ buffer: UnsafeMutablePointer<CChar>?, _ buffer_size: size_t) -> Int32

@_silgen_name("af_link")
func af_link(_ fs: UInt64, _ pid: UInt32, _ oldpath: UnsafePointer<CChar>?, _ newpath: UnsafePointer<CChar>?) -> Int32

@_silgen_name("af_mknod")
func af_mknod(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ mode: UInt32, _ dev: UInt64) -> Int32

@_silgen_name("af_rename")
func af_rename(_ fs: UInt64, _ pid: UInt32, _ oldpath: UnsafePointer<CChar>?, _ newpath: UnsafePointer<CChar>?) -> Int32

@_silgen_name("af_rmdir")
func af_rmdir(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?) -> Int32

@_silgen_name("af_unlink")
func af_unlink(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?) -> Int32

@_silgen_name("af_truncate")
func af_truncate(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ length: UInt64) -> Int32

@_silgen_name("af_set_times")
func af_set_times(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ atime: Int64, _ mtime: Int64, _ ctime: Int64, _ birthtime: Int64) -> Int32

@_silgen_name("af_set_mode")
func af_set_mode(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ mode: UInt32) -> Int32

@_silgen_name("af_set_owner")
func af_set_owner(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ uid: UInt32, _ gid: UInt32) -> Int32

@_silgen_name("af_xattr_get")
func af_xattr_get(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ name: UnsafePointer<CChar>?, _ buffer: UnsafeMutableRawPointer?, _ buffer_size: size_t, _ out_len: UnsafeMutablePointer<size_t>?) -> Int32

@_silgen_name("af_xattr_set")
func af_xattr_set(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ name: UnsafePointer<CChar>?, _ value: UnsafeRawPointer?, _ value_len: size_t) -> Int32

@_silgen_name("af_xattr_list")
func af_xattr_list(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ buffer: UnsafeMutableRawPointer?, _ buffer_size: size_t, _ out_len: UnsafeMutablePointer<size_t>?) -> Int32

@_silgen_name("af_resolve_id")
func af_resolve_id(_ fs: UInt64, _ pid: UInt32, _ path: UnsafePointer<CChar>?, _ node_id: UnsafeMutablePointer<UInt64>?, _ parent_id: UnsafeMutablePointer<UInt64>?) -> Int32

@_silgen_name("af_create_child_by_id")
func af_create_child_by_id(_ fs: UInt64, _ parent_id: UInt64, _ name_ptr: UnsafePointer<UInt8>?, _ name_len: Int, _ item_type: UInt32, _ mode: UInt32, _ out_node_id: UnsafeMutablePointer<UInt64>?) -> Int32

@_silgen_name("af_control_request")
func af_control_request(_ fs: UInt64, _ request_data: UnsafePointer<UInt8>?, _ request_len: Int, _ response_data: UnsafeMutablePointer<UInt8>?, _ response_max_len: Int, _ response_actual_len: UnsafeMutablePointer<Int>?) -> Int32

@_silgen_name("af_set_overlay_root")
func af_set_overlay_root(_ fs: UInt64, _ lower_root: UnsafePointer<CChar>?) -> Int32

@_silgen_name("af_set_backstore")
func af_set_backstore(_ fs: UInt64, _ device_path: UnsafePointer<CChar>?, _ block_size: UInt64) -> Int32

@_silgen_name("af_set_backstore_create")
func af_set_backstore_create(_ fs: UInt64, _ capacity_bytes: UInt64, _ block_size: UInt64) -> Int32

@_silgen_name("af_set_backstore_create_in_dir")
func af_set_backstore_create_in_dir(_ fs: UInt64, _ capacity_bytes: UInt64, _ block_size: UInt64, _ backing_dir: UnsafePointer<CChar>?) -> Int32

/// Physical extent on the backing block device.
struct AfBlockExtent {
    var device_offset: UInt64
    var length: UInt64
}

@_silgen_name("af_get_file_extents")
func af_get_file_extents(
    _ fs: UInt64,
    _ branch_id: UnsafePointer<CChar>?,
    _ path: UnsafePointer<CChar>?,
    _ offset: UInt64,
    _ length: UInt64,
    _ out_extents: UnsafeMutablePointer<AfBlockExtent>?,
    _ max_extents: UInt32,
    _ out_count: UnsafeMutablePointer<UInt32>?
) -> Int32

@_silgen_name("af_blockmap_file")
func af_blockmap_file(
    _ fs: UInt64,
    _ branch_id: UnsafePointer<CChar>?,
    _ path: UnsafePointer<CChar>?,
    _ offset: UInt64,
    _ length: UInt64,
    _ is_write: UInt32,
    _ out_extents: UnsafeMutablePointer<AfBlockExtent>?,
    _ max_extents: UInt32,
    _ out_count: UnsafeMutablePointer<UInt32>?
) -> Int32

@_silgen_name("af_complete_io")
func af_complete_io(
    _ fs: UInt64,
    _ branch_id: UnsafePointer<CChar>?,
    _ path: UnsafePointer<CChar>?,
    _ offset: UInt64,
    _ length: UInt64,
    _ is_write: UInt32
) -> Int32

@_silgen_name("af_init_device_allocator")
func af_init_device_allocator(
    _ fs: UInt64,
    _ device_capacity: UInt64,
    _ block_size: UInt64
) -> Int32

/// User-space counterpart of `af_init_device_allocator`: tells the core how
/// large the mounted volume is when I/O runs through the InMemory backstore.
/// 0 means "no limit".
@_silgen_name("af_set_memory_limit")
func af_set_memory_limit(_ fs: UInt64, _ max_bytes: UInt64) -> Int32

/// Capacity the core enforces, in bytes; `UInt64.max` when unlimited.
/// Reported verbatim as the volume size so `df` cannot disagree with the
/// allocator.
@_silgen_name("af_capacity_bytes")
func af_capacity_bytes(_ fs: UInt64) -> UInt64

/// Whether the core enforces POSIX permissions (`security.enforce_posix_permissions`):
/// 1 when it does, 0 when it does not, -1 for an unknown handle. The volume
/// asks it for each call that has no caller identity and keeps no copy
/// (specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Caller Identity).
@_silgen_name("af_fs_enforces_permissions")
func af_fs_enforces_permissions(_ fs: UInt64) -> Int32

/// The core's handle operations, as `OpenRecordFlow` needs them: the C API's
/// `af_open_by_id`, `af_open` and `af_close`, with the open options
/// `OpenRecordModes.coreOpenOptionsJSON` gives for exactly the requested modes.
private struct FFICoreHandles: CoreHandleOperations {
    let fs: UInt64

    func open(nodeID: UInt64, modes: OpenRecordModes, pid: UInt32) -> Result<UInt64, CoreError> {
        var handle: UInt64 = 0
        let result = modes.coreOpenOptionsJSON.withCString { options in
            af_open_by_id(fs, pid, nodeID, options, &handle)
        }
        return result == 0 ? .success(handle) : .failure(CoreError(code: result))
    }

    func open(path: [UInt8], modes: OpenRecordModes, pid: UInt32) -> Result<UInt64, CoreError> {
        var handle: UInt64 = 0
        let cPath = path.map { CChar(bitPattern: $0) } + [0]
        let result = modes.coreOpenOptionsJSON.withCString { options in
            cPath.withUnsafeBufferPointer { pathPtr in
                af_open(fs, pid, pathPtr.baseAddress, options, &handle)
            }
        }
        return result == 0 ? .success(handle) : .failure(CoreError(code: result))
    }

    func close(handle: UInt64, pid: UInt32) -> CoreError? {
        let result = af_close(fs, pid, handle)
        return result == 0 ? nil : CoreError(code: result)
    }
}

@available(macOS 15.4, *)
class AgentHarborFsVolume: FSVolume {

    // MARK: - Byte helpers

    /// Call body with a NUL-terminated C string created from a Data buffer.
    @inline(__always)
    fileprivate func withNullTerminatedCStr<R>(_ bytes: Data, _ body: (UnsafePointer<CChar>) -> R) -> R {
        var tmp = bytes
        tmp.append(0)
        return tmp.withUnsafeBytes { raw in
            let ptr = raw.bindMemory(to: CChar.self).baseAddress!
            return body(ptr)
        }
    }

    /// Join directory bytes with the provided child name without materializing Swift Strings.
    @inline(__always)
    private func constructPathBytes(for name: FSFileName, in directory: AgentHarborFsItem) -> Data {
        var output = directory.pathBytes
        if output.last != 0x2f { // '/'
            output.append(0x2f)
        }
        output.append(contentsOf: name.data)
        return output
    }

    /// Convert AfResult error codes to FSKit errors
    /// Returns nil for success (AfOk = 0), or an Error for actual errors
    fileprivate func afResultToFSKitError(_ result: Int32) -> Error? {
        switch result {
        case 0: // AfOk - success, no error
            return nil
        case 1: // AfErrPerm -> EPERM
            return fs_errorForPOSIXError(POSIXError.EPERM.rawValue)
        case 2: // AfErrNotFound -> ENOENT
            return fs_errorForPOSIXError(POSIXError.ENOENT.rawValue)
        case 9: // AfErrBadf -> EBADF
            return fs_errorForPOSIXError(POSIXError.EBADF.rawValue)
        case 13: // AfErrAcces -> EACCES
            return fs_errorForPOSIXError(POSIXError.EACCES.rawValue)
        case 16: // AfErrBusy -> EBUSY
            return fs_errorForPOSIXError(POSIXError.EBUSY.rawValue)
        case 17: // AfErrExists -> EEXIST
            return fs_errorForPOSIXError(POSIXError.EEXIST.rawValue)
        case 20: // AfErrNotDir -> ENOTDIR
            return fs_errorForPOSIXError(POSIXError.ENOTDIR.rawValue)
        case 21: // AfErrIsDir -> EISDIR
            return fs_errorForPOSIXError(POSIXError.EISDIR.rawValue)
        case 22: // AfErrInval -> EINVAL
            return fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
        case 24: // AfErrMfile -> EMFILE
            return fs_errorForPOSIXError(POSIXError.EMFILE.rawValue)
        case 28: // AfErrNospc -> ENOSPC
            return fs_errorForPOSIXError(POSIXError.ENOSPC.rawValue)
        case 30: // AfErrRofs -> EROFS
            return fs_errorForPOSIXError(POSIXError.EROFS.rawValue)
        case 62: // AfErrLoop -> ELOOP
            return fs_errorForPOSIXError(POSIXError.ELOOP.rawValue)
        case 63: // AfErrNameTooLong -> ENAMETOOLONG
            return fs_errorForPOSIXError(POSIXError.ENAMETOOLONG.rawValue)
        case 66: // AfErrNotEmpty -> ENOTEMPTY
            return fs_errorForPOSIXError(POSIXError.ENOTEMPTY.rawValue)
        case 95: // AfErrUnsupported -> ENOTSUP
            return fs_errorForPOSIXError(POSIXError.ENOTSUP.rawValue)
        default:
            return fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }
    }

    /// The FSKit error for an error thrown through the open-record flow: a
    /// call with no caller identity while the core enforces permissions is
    /// `EPERM` (§ Caller Identity), a core error maps as `afResultToFSKitError`
    /// maps it, and any other error passes through unchanged.
    fileprivate func fskitError(for error: Error) -> Error {
        switch error {
        case is NoCallerIdentity:
            return fs_errorForPOSIXError(POSIXError.EPERM.rawValue)
        case let core as CoreError:
            return afResultToFSKitError(core.code) ?? fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        default:
            return error
        }
    }

    // MARK: - Control file (.agentharborfs/control) support
    //
    // The control pseudo-file provides an xattr-based RPC interface for SSZ-encoded
    // control plane requests (snapshot create, branch create, etc.).
    // Protocol: client sets xattr "user.afs.rpc" with framed request → extension
    // processes it and stores the framed response → client gets xattr "user.afs.rpc"
    // to retrieve the response.
    // Note: We use xattrs instead of write+read because FSKit's VFS layer caches
    // written data and serves it for subsequent reads without calling the volume's
    // read handler.
    private static let controlPath = Data("/.agentharborfs/control".utf8)
    private static let agentharborfsDir = Data("/.agentharborfs".utf8)
    private static let controlNodeId: UInt64 = 0xAF_C0DE_0001  // Synthetic node ID for .agentharborfs/control
    private static let agentharborfsDirNodeId: UInt64 = 0xAF_C0DE_0002  // Synthetic node ID for .agentharborfs/
    /// The xattr name used for control RPC requests and responses.
    private static let controlRpcXattr = "user.afs.rpc"
    /// The xattr name used for overlay root configuration.
    private static let overlayXattr = "user.afs.overlay"
    /// The xattr name used for backstore configuration (BumpAllocator mode).
    private static let backstoreXattr = "user.afs.backstore"
    private static let controlRpcXattrBytes = Data("user.afs.rpc".utf8)
    /// Pending control response buffer, keyed by file handle.
    private var controlResponses: [UInt64: Data] = [:]
    // SYNCHRONIZATION CONTRACT
    // ------------------------
    // FsCore is the single synchronization authority for filesystem state: it is
    // internally thread-safe, and this adapter deliberately does NOT wrap core
    // calls in a lock of its own. That is the intended design — one authority, no
    // double-locking, no adapter-side bottleneck — and it puts a standing
    // obligation on the core NOT to hold a global lock across blocking I/O (see
    // 96c21c070, where it did, and every mount on the volume wedged).
    //
    // A `coreQueue` used to wrap all 37 core call sites. It was declared
    // `.concurrent`, so `sync` on it ran the block inline and provided NO mutual
    // exclusion at all — pure ceremony that read like a lock. It actively misled:
    // 308f0bd05 ("serialize af_resolve_id calls through coreQueue") was a fix
    // routed through a mechanism that had been a no-op for five weeks. Removed
    // rather than kept, because a construct reviewers mistake for a lock is worse
    // than no construct.
    //
    // The queues below are DIFFERENT: they are serial and they protect real
    // adapter-owned state (the item cache, the per-PID control RPC slots; the
    // open records are guarded by `OpenRecordFlow`'s own serial queue). They stay.
    private let controlQueue = DispatchQueue(label: "com.agentharbor.AgentHarborFS.control")
    /// Next synthetic handle ID for control file opens.
    private var nextControlHandle: UInt64 = 0xAF_00_0001
    /// Pending xattr-based RPC responses, keyed by calling PID.
    ///
    /// The xattr RPC protocol is a two-step exchange — `setxattr(req)` runs the
    /// FFI and stores the response, then `getxattr()` reads it back. With
    /// concurrent clients the response slot must be partitioned per-caller,
    /// or one client's `getxattr` would observe another client's response
    /// (the symptom: `unexpected response to snapshot_create:
    /// SnapshotList(...)` from the FSKit provider matrix concurrency test).
    /// Indexing by `getCallingPid()` is safe because FSKit assigns each
    /// caller a stable identity for the lifetime of the volume.
    private var controlRpcResponsesByPid: [UInt32: Data] = [:]

    /// Check if an item is the control pseudo-file.
    private func isControlFile(_ item: AgentHarborFsItem) -> Bool {
        return item.id == AgentHarborFsVolume.controlNodeId
    }

    /// Check if an item is the .agentharborfs pseudo-directory.
    private func isAgentHarborFsDir(_ item: AgentHarborFsItem) -> Bool {
        return item.id == AgentHarborFsVolume.agentharborfsDirNodeId
    }

    /// Read the af_fs_create handle ID from the bridge.
    /// The C bridge's agentharborfs_bridge_core_create() returns (void*)handle, so
    /// the handle IS the pointer value, not a pointee.
    /// This is the same value as fsHandle.
    private var coreHandleId: UInt64 {
        return fsHandle
    }

    /// Execute a control request: decode SSZ request from `data`, call FsCore,
    /// return SSZ response bytes.
    private func executeControlRequest(_ requestData: Data) -> Data {
        let handleId = coreHandleId
        AgentHarborFsVolume.debugLog("executeControlRequest: handleId=\(handleId), requestLen=\(requestData.count)")

        let maxResponseLen = 4096
        var responseBuffer = [UInt8](repeating: 0, count: maxResponseLen)
        var actualLen: Int = 0

        AgentHarborFsVolume.debugLog("executeControlRequest: about to call af_control_request")
        let result = requestData.withUnsafeBytes { reqPtr -> Int32 in
            guard let base = reqPtr.baseAddress?.assumingMemoryBound(to: UInt8.self) else {
                AgentHarborFsVolume.debugLog("executeControlRequest: base pointer is nil")
                return -1
            }
            AgentHarborFsVolume.debugLog("executeControlRequest: calling FFI with handleId=\(handleId), base=\(base), len=\(requestData.count)")
            let r = af_control_request(
                handleId,
                base,
                requestData.count,
                &responseBuffer,
                maxResponseLen,
                &actualLen
            )
            AgentHarborFsVolume.debugLog("executeControlRequest: FFI returned r=\(r), actualLen=\(actualLen)")
            return r
        }

        AgentHarborFsVolume.debugLog("executeControlRequest: result=\(result), actualLen=\(actualLen)")

        if result == 0 && actualLen > 0 {
            let responseData = Data(responseBuffer.prefix(actualLen))
            logger.info("Control response: \(actualLen) bytes, first bytes: \(responseData.prefix(16).map { String(format: "%02x", $0) }.joined(separator: " "))")
            return responseData
        } else {
            logger.error("af_control_request failed with result \(result), actualLen=\(actualLen)")
            return Data()
        }
    }

    fileprivate let resource: FSResource
    /// The block device resource, if the volume was loaded from one.
    /// Used by `FSVolumeKernelOffloadedIOOperations` to pack extents.
    fileprivate var blockDeviceResource: FSBlockDeviceResource?
    fileprivate let coreHandle: UnsafeMutableRawPointer?

    /// Generate unique item IDs using the shared generator
    private static func generateItemID() -> UInt64 {
        return AgentHarborFsItem.generateUniqueItemID()
    }

    private let logger = Logger(subsystem: "com.agentharbor.AgentHarborFS", category: "AgentHarborFsVolume")

    private let root: AgentHarborFsItem
    private var processCache: [CallerIdentityKey: UInt32] = [:] // caller identity -> registered PID
    private let processCacheLock = NSLock()
    /// The open-record flow: every open core handle of a regular file, one
    /// record per FSKit open with the caller identity that opened it, its
    /// registered PID and its modes, and the rules `openItem`, `closeItem`,
    /// `reclaimItem`, `read` and `write` follow (§ Open Records). It is the
    /// only store of open handles; `FSItem` holds none.
    private let openRecordFlow: OpenRecordFlow

    /// Item cache: FSKit requires the SAME FSItem object for the same file across
    /// lookups. Each kernel vnode maps 1:1 to an FSItem instance. Returning
    /// different objects for the same fileID causes the kernel to fail validation
    /// when dispatching removeItem and renameItem (with overwrite).
    private var itemCache: [UInt64: AgentHarborFsItem] = [:]
    private let itemCacheQueue = DispatchQueue(label: "com.agentharbor.AgentHarborFS.itemCache")

    private static let auditTokenClass: NSObject.Type? = NSClassFromString("FSAuditToken") as? NSObject.Type
    private static let selToken = NSSelectorFromString("token")
    private static let selPid = NSSelectorFromString("pid")
    private static let selPidVersion = NSSelectorFromString("pidversion")
    private static let selEuid = NSSelectorFromString("euid")
    private static let selEgid = NSSelectorFromString("egid")

    fileprivate var fsHandle: UInt64 {
        guard let ptr = coreHandle else { return 0 }
        return UInt64(UInt(bitPattern: ptr))
    }

    init(resource: FSResource, coreHandle: UnsafeMutableRawPointer?) {
        self.resource = resource
        self.blockDeviceResource = resource as? FSBlockDeviceResource
        self.coreHandle = coreHandle
        self.openRecordFlow = OpenRecordFlow(
            core: FFICoreHandles(fs: coreHandle.map { UInt64(UInt(bitPattern: $0)) } ?? 0)
        )

        // Create root item with fixed attributes
        self.root = AgentHarborFsItem.createRoot()

        // Each mount gets a unique volume UUID so multiple simultaneous
        // FSKit mounts (e.g. InMemory + BumpAllocator) don't collide.
        super.init(
            volumeID: FSVolume.Identifier(uuid: UUID()),
            volumeName: FSFileName(string: "AgentHarborFS")
        )

        // Pre-cache the root item so lookups return the same object
        itemCache[FSItem.Identifier.rootDirectory.rawValue] = self.root
    }

    deinit {
        if let handle = coreHandle {
            agentharborfs_bridge_core_destroy(handle)
        }
    }

    /// The identity in FSKit's thread-local audit token for the current call,
    /// or nil when the call carries no token or it cannot be read.
    /// Uses KVC (value(forKey:)) instead of perform() because the token properties
    /// return primitive types (Int32, UInt32), not objects. KVC auto-wraps them in NSNumber.
    private func resolveAuditTokenIdentity() -> CallerProcessIdentity? {
        guard
            let cls = AgentHarborFsVolume.auditTokenClass,
            let tokenUnmanaged = cls.perform(AgentHarborFsVolume.selToken),
            let token = tokenUnmanaged.takeUnretainedValue() as? NSObject,
            let pidValue = token.value(forKey: "pid") as? NSNumber,
            let pidVersionValue = token.value(forKey: "pidversion") as? NSNumber,
            let uidValue = token.value(forKey: "euid") as? NSNumber,
            let gidValue = token.value(forKey: "egid") as? NSNumber
        else {
            return nil
        }

        return CallerProcessIdentity(
            pid: pidValue.int32Value,
            pidVersion: pidVersionValue.uint32Value,
            uid: uidValue.uint32Value,
            gid: gidValue.uint32Value
        )
    }

    /// The extension process's own identity: what a call with no caller
    /// identity runs as when the core does not enforce permissions.
    private static let extensionIdentity = CallerProcessIdentity(
        pid: getpid(),
        pidVersion: 0,
        uid: getuid(),
        gid: getgid()
    )

    /// The PID the core registered for `identity`, registering it on first
    /// use; nil when the core refuses the registration.
    private func registeredPid(for identity: CallerProcessIdentity) -> UInt32? {
        let key = identity.key

        // Check cache under lock
        processCacheLock.lock()
        if let cached = processCache[key] {
            processCacheLock.unlock()
            return cached
        }
        processCacheLock.unlock()

        // Registration is idempotent — harmless if two threads race here
        var registeredPid: UInt32 = 0
        let result = af_register_process(
            fsHandle,
            UInt32(bitPattern: identity.pid),
            0,
            identity.uid,
            identity.gid,
            &registeredPid
        )

        if result != 0 {
            // A refusal is not cached, so the next call asks the core again.
            logger.error(
                "Failed to register PID \(identity.pid)@\(identity.pidVersion); result=\(result). The call has no caller identity (§ Caller Identity)."
            )
            return nil
        }

        logger.debug("Registered PID \(identity.pid)@\(identity.pidVersion) as \(registeredPid) uid=\(identity.uid) gid=\(identity.gid)")
        processCacheLock.lock()
        processCache[key] = registeredPid
        processCacheLock.unlock()
        return registeredPid
    }

    /// The caller resolution of the current FSKit call (§ Caller Identity):
    /// the audit token's identity, registered with the core; with no usable
    /// token, no caller when the core enforces permissions and the
    /// extension's own identity when it does not. The core's setting is
    /// asked through `af_fs_enforces_permissions` when it matters, never
    /// cached here.
    private func callerResolution() -> CallerResolution {
        let fs = fsHandle
        return CallerResolution(
            token: resolveAuditTokenIdentity(),
            extensionIdentity: AgentHarborFsVolume.extensionIdentity,
            coreEnforcesPermissions: {
                CallerResolution.coreEnforcesPermissions(queryAnswer: af_fs_enforces_permissions(fs))
            },
            register: { [self] identity in registeredPid(for: identity) }
        )
    }

    /// The registered PID of the current call's caller, for an
    /// identity-dependent core call. Throws `EPERM` when the call has no
    /// caller identity and the core enforces permissions, or when not even
    /// the extension's identity is registered: such a call never runs under
    /// a PID the core has not registered.
    fileprivate func getCallingPid() throws -> UInt32 {
        guard let caller = callerResolution().resolve() else {
            throw fs_errorForPOSIXError(POSIXError.EPERM.rawValue)
        }
        return caller.registeredPid
    }

    /// The key of `item`'s open records: the raw value of its file ID.
    private func openRecordKey(of item: AgentHarborFsItem) -> OpenRecordTable.ItemKey {
        item.attributes.fileID.rawValue
    }

    /// `item` as the open-record flow sees it: its key, which is also the
    /// core node a by-ID open names, and its path bytes.
    private func openRecordItem(of item: AgentHarborFsItem) -> OpenRecordItem {
        OpenRecordItem(key: openRecordKey(of: item), path: [UInt8](item.pathBytes))
    }

    /// Log the core's answer to closing each retired record's handle, which
    /// the flow closed under the registered PID that opened it. `operation`
    /// names the FSKit call for the log.
    private func logClosedRecords(_ closed: [ClosedRecord], operation: String) {
        for entry in closed {
            if let error = entry.closeError {
                logger.warning("\(operation, privacy: .public): failed to close handle \(entry.record.handle), error: \(error.code)")
            } else {
                logger.debug("\(operation, privacy: .public): closed handle \(entry.record.handle) under PID \(entry.record.registeredPid)")
            }
        }
    }

}

@available(macOS 15.4, *)
extension AgentHarborFsVolume: FSVolume.PathConfOperations {

    var maximumLinkCount: Int { 65_535 }

    var maximumNameLength: Int { 255 }

    var restrictsOwnershipChanges: Bool { false }

    var truncatesLongNames: Bool { false }

    var maximumXattrSize: Int { 65_536 }

    var maximumFileSize: UInt64 { UInt64.max }
}

@available(macOS 15.4, *)
extension AgentHarborFsVolume: FSVolume.Operations {

    var supportedVolumeCapabilities: FSVolume.SupportedCapabilities {
        logger.debug("supportedVolumeCapabilities")

        let capabilities = FSVolume.SupportedCapabilities()

        capabilities.supportsHardLinks = true

        // Symbolic links are fully supported by AgentHarborFS core
        capabilities.supportsSymbolicLinks = true

        // AgentHarborFS is currently an in-memory filesystem, so object IDs are not
        // persistent across filesystem restarts/mounts. This is appropriate for
        // the current use case of temporary, session-based filesystem views.
        capabilities.supportsPersistentObjectIDs = false

        // AgentHarborFS implements volume statistics reporting (total/free blocks, files, etc.)
        // so doesNotSupportVolumeSizes must be false (meaning it DOES support volume sizes)
        capabilities.doesNotSupportVolumeSizes = false

        // AgentHarborFS supports hidden files (files/directories starting with '.')
        capabilities.supportsHiddenFiles = true

        // AgentHarborFS uses 64-bit object IDs for filesystem items, providing
        // sufficient namespace for all practical use cases
        capabilities.supports64BitObjectIDs = true

        return capabilities
    }

    var volumeStatistics: FSStatFSResult {
        logger.debug("volumeStatistics")

        let result = FSStatFSResult(fileSystemTypeName: "AgentHarborFS")

        // Get actual statistics from AgentHarborFS core
        let fsId = coreHandle.map { UInt64(UInt(bitPattern: $0)) }

        guard let fsId = fsId else {
            logger.warning("volumeStatistics: no core handle available, using defaults")
            // Fallback to reasonable defaults
            result.blockSize = 4096
            result.ioSize = 4096
            result.totalBlocks = 1000000  // 4GB with 4K blocks
            result.availableBlocks = result.totalBlocks
            result.freeBlocks = result.totalBlocks
            result.totalFiles = 100000
            result.freeFiles = 100000
            return result
        }

        var statsBuffer = [UInt8](repeating: 0, count: 28) // 28 bytes for FsStats
        let statsResult = af_stats(fsId, &statsBuffer, statsBuffer.count)

        if statsResult == 0 {
            // Parse FsStats from buffer: branches(u32) + snapshots(u32) + open_handles(u32) + bytes_in_memory(u64) + bytes_spilled(u64)
            var branches: UInt32 = 0
            var snapshots: UInt32 = 0
            var openHandles: UInt32 = 0
            var bytesInMemory: UInt64 = 0
            var bytesSpilled: UInt64 = 0

            statsBuffer.withUnsafeBytes { bufferPtr in
                branches = bufferPtr.loadUnaligned(fromByteOffset: 0, as: UInt32.self)
                snapshots = bufferPtr.loadUnaligned(fromByteOffset: 4, as: UInt32.self)
                openHandles = bufferPtr.loadUnaligned(fromByteOffset: 8, as: UInt32.self)
                bytesInMemory = bufferPtr.loadUnaligned(fromByteOffset: 12, as: UInt64.self)
                bytesSpilled = bufferPtr.loadUnaligned(fromByteOffset: 20, as: UInt64.self)

                logger.debug("AgentHarborFS stats: branches=\(branches), snapshots=\(snapshots), open_handles=\(openHandles), memory=\(bytesInMemory), spilled=\(bytesSpilled)")
            }

            // Convert AgentHarborFS statistics to FSKit format
            result.blockSize = 4096
            result.ioSize = 4096

            // Capacity comes from the core, which is the component that
            // enforces it — the adapter must not invent its own number.
            //
            // This previously hardcoded 20 GiB "to match the BumpAllocator
            // capacity used for test filesystems". That constant was right for
            // exactly one mount configuration and silently wrong for every
            // other, and it hid a real defect: the core was enforcing a limit
            // unrelated to the mount, so the volume reported 20 GiB free while
            // refusing writes with ENOSPC. `df` cannot contradict the allocator
            // if both read the same value.
            //
            // `UInt64.max` means the core enforces no ceiling, and 0 means the
            // handle was rejected. Reporting either verbatim would make `df`
            // print a nonsensical volume size, so both fall back to a
            // large-but-plausible figure.
            let reported = af_capacity_bytes(fsId)
            let unlimitedDisplayCapacity: UInt64 = 64 * 1024 * 1024 * 1024
            let totalBytes = (reported == UInt64.max || reported == 0)
                ? unlimitedDisplayCapacity
                : reported
            let usedBytes = min(bytesInMemory + bytesSpilled, totalBytes)
            result.totalBlocks = totalBytes / 4096
            result.availableBlocks = (totalBytes - usedBytes) / 4096
            result.freeBlocks = result.availableBlocks

            // File count based on open handles and estimated capacity
            result.totalFiles = UInt64(max(10000, Int(openHandles) * 10))
            result.freeFiles = result.totalFiles - UInt64(min(Int(result.totalFiles), Int(openHandles)))
        } else {
            logger.warning("Failed to get AgentHarborFS stats, using conservative defaults: error \(statsResult)")
            // Conservative defaults: unknown sizes => report minimal non-zero units
            result.blockSize = 4096
            result.ioSize = 4096
            result.totalBlocks = 0
            result.availableBlocks = 0
            result.freeBlocks = 0
            result.totalFiles = 0
            result.freeFiles = 0
        }

        return result
    }

    func activate(options: FSTaskOptions) async throws -> FSItem {
        logger.debug("activate")
        return root
    }

    func deactivate(options: FSDeactivateOptions = []) async throws {
        logger.debug("deactivate")
    }

    func mount(options: FSTaskOptions) async throws {
        logger.debug("mount")
    }

    func unmount() async {
        logger.debug("unmount")
    }

    func synchronize(flags: FSSyncFlags) async throws {
        logger.debug("synchronize")
    }

    fileprivate func fetchAttributesFor(_ agentItem: AgentHarborFsItem) throws -> FSItem.Attributes {
        var buffer = [CChar](repeating: 0, count: 64)
        let callingPid = try getCallingPid()
        let ok = {
            return withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                af_getattr(fsHandle, callingPid, cPath, &buffer, buffer.count)
            } == 0
}()
        guard ok else { throw fs_errorForPOSIXError(POSIXError.EIO.rawValue) }

        let size = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 0, as: UInt64.self) }
        let fileTypeByte = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 8, as: UInt8.self) }
        let mode = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 9, as: UInt32.self) }
        let uid = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 13, as: UInt32.self) }
        let gid = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 17, as: UInt32.self) }
        let nlink = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 21, as: UInt32.self) }
        let atime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 25, as: Int64.self) }
        let mtime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 33, as: Int64.self) }
        let ctime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 41, as: Int64.self) }
        let birthtime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 49, as: Int64.self) }

        let attrs = FSItem.Attributes()
        switch fileTypeByte {
        case 0: attrs.type = .file
        case 1: attrs.type = .directory
        case 2: attrs.type = .symlink
        case 3: attrs.type = .fifo
        case 4: attrs.type = .charDevice
        case 5: attrs.type = .blockDevice
        case 6: attrs.type = .socket
        default: attrs.type = .file
        }
        attrs.linkCount = max(1, nlink)
        attrs.size = size
        attrs.allocSize = size
        attrs.mode = mode
        attrs.uid = uid
        attrs.gid = gid
        attrs.flags = 0 // No BSD file flags
        attrs.fileID = agentItem.attributes.fileID
        attrs.parentID = agentItem.attributes.parentID
        attrs.accessTime = timespec(tv_sec: Int(atime), tv_nsec: 0)
        attrs.modifyTime = timespec(tv_sec: Int(mtime), tv_nsec: 0)
        attrs.changeTime = timespec(tv_sec: Int(ctime), tv_nsec: 0)
        attrs.birthTime = timespec(tv_sec: Int(birthtime), tv_nsec: 0)
        // Debug: uncomment for attribute diagnosis
        // dbg("fetchAttrs: path=\(agentItem.path) nlink=\(nlink) type_valid=\(attrs.isValid(.type)) mode_valid=\(attrs.isValid(.mode)) linkCount_valid=\(attrs.isValid(.linkCount)) uid_valid=\(attrs.isValid(.uid)) fileID_valid=\(attrs.isValid(.fileID))")
        return attrs
    }

    func attributes(
        _ desiredAttributes: FSItem.GetAttributesRequest,
        of item: FSItem
    ) async throws -> FSItem.Attributes {
        guard let agentItem = item as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }
        // Debug: uncomment for attribute calls
        // dbg("attributes: path=\(agentItem.path)")

        // Synthetic items don't exist in the Rust VFS, so hardcode their attributes.
        if isControlFile(agentItem) || isAgentHarborFsDir(agentItem) {
            let attrs = FSItem.Attributes()
            attrs.type = isAgentHarborFsDir(agentItem) ? .directory : .file
            attrs.mode = isAgentHarborFsDir(agentItem) ? UInt32(S_IFDIR | 0o755) : UInt32(S_IFREG | 0o444)
            attrs.linkCount = isAgentHarborFsDir(agentItem) ? 2 : 1
            attrs.uid = 0
            attrs.gid = 0
            attrs.flags = 0
            attrs.size = 0
            attrs.allocSize = 0
            attrs.fileID = agentItem.attributes.fileID
            attrs.parentID = agentItem.attributes.parentID
            var ts = timespec()
            timespec_get(&ts, TIME_UTC)
            attrs.accessTime = ts
            attrs.modifyTime = ts
            attrs.changeTime = ts
            attrs.birthTime = ts
            return attrs
        }

        // For all real items (including root), fetch fresh attributes from the
        // Rust VFS via af_stat. This avoids stale data from FSKit's
        // invalidateAllProperties() clearing cached validity bits.
        return try fetchAttributesFor(agentItem)
    }

    func setAttributes(
        _ newAttributes: FSItem.SetAttributesRequest,
        on item: FSItem
    ) async throws -> FSItem.Attributes {
        guard let agentItem = item as? AgentHarborFsItem else { throw fs_errorForPOSIXError(POSIXError.EIO.rawValue) }
        let callingPid = try getCallingPid()

        // Handle size change (truncate) — this is how macOS translates ftruncate() on FSKit volumes
        if newAttributes.isValid(.size) {
            let newSize = newAttributes.size
            let rc = {
                withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                    af_truncate(fsHandle, callingPid, cPath, newSize)
                }
}()
            if rc != 0, let err = afResultToFSKitError(rc) { throw err }
        }

        if newAttributes.isValid(.mode) {
            let mode = newAttributes.mode
            let rc = {
                withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                    af_set_mode(fsHandle, callingPid, cPath, mode)
                }
}()
            if rc != 0, let err = afResultToFSKitError(rc) { throw err }
        }

        if newAttributes.isValid(.uid) || newAttributes.isValid(.gid) {
            let uid = newAttributes.uid
            let gid = newAttributes.gid
            let rc = {
                withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                    af_set_owner(fsHandle, callingPid, cPath, uid, gid)
                }
}()
            if rc != 0, let err = afResultToFSKitError(rc) { throw err }
        }

        let atime = Int64(newAttributes.accessTime.tv_sec)
        let mtime = Int64(newAttributes.modifyTime.tv_sec)
        let ctime = Int64(newAttributes.changeTime.tv_sec)
        let birthtime = Int64(newAttributes.birthTime.tv_sec)

        var needTimes = false
        if newAttributes.isValid(.accessTime) { needTimes = true }
        if newAttributes.isValid(.modifyTime) { needTimes = true }
        if newAttributes.isValid(.changeTime) { needTimes = true }
        if newAttributes.isValid(.birthTime) { needTimes = true }
        if needTimes {
            let rc = {
                withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                    af_set_times(fsHandle, callingPid, cPath, atime, mtime, ctime, birthtime)
                }
}()
            if rc != 0, let err = afResultToFSKitError(rc) { throw err }
        }

        // Return fresh attributes
        return try fetchAttributesFor(agentItem)
    }

    func lookupItem(
        named name: FSFileName,
        inDirectory directory: FSItem
    ) async throws -> (FSItem, FSFileName) {
        guard let dirItem = directory as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        // FSKit does not enforce maximumNameLength, so reject long names here.
        if name.data.count > 255 {
            throw fs_errorForPOSIXError(POSIXError.ENAMETOOLONG.rawValue)
        }

        let fullPathBytes = constructPathBytes(for: name, in: dirItem)

        // Intercept .agentharborfs directory and .agentharborfs/control pseudo-file
        // Use item cache for stable object identity
        if fullPathBytes == AgentHarborFsVolume.agentharborfsDir {
            let item: AgentHarborFsItem = itemCacheQueue.sync {
                if let cached = itemCache[AgentHarborFsVolume.agentharborfsDirNodeId] {
                    return cached
                }
                let newItem = AgentHarborFsItem(name: name, id: AgentHarborFsVolume.agentharborfsDirNodeId)
                itemCache[AgentHarborFsVolume.agentharborfsDirNodeId] = newItem
                return newItem
            }
            item.pathBytes = fullPathBytes
            item.path = String(decoding: fullPathBytes, as: UTF8.self)
            item.attributes.fileID = FSItem.Identifier(rawValue: AgentHarborFsVolume.agentharborfsDirNodeId) ?? .invalid
            item.attributes.parentID = dirItem.attributes.fileID
            item.attributes.type = .directory
            item.attributes.mode = UInt32(S_IFDIR | 0o755)
            item.attributes.size = 4096
            item.attributes.allocSize = 4096
            item.attributes.linkCount = 2
            item.attributes.uid = 0
            item.attributes.gid = 0
            let now = timespec(tv_sec: Int(time(nil)), tv_nsec: 0)
            item.attributes.accessTime = now
            item.attributes.modifyTime = now
            item.attributes.changeTime = now
            item.attributes.birthTime = now
            return (item, name)
        }
        if fullPathBytes == AgentHarborFsVolume.controlPath {
            let item: AgentHarborFsItem = itemCacheQueue.sync {
                if let cached = itemCache[AgentHarborFsVolume.controlNodeId] {
                    return cached
                }
                let newItem = AgentHarborFsItem(name: name, id: AgentHarborFsVolume.controlNodeId)
                itemCache[AgentHarborFsVolume.controlNodeId] = newItem
                return newItem
            }
            item.pathBytes = fullPathBytes
            item.path = String(decoding: fullPathBytes, as: UTF8.self)
            item.attributes.fileID = FSItem.Identifier(rawValue: AgentHarborFsVolume.controlNodeId) ?? .invalid
            item.attributes.parentID = FSItem.Identifier(rawValue: AgentHarborFsVolume.agentharborfsDirNodeId) ?? .invalid
            item.attributes.type = .file
            item.attributes.mode = UInt32(S_IFREG | 0o600)
            item.attributes.size = 0
            item.attributes.allocSize = 0
            item.attributes.linkCount = 1
            item.attributes.uid = 0
            item.attributes.gid = 0
            let now = timespec(tv_sec: Int(time(nil)), tv_nsec: 0)
            item.attributes.accessTime = now
            item.attributes.modifyTime = now
            item.attributes.changeTime = now
            item.attributes.birthTime = now
            return (item, name)
        }

        let callingPid = try getCallingPid()
        var nodeId: UInt64 = 0
        var parentId: UInt64 = 0
        let resolveResult = {
            withNullTerminatedCStr(fullPathBytes) { cPath in
                af_resolve_id(fsHandle, callingPid, cPath, &nodeId, &parentId)
            }
}()
        if resolveResult != 0 {
            let debugPath = String(decoding: fullPathBytes, as: UTF8.self)
            logger.debug("lookupItem: af_resolve_id failed for \(debugPath), error: \(resolveResult)")
        }

        var buffer = [CChar](repeating: 0, count: 64)
        let result = {
            withNullTerminatedCStr(fullPathBytes) { cPath in
                af_getattr(fsHandle, callingPid, cPath, &buffer, buffer.count)
            }
}()

        if result != 0 {
            // Debug: uncomment for lookup error tracing
            // let debugPath = String(decoding: fullPathBytes, as: UTF8.self)
            // dbg("lookupItem ENOENT/error: path=\(debugPath), error=\(result)")
            if let error = afResultToFSKitError(result) {
                throw error
            } else {
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
        }

        // Check item cache — FSKit requires the SAME FSItem object for the same
        // kernel vnode. Returning a different object for the same fileID causes
        // the kernel to skip dispatching removeItem and renameItem (with overwrite).
        let item: AgentHarborFsItem = itemCacheQueue.sync {
            if let cached = itemCache[nodeId] {
                return cached
            }
            let newItem = AgentHarborFsItem(name: name, id: nodeId)
            itemCache[nodeId] = newItem
            return newItem
        }

        // Update path and name to reflect the current lookup path (handles renames, hard links)
        item.name = name
        item.pathBytes = fullPathBytes
        item.path = String(decoding: fullPathBytes, as: UTF8.self)
        item.attributes.fileID = FSItem.Identifier(rawValue: nodeId) ?? .invalid
        if parentId != 0, let pid = FSItem.Identifier(rawValue: parentId) {
            item.attributes.parentID = pid
        }

        // Parse attributes from buffer (little-endian binary format from af_getattr):
        //   off 0:  size       u64
        //   off 8:  file_type  u8   (0=file, 1=dir, 2=symlink)
        //   off 9:  mode       u32  (POSIX mode)
        //   off 13: uid        u32
        //   off 17: gid        u32
        //   off 21: nlink      u32
        //   off 25: atime      i64  (seconds)
        //   off 33: mtime      i64
        //   off 41: ctime      i64
        //   off 49: birthtime  i64
        //   total: 57 bytes minimum
        if buffer.count >= 57 {
            let size = buffer.withUnsafeBytes { ptr in
                ptr.loadUnaligned(fromByteOffset: 0, as: UInt64.self)
            }
            let fileTypeByte = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 8, as: UInt8.self) }
            let mode = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 9, as: UInt32.self) }
            let uid = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 13, as: UInt32.self) }
            let gid = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 17, as: UInt32.self) }
            let nlink = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 21, as: UInt32.self) }
            let atime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 25, as: Int64.self) }
            let mtime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 33, as: Int64.self) }
            let ctime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 41, as: Int64.self) }
            let birthtime = buffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 49, as: Int64.self) }

            item.attributes.size = size
            item.attributes.allocSize = size
            item.attributes.mode = mode
            item.attributes.uid = uid
            item.attributes.gid = gid
            item.attributes.flags = 0 // No BSD file flags
            item.attributes.linkCount = max(1, nlink)
            item.attributes.accessTime = timespec(tv_sec: Int(atime), tv_nsec: 0)
            item.attributes.modifyTime = timespec(tv_sec: Int(mtime), tv_nsec: 0)
            item.attributes.changeTime = timespec(tv_sec: Int(ctime), tv_nsec: 0)
            item.attributes.birthTime = timespec(tv_sec: Int(birthtime), tv_nsec: 0)

            // Map file type byte to FSItem.ItemType
            switch fileTypeByte {
            case 0: item.attributes.type = .file
            case 1: item.attributes.type = .directory
            case 2: item.attributes.type = .symlink
            case 3: item.attributes.type = .fifo
            case 4: item.attributes.type = .charDevice
            case 5: item.attributes.type = .blockDevice
            case 6: item.attributes.type = .socket
            default: item.attributes.type = .file
            }
        } else {
            // Fallback if buffer is too small
            item.attributes.type = .file
            item.attributes.size = 0
            item.attributes.allocSize = 0
            item.attributes.linkCount = 1
        }

        // Set the parent ID to link it to the directory (only as fallback
        // if af_resolve_id didn't provide one, e.g. for synthetic paths).
        if parentId == 0 {
            item.attributes.parentID = dirItem.attributes.fileID
        }

        logger.debug("lookupItem: found item \(name.string ?? "unnamed")")
        return (item, name)
    }

    func reclaimItem(_ item: FSItem) async throws {
        guard let agentItem = item as? AgentHarborFsItem else {
            return
        }

        dbg("reclaimItem: path=\(agentItem.path) id=\(agentItem.id)")

        // Remove from item cache
        itemCacheQueue.sync {
            // Only remove if this is the same object (not a stale reference)
            if itemCache[agentItem.id] === agentItem {
                itemCache.removeValue(forKey: agentItem.id)
            }
        }

        // A reclaimed item has no opens left in the kernel: retire every
        // record it still has. A reclaim needs no caller identity.
        logClosedRecords(openRecordFlow.reclaim(openRecordKey(of: agentItem)), operation: "reclaimItem")

        agentItem.data = nil
    }

    func readSymbolicLink(
        _ item: FSItem
    ) async throws -> FSFileName {
        logger.debug("readSymbolicLink: \(item)")

        guard let agentItem = item as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        let callingPid = try getCallingPid()
        var buffer = [CChar](repeating: 0, count: 4096)
        let result = {
            withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                af_readlink(fsHandle, callingPid, cPath, &buffer, buffer.count)
            }
}()

        if result != 0 {
            if let error = afResultToFSKitError(result) {
                throw error
            } else {
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
        }

        // Safely decode C buffer as UTF-8 up to first NUL
        let targetPath: String = {
            let bytes = Data(bytes: buffer, count: strnlen(buffer, buffer.count))
            return String(decoding: bytes, as: UTF8.self)
        }()
        return FSFileName(string: targetPath)
    }

    func createItem(
        named name: FSFileName,
        type: FSItem.ItemType,
        inDirectory directory: FSItem,
        attributes newAttributes: FSItem.SetAttributesRequest
    ) async throws -> (FSItem, FSFileName) {
        // Debug: uncomment for create tracing
        // dbg("createItem ENTER: name=\(String(describing: name.string)) type=\(type)")

        guard let directory = directory as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        // FSKit does not enforce maximumNameLength, so reject long names here.
        if name.data.count > 255 {
            throw fs_errorForPOSIXError(POSIXError.ENAMETOOLONG.rawValue)
        }

        // Build the full path for the new item (includes branch prefix if inside /branches/<id>/)
        let pathBytes = constructPathBytes(for: name, in: directory)
        let fullPath = String(decoding: pathBytes, as: UTF8.self)
        let callingPid = try getCallingPid()
        let mode = UInt32(newAttributes.mode)

        if type == .directory {
            // Use path-based af_mkdir which is branch-aware via resolve_branch_path
            let result: Int32 = fullPath.withCString { cPath in
                af_mkdir(fsHandle, callingPid, cPath, mode)
            }
            if result != 0 {
                if let error = afResultToFSKitError(result) { throw error }
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
        } else if type == .fifo || type == .blockDevice || type == .charDevice || type == .socket {
            // Special nodes: use mknod with appropriate S_IF* type bits
            let mknodMode: UInt32
            switch type {
            case .fifo:        mknodMode = mode | 0o010000  // S_IFIFO
            case .charDevice:  mknodMode = mode | 0o020000  // S_IFCHR
            case .blockDevice: mknodMode = mode | 0o060000  // S_IFBLK
            case .socket:      mknodMode = mode | 0o140000  // S_IFSOCK
            default:           mknodMode = mode
            }
            let result: Int32 = fullPath.withCString { cPath in
                af_mknod(fsHandle, callingPid, cPath, mknodMode, 0)
            }
            if result != 0 {
                if let error = afResultToFSKitError(result) { throw error }
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
        } else {
            // Regular files: use af_open with create=true which is branch-aware
            var handle: UInt64 = 0
            let optionsJson = "{\"read\":true,\"write\":true,\"create\":true,\"truncate\":false}"
            let result: Int32 = fullPath.withCString { cPath in
                optionsJson.withCString { options_cstr in
                    af_open(fsHandle, callingPid, cPath, options_cstr, &handle)
                }
            }
            if result != 0 {
                if let error = afResultToFSKitError(result) { throw error }
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
            // Close the handle immediately — openItem will re-open when needed
            _ = af_close(fsHandle, callingPid, handle)
        }

        // Resolve the node ID for the newly created item.
        //
        // This MUST NOT be discarded. FSKit binds kernel vnode identity to the
        // `FSItem` object and to `attributes.fileID`; if identity is unavailable
        // we cannot hand the kernel a usable item. Swallowing the failure left
        // `createdNodeId` at 0, which produced an uncached item with
        // `fileID == .invalid` — and every such item aliases onto the single
        // `.invalid` key of the open-record table, so a read or write could
        // select a record belonging to a different file. We just created this
        // item, so the core must be able to resolve it; failing here means
        // genuine inconsistency, and reporting EIO is safer than publishing a
        // poisoned identity. A later `lookupItem` re-resolves the item cleanly.
        var createdNodeId: UInt64 = 0
        var _parentId: UInt64 = 0
        let createdResolveResult: Int32 = {
            withNullTerminatedCStr(pathBytes) { cPath in
                af_resolve_id(fsHandle, callingPid, cPath, &createdNodeId, &_parentId)
            }
}()
        if createdResolveResult != 0 || createdNodeId == 0 {
            logger.error(
                "createItem: af_resolve_id failed for \(fullPath) (result=\(createdResolveResult), nodeId=\(createdNodeId)); refusing to publish an item without a valid identity"
            )
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        // Build AgentHarborFsItem and cache it — FSKit requires object identity stability
        let item: AgentHarborFsItem = itemCacheQueue.sync {
            if createdNodeId != 0, let cached = itemCache[createdNodeId] {
                return cached
            }
            let newItem = AgentHarborFsItem(name: name, id: createdNodeId)
            if createdNodeId != 0 {
                itemCache[createdNodeId] = newItem
            }
            return newItem
        }
        item.name = name
        item.pathBytes = pathBytes
        item.path = fullPath
        mergeAttributes(item.attributes, request: newAttributes)
        item.attributes.parentID = directory.attributes.fileID
        item.attributes.fileID = FSItem.Identifier(rawValue: createdNodeId) ?? .invalid
        item.attributes.type = type
        return (item, name)
    }

    func createSymbolicLink(
        named name: FSFileName,
        inDirectory directory: FSItem,
        attributes newAttributes: FSItem.SetAttributesRequest,
        linkContents contents: FSFileName
    ) async throws -> (FSItem, FSFileName) {
        logger.debug("createSymbolicLink: \(name)")

        guard let directory = directory as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        let linkBytes = constructPathBytes(for: name, in: directory)
        let targetCString = contents.string ?? ""
        let callingPid = try getCallingPid()

        let result = {
            withNullTerminatedCStr(linkBytes) { link_cstr in
                targetCString.withCString { target_cstr in
                    af_symlink(fsHandle, callingPid, target_cstr, link_cstr)
                }
            }
}()

        if result != 0 {
            if let error = afResultToFSKitError(result) {
                throw error
            } else {
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
        }

        // Resolve node ID and cache the new symlink item.
        //
        // Same contract as `createItem`: identity is not optional, and a
        // swallowed failure aliases this item onto the open-record table's
        // `.invalid` key.
        var symlinkNodeId: UInt64 = 0
        var symlinkParentId: UInt64 = 0
        let symlinkResolveResult: Int32 = {
            withNullTerminatedCStr(linkBytes) { cPath in
                af_resolve_id(fsHandle, callingPid, cPath, &symlinkNodeId, &symlinkParentId)
            }
}()
        if symlinkResolveResult != 0 || symlinkNodeId == 0 {
            logger.error(
                "createSymbolicLink: af_resolve_id failed (result=\(symlinkResolveResult), nodeId=\(symlinkNodeId)); refusing to publish a symlink without a valid identity"
            )
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        let item: AgentHarborFsItem = itemCacheQueue.sync {
            if symlinkNodeId != 0, let cached = itemCache[symlinkNodeId] {
                return cached
            }
            let newItem = AgentHarborFsItem(name: name, id: symlinkNodeId)
            if symlinkNodeId != 0 {
                itemCache[symlinkNodeId] = newItem
            }
            return newItem
        }
        item.name = name
        item.pathBytes = linkBytes
        item.path = String(decoding: linkBytes, as: UTF8.self)
        mergeAttributes(item.attributes, request: newAttributes)
        item.attributes.parentID = directory.attributes.fileID
        item.attributes.fileID = FSItem.Identifier(rawValue: symlinkNodeId) ?? .invalid
        item.attributes.type = .symlink

        return (item, name)
    }

    func createLink(
        to item: FSItem,
        named name: FSFileName,
        inDirectory directory: FSItem
    ) async throws -> FSFileName {
        logger.debug("createLink: \(name)")

        guard let sourceItem = item as? AgentHarborFsItem,
              let destDir = directory as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        let oldPathBytes = sourceItem.pathBytes
        let newPathBytes = constructPathBytes(for: name, in: destDir)
        let callingPid = try getCallingPid()

        let result: Int32 = {
            withNullTerminatedCStr(oldPathBytes) { cOld in
                withNullTerminatedCStr(newPathBytes) { cNew in
                    af_link(fsHandle, callingPid, cOld, cNew)
                }
            }
}()

        if result != 0 {
            if let error = afResultToFSKitError(result) {
                throw error
            } else {
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
        }

        return name
    }

    /// Write a debug line to /tmp/agentharborfs-debug.txt (os_log is suppressed in FSKit extensions)
    private func dbg(_ msg: String) {
        let ts = String(format: "%.3f", Date().timeIntervalSince1970)
        let line = "\(ts): \(msg)\n"
        if let fh = FileHandle(forWritingAtPath: "/tmp/agentharborfs-debug.txt") {
            fh.seekToEndOfFile()
            fh.write(Data(line.utf8))
            fh.closeFile()
        } else {
            FileManager.default.createFile(atPath: "/tmp/agentharborfs-debug.txt", contents: Data(line.utf8))
        }
    }

    func removeItem(
        _ item: FSItem,
        named name: FSFileName,
        fromDirectory directory: FSItem
    ) async throws {
        guard let agentItem = item as? AgentHarborFsItem, let dirItem = directory as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        let itemBytes = constructPathBytes(for: name, in: dirItem)
        let debugPath = String(decoding: itemBytes, as: UTF8.self)
        dbg("removeItem: path=\(debugPath) type=\(agentItem.attributes.type)")

        let itemType = agentItem.attributes.type
        let pid = try getCallingPid()
        let result: Int32 = {
            withNullTerminatedCStr(itemBytes) { cPath in
                if itemType == .directory {
                    af_rmdir(fsHandle, pid, cPath)
                } else {
                    af_unlink(fsHandle, pid, cPath)
                }
            }
}()

        dbg("removeItem result=\(result) for path=\(debugPath)")

        if result != 0 {
            if let error = afResultToFSKitError(result) {
                throw error
            }
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        // Drop the adapter's cached view of the item we just removed.
        //
        // `itemCache` is adapter-owned state; the core has no way to invalidate
        // it. Nothing did: `itemDeactivationPolicy` opts into `deactivateItem`
        // for removed items but that callback only logs, and neither
        // `removeItem` nor `renameItem` touched the cache. A stale entry
        // then RESURRECTS a deleted file — `unlink()` returns 0 and the very next
        // `stat()` still succeeds, because the lookup is answered from cache
        // instead of reaching the core's whiteout. Overlay makes this worse: a
        // deleted lower-layer file must stay deleted via its whiteout, so a stale
        // cache silently undoes the delete.
        forgetCachedItem(agentItem)
    }

    /// Forget the item cache's entry for `item`, so the next lookup re-resolves
    /// it through the core rather than answering from a stale cache.
    ///
    /// The item's open records stay. A file removed while open stays open for
    /// the processes that hold it, as POSIX requires of an unlinked file: the
    /// core keeps the node while a handle to it is open, the holders' reads
    /// and writes keep running on their own records, their closes retire
    /// those records, and reclaiming the item retires any that are left.
    ///
    /// Safe to call for an item that was never cached.
    private func forgetCachedItem(_ item: AgentHarborFsItem) {
        let nodeId = item.id
        itemCacheQueue.sync {
            if itemCache[nodeId] === item {
                itemCache.removeValue(forKey: nodeId)
            }
        }
    }

    func renameItem(
        _ item: FSItem,
        inDirectory sourceDirectory: FSItem,
        named sourceName: FSFileName,
        to destinationName: FSFileName,
        inDirectory destinationDirectory: FSItem,
        overItem: FSItem?
    ) async throws -> FSFileName {
        guard let agentItem = item as? AgentHarborFsItem,
              let sourceDir = sourceDirectory as? AgentHarborFsItem,
              let destDir = destinationDirectory as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        let sourceBytes = constructPathBytes(for: sourceName, in: sourceDir)
        let destBytes = constructPathBytes(for: destinationName, in: destDir)
        let srcDebug = String(decoding: sourceBytes, as: UTF8.self)
        let dstDebug = String(decoding: destBytes, as: UTF8.self)
        let hasOverItem = overItem != nil
        dbg("renameItem: src=\(srcDebug) dst=\(dstDebug) overItem=\(hasOverItem)")

        // The VFS rename() handles overwrites atomically — no need to pre-remove
        // the destination. FSKit passes overItem when the destination exists.
        let callingPid = try getCallingPid()
        let result = {
            withNullTerminatedCStr(sourceBytes) { src_cstr in
                withNullTerminatedCStr(destBytes) { dst_cstr in
                    af_rename(fsHandle, callingPid, src_cstr, dst_cstr)
                }
            }
}()

        dbg("renameItem result=\(result) src=\(srcDebug) dst=\(dstDebug)")

        if result != 0 {
            if let error = afResultToFSKitError(result) {
                throw error
            } else {
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
        }

        // A rename ONTO an existing item destroys that item; drop the adapter's
        // cached view of it for the same reason `removeItem` does, or the next
        // lookup can answer from a cache entry for a file that no longer exists.
        if let clobbered = overItem as? AgentHarborFsItem, clobbered !== agentItem {
            forgetCachedItem(clobbered)
        }

        agentItem.name = destinationName
        agentItem.pathBytes = destBytes
        agentItem.path = String(decoding: destBytes, as: UTF8.self)
        agentItem.attributes.parentID = destDir.attributes.fileID

        return destinationName
    }

    func enumerateDirectory(
        _ directory: FSItem,
        startingAt cookie: FSDirectoryCookie,
        verifier: FSDirectoryVerifier,
        attributes: FSItem.GetAttributesRequest?,
        packer: FSDirectoryEntryPacker
    ) async throws -> FSDirectoryVerifier {
        guard let directory = directory as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        // Synthetic .agentharborfs directory: contains only "control"
        if isAgentHarborFsDir(directory) {
            if cookie.rawValue == 0 {
                _ = packer.packEntry(
                    name: FSFileName(string: "."),
                    itemType: .directory,
                    itemID: FSItem.Identifier(rawValue: AgentHarborFsVolume.agentharborfsDirNodeId) ?? .invalid,
                    nextCookie: FSDirectoryCookie(1),
                    attributes: nil
                )
            }
            if cookie.rawValue <= 1 {
                _ = packer.packEntry(
                    name: FSFileName(string: ".."),
                    itemType: .directory,
                    itemID: directory.attributes.parentID,
                    nextCookie: FSDirectoryCookie(2),
                    attributes: nil
                )
            }
            if cookie.rawValue <= 2 {
                _ = packer.packEntry(
                    name: FSFileName(string: "control"),
                    itemType: .file,
                    itemID: FSItem.Identifier(rawValue: AgentHarborFsVolume.controlNodeId) ?? .invalid,
                    nextCookie: FSDirectoryCookie(3),
                    attributes: nil
                )
            }
            return FSDirectoryVerifier(rawValue: 1)
        }

        let dirBytes = directory.pathBytes
        let callingPid = try getCallingPid()
        var buffer = [UInt8](repeating: 0, count: 16_384)
        var outLen: size_t = 0
        let result: Int32 = buffer.withUnsafeMutableBytes { bufPtr in
            let byteCount = bufPtr.count
            return {
                withNullTerminatedCStr(dirBytes) { cDir in
                    af_readdir(
                        fsHandle,
                        callingPid,
                        cDir,
                        bufPtr.bindMemory(to: CChar.self).baseAddress,
                        byteCount,
                        &outLen
                    )
                }
}()
        }

        if result != 0 {
            if let error = afResultToFSKitError(result) {
                throw error
            }
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        var entries: [FSFileName] = []
        let total = Int(outLen)
        var offset = 0
        while offset < total {
            var end = offset
            while end < total && buffer[end] != 0 { end += 1 }
            if end > offset {
                let dataSlice = Data(buffer[offset..<end])
                entries.append(FSFileName(data: dataSlice))
            }
            offset = end + 1
        }

        let debugDir = String(decoding: dirBytes, as: UTF8.self)
        logger.debug("enumerateDirectory: found \(entries.count) entries in \(debugDir)")

        var nextCookieValue = cookie.rawValue

        if cookie.rawValue == 0 {
            _ = packer.packEntry(
                name: FSFileName(string: "."),
                itemType: .directory,
                itemID: directory.attributes.fileID,
                nextCookie: FSDirectoryCookie(1),
                attributes: attributes != nil ? directory.attributes : nil
            )
            nextCookieValue = 1
        }

        if cookie.rawValue <= 1 {
            _ = packer.packEntry(
                name: FSFileName(string: ".."),
                itemType: .directory,
                itemID: directory.attributes.parentID,
                nextCookie: FSDirectoryCookie(2),
                attributes: nil
            )
            nextCookieValue = max(nextCookieValue, 2)
        }

        let startIndex = max(0, Int(cookie.rawValue) - 2)
        if startIndex < entries.count {
            for i in startIndex..<entries.count {
                let entryName = entries[i]
                let entryData = entryName.data
                if entryData == Data([0x2e]) || entryData == Data([0x2e, 0x2e]) {
                    continue
                }

                nextCookieValue += 1

                let entryPathBytes = constructPathBytes(for: entryName, in: directory)
                var statBuffer = [UInt8](repeating: 0, count: 64)
                let statResult: Int32 = statBuffer.withUnsafeMutableBytes { statPtr in
                    let statCount = statPtr.count
                    return {
                        withNullTerminatedCStr(entryPathBytes) { cPath in
                            af_getattr(
                                fsHandle,
                                callingPid,
                                cPath,
                                statPtr.bindMemory(to: CChar.self).baseAddress,
                                statCount
                            )
                        }
}()
                }

                var entryType: FSItem.ItemType = .file
                if statResult == 0 && statBuffer.count >= 53 {
                    let fileTypeByte = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 8, as: UInt8.self) }
                    switch fileTypeByte {
                    case 1: entryType = .directory
                    case 2: entryType = .symlink
                    default: entryType = .file
                    }
                }

                var entryAttributes: FSItem.Attributes? = nil
                if attributes != nil && statResult == 0 && statBuffer.count >= 53 {
                    let attrs = FSItem.Attributes()
                    let size = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 0, as: UInt64.self) }
                    let mode = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 9, as: UInt32.self) }
                    let uid = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 13, as: UInt32.self) }
                    let gid = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 17, as: UInt32.self) }
                    let atime = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 21, as: Int64.self) }
                    let mtime = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 29, as: Int64.self) }
                    let ctime = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 37, as: Int64.self) }
                    let birthtime = statBuffer.withUnsafeBytes { $0.loadUnaligned(fromByteOffset: 45, as: Int64.self) }
                    attrs.type = entryType
                    attrs.size = size
                    attrs.allocSize = size
                    attrs.mode = mode
                    attrs.uid = uid
                    attrs.gid = gid
                    attrs.linkCount = (entryType == .directory) ? 2 : 1
                    attrs.parentID = directory.attributes.fileID
                    attrs.accessTime = timespec(tv_sec: Int(atime), tv_nsec: 0)
                    attrs.modifyTime = timespec(tv_sec: Int(mtime), tv_nsec: 0)
                    attrs.changeTime = timespec(tv_sec: Int(ctime), tv_nsec: 0)
                    attrs.birthTime = timespec(tv_sec: Int(birthtime), tv_nsec: 0)
                    entryAttributes = attrs
                }

                // Identity for the entry.
                var nodeId: UInt64 = 0
                var parentId: UInt64 = 0
                let resolveRes: Int32 = {
                    withNullTerminatedCStr(entryPathBytes) { cPath in
                        af_resolve_id(fsHandle, callingPid, cPath, &nodeId, &parentId)
                    }
}()
                if resolveRes != 0 || nodeId == 0 {
                    // Do NOT pack the entry with `.invalid`. Every entry that did
                    // so shared one identity, so the kernel bound them to one
                    // vnode and the open records under `.invalid` could serve a
                    // handle for a different file — silently wrong content,
                    // which is worse than an omission. The entry came from the
                    // core's own enumeration and `af_getattr` above already
                    // answered for it, so a failure here is a genuine internal
                    // inconsistency: log it loudly and skip rather than publish
                    // a poisoned identity.
                    let debugPath = String(decoding: entryPathBytes, as: UTF8.self)
                    logger.error(
                        "enumerateDirectory: af_resolve_id failed for \(debugPath) (result=\(resolveRes), nodeId=\(nodeId)); skipping entry rather than packing an invalid identity"
                    )
                    continue
                }
                // Update parentID if af_resolve_id returned one (for synthetic paths)
                if parentId != 0, let pid = FSItem.Identifier(rawValue: parentId) {
                    entryAttributes?.parentID = pid
                }

                let packResult = packer.packEntry(
                    name: entryName,
                    itemType: entryType,
                    itemID: FSItem.Identifier(rawValue: nodeId) ?? .invalid,
                    nextCookie: FSDirectoryCookie(nextCookieValue),
                    attributes: entryAttributes
                )

                if !packResult {
                    break
                }
            }
        }

        var hasher = Hasher()
        hasher.combine(dirBytes)
        hasher.combine(entries.count)
        let verifierValue = hasher.finalize()
        return FSDirectoryVerifier(UInt64(bitPattern: Int64(verifierValue)))
    }

    private func mergeAttributes(_ existing: FSItem.Attributes, request: FSItem.SetAttributesRequest) {
        if request.isValid(FSItem.Attribute.uid) {
            existing.uid = request.uid
        }

        if request.isValid(FSItem.Attribute.gid) {
            existing.gid = request.gid
        }

        if request.isValid(FSItem.Attribute.type) {
            existing.type = request.type
        }

        if request.isValid(FSItem.Attribute.mode) {
            existing.mode = request.mode
        }

        if request.isValid(FSItem.Attribute.linkCount) {
            existing.linkCount = request.linkCount
        }

        if request.isValid(FSItem.Attribute.flags) {
            existing.flags = request.flags
        }

        if request.isValid(FSItem.Attribute.size) {
            existing.size = request.size
        }

        if request.isValid(FSItem.Attribute.allocSize) {
            existing.allocSize = request.allocSize
        }

        if request.isValid(FSItem.Attribute.fileID) {
            existing.fileID = request.fileID
        }

        if request.isValid(FSItem.Attribute.parentID) {
            existing.parentID = request.parentID
        }

        if request.isValid(FSItem.Attribute.accessTime) {
            let ts = timespec(tv_sec: Int(request.accessTime.tv_sec), tv_nsec: Int(request.accessTime.tv_nsec))
            existing.accessTime = ts
        }

        if request.isValid(FSItem.Attribute.changeTime) {
            let ts = timespec(tv_sec: Int(request.changeTime.tv_sec), tv_nsec: Int(request.changeTime.tv_nsec))
            existing.changeTime = ts
        }

        if request.isValid(FSItem.Attribute.modifyTime) {
            let ts = timespec(tv_sec: Int(request.modifyTime.tv_sec), tv_nsec: Int(request.modifyTime.tv_nsec))
            existing.modifyTime = ts
        }

        if request.isValid(FSItem.Attribute.addedTime) {
            let ts = timespec(tv_sec: Int(request.addedTime.tv_sec), tv_nsec: Int(request.addedTime.tv_nsec))
            existing.addedTime = ts
        }

        if request.isValid(FSItem.Attribute.birthTime) {
            let ts = timespec(tv_sec: Int(request.birthTime.tv_sec), tv_nsec: Int(request.birthTime.tv_nsec))
            existing.birthTime = ts
        }

        if request.isValid(FSItem.Attribute.backupTime) {
            let ts = timespec(tv_sec: Int(request.backupTime.tv_sec), tv_nsec: Int(request.backupTime.tv_nsec))
            existing.backupTime = ts
        }
    }
}

@available(macOS 15.4, *)
extension AgentHarborFsVolume: FSVolume.OpenCloseOperations {

    func openItem(_ item: FSItem, modes: FSVolume.OpenModes) async throws {
        guard let agentItem = item as? AgentHarborFsItem else {
            logger.debug("open: unknown item type")
            return
        }

        logger.debug("open: \(String(describing: agentItem.name.string ?? "unknown")), modes: \(String(describing: modes)))")

        // Control file: no FsCore handle needed; just clear pending response
        if isControlFile(agentItem) {
            agentItem.data = nil
            logger.debug("open: control file opened")
            return
        }

        // Only open handles for regular files
        guard agentItem.attributes.type == .file else {
            return
        }

        // One open, one record (§ Open Records): the flow resolves the caller
        // once, opens the core handle under its registered PID with exactly
        // the requested modes, and records all three. A call with no caller
        // identity while the core enforces permissions fails with EPERM and
        // records nothing. `FSVolume.OpenModes` and `OpenRecordModes` share
        // FSKit's raw values (read 1, write 2).
        let requested = OpenRecordModes(rawValue: modes.rawValue)
        let record: OpenRecord
        do {
            record = try openRecordFlow.open(openRecordItem(of: agentItem), modes: requested, caller: callerResolution())
        } catch {
            logger.error("open: failed to open handle for id=\(agentItem.attributes.fileID.rawValue), error: \(String(describing: error))")
            throw fskitError(for: error)
        }
        logger.debug("open: opened handle \(record.handle) for id=\(self.openRecordKey(of: agentItem)) with PID \(record.registeredPid)")
    }

    func closeItem(_ item: FSItem, modes: FSVolume.OpenModes) async throws {
        guard let agentItem = item as? AgentHarborFsItem else {
            logger.debug("close: unknown item type")
            return
        }

        logger.debug("close: \(String(describing: agentItem.name.string ?? "unknown")), modes: \(String(describing: modes)))")

        // Control file: clear pending response
        if isControlFile(agentItem) {
            agentItem.data = nil
            logger.debug("close: control file closed")
            return
        }

        // Only close handles for regular files
        guard agentItem.attributes.type == .file else {
            return
        }

        // `modes` is the union of the modes the item KEEPS open after this
        // close, not the modes being closed (FSKit SDK header `FSVolume.h`,
        // `closeItem:keepingModes:`); keeping no mode is the item's final
        // close. The flow picks the record this close ends from the kept
        // modes and the closing caller (§ Open Records), and closes each
        // retired handle under the PID that opened it. A close never fails
        // for want of a caller identity: with none, the kept modes alone
        // decide.
        let kept = OpenRecordModes(rawValue: modes.rawValue)
        let key = openRecordKey(of: agentItem)
        let closed = openRecordFlow.close(key, keeping: kept, caller: callerResolution())
        if closed.isEmpty {
            logger.debug("close: no open record for id=\(key)")
        }
        // A failed core close is logged, not thrown: the kernel has closed the
        // file either way.
        logClosedRecords(closed, operation: "close")
    }
}

@available(macOS 15.4, *)
extension AgentHarborFsVolume: FSVolume.ReadWriteOperations {

    // Async/throws version
    func read(from item: FSItem, at offset: off_t, length: Int, into buffer: FSMutableFileDataBuffer) async throws -> Int {
        guard let agentItem = item as? AgentHarborFsItem else {
            logger.debug("Read operation: unknown item type, offset: \(offset), length: \(length)")
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        // Control file read: return the pending response from the last write.
        // Protocol: client writes SSZ request → response stored → client reads response.
        if isControlFile(agentItem) {
            logger.info("Control file READ called: offset=\(offset), length=\(length), has_data=\(agentItem.data != nil), data_count=\(agentItem.data?.count ?? 0)")
            // Use the item's stored response data
            guard let responseData = agentItem.data, !responseData.isEmpty else {
                logger.info("Control file read: no pending response, returning 0")
                return 0
            }
            let startOffset = Int(offset)
            if startOffset >= responseData.count {
                logger.info("Control file read: offset \(startOffset) >= data count \(responseData.count), returning 0")
                return 0
            }
            let available = responseData.count - startOffset
            let toRead = min(available, length)
            let slice = responseData[startOffset..<(startOffset + toRead)]
            logger.info("Control file read: returning \(toRead) bytes from offset \(startOffset)")
            _ = slice.withUnsafeBytes { srcPtr in
                buffer.withUnsafeMutableBytes { dstPtr in
                    memcpy(dstPtr.baseAddress, srcPtr.baseAddress, toRead)
                }
            }
            return toRead
        }

        logger.debug("Read operation: \(agentItem.name), offset: \(offset), length: \(length)")

        // The caller's own record opened for reading, else a transient handle
        // the flow opens under the caller's PID and closes on every exit
        // path; EPERM for a call with no caller identity while the core
        // enforces permissions (§ Open Records, § Caller Identity).
        do {
            return try openRecordFlow.withHandle(
                for: openRecordItem(of: agentItem),
                needing: .neededForRead,
                caller: callerResolution()
            ) { io in
                var bytesRead: UInt32 = 0
                var readData = Data(count: length)
                let result = readData.withUnsafeMutableBytes { bufferPtr in
                    af_read(fsHandle, io.pid, io.handle, UInt64(offset), bufferPtr.baseAddress, UInt32(length), &bytesRead)
                }
                if result != 0 {
                    throw CoreError(code: result)
                }

                // Copy data to the FSKit buffer using the correct method
                let actualBytesRead = Int(bytesRead)
                if actualBytesRead > 0 {
                    let dataToCopy = readData.prefix(actualBytesRead)
                    _ = dataToCopy.withUnsafeBytes { srcPtr in
                        buffer.withUnsafeMutableBytes { dstPtr in
                            memcpy(dstPtr.baseAddress, srcPtr.baseAddress, actualBytesRead)
                        }
                    }
                }
                return actualBytesRead
            }
        } catch {
            throw fskitError(for: error)
        }
    }

    // Async/throws version for write
    func write(contents data: Data, to item: FSItem, at offset: off_t) async throws -> Int {
        guard let agentItem = item as? AgentHarborFsItem else {
            logger.debug("Write operation: unknown item type, offset: \(offset), length: \(data.count)")
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        // Control file write: decode SSZ request, execute via FsCore, store response.
        // The written data is a framed SSZ request: [4-byte LE length][SSZ payload].
        // The response is stored with the same framing for the subsequent read.
        if isControlFile(agentItem) {
            logger.info("Control file write: \(data.count) bytes, first 16: \(data.prefix(16).map { String(format: "%02x", $0) }.joined(separator: " "))")
            if data.count < 4 {
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            // Parse 4-byte LE length prefix
            let payloadLen = data.withUnsafeBytes { ptr -> UInt32 in
                ptr.loadUnaligned(fromByteOffset: 0, as: UInt32.self)
            }
            let expectedTotal = 4 + Int(payloadLen)
            logger.info("Control file write: payloadLen=\(payloadLen), expectedTotal=\(expectedTotal), data.count=\(data.count)")
            if data.count < expectedTotal {
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            let payload = data.subdata(in: 4..<expectedTotal)
            let responsePayload = executeControlRequest(payload)
            // Frame the response with 4-byte LE length prefix
            var framedResponse = Data(count: 4)
            var respLen = UInt32(responsePayload.count)
            framedResponse.replaceSubrange(0..<4, with: Data(bytes: &respLen, count: 4))
            framedResponse.append(responsePayload)
            // Store for subsequent read
            agentItem.data = framedResponse
            // Update the item's attributes.size so FSKit knows the file size changed
            agentItem.attributes.size = UInt64(framedResponse.count)
            logger.info("Control file write: stored \(framedResponse.count) byte framed response, first 16: \(framedResponse.prefix(16).map { String(format: "%02x", $0) }.joined(separator: " "))")
            return data.count
        }

        logger.debug("Write operation: \(agentItem.name), offset: \(offset), length: \(data.count)")

        // As for read, on a record or transient handle opened for writing.
        let written: Int
        do {
            written = try openRecordFlow.withHandle(
                for: openRecordItem(of: agentItem),
                needing: .neededForWrite,
                caller: callerResolution()
            ) { io in
                var bytesWritten: UInt32 = 0
                let result = data.withUnsafeBytes { bufferPtr in
                    af_write(fsHandle, io.pid, io.handle, UInt64(offset), bufferPtr.baseAddress, UInt32(data.count), &bytesWritten)
                }
                if result != 0 {
                    throw CoreError(code: result)
                }
                return Int(bytesWritten)
            }
        } catch {
            throw fskitError(for: error)
        }
        // Refresh attributes after write so FSKit sees updated size/times promptly
        do {
            let _ = try fetchAttributesFor(agentItem)
        } catch {
            // ignore best-effort refresh errors
        }
        return written
    }
}

@available(macOS 15.4, *)
extension AgentHarborFsVolume: FSVolume.XattrOperations {

    func xattr(named name: FSFileName, of item: FSItem) async throws -> Data {
        logger.debug("xattr: \(item)")

        guard let agentItem = item as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
        }

        // Control RPC: the xattr "user.afs.rpc" on ANY item acts as the RPC channel.
        // We use the root directory (mount point) as the RPC target to avoid
        // path resolution issues with synthetic items.
        if name.string == AgentHarborFsVolume.controlRpcXattr {
            // Peek at the per-PID response without consuming it. The Rust
            // client calls `getxattr` twice — once with a null buffer to
            // probe the size, then once with a real buffer to read the
            // bytes — and both calls must observe the same response.
            // Concurrent clients are isolated by PID; a subsequent
            // `setxattr` from the same caller overwrites the slot.
            let pid = try getCallingPid()
            guard let response = controlQueue.sync(execute: { controlRpcResponsesByPid[pid] }) else {
                throw fs_errorForPOSIXError(POSIXError.ENOATTR.rawValue)
            }
            return response
        }

        var nameBytes = [UInt8](name.data)
        nameBytes.append(0)
        let callingPid = try getCallingPid()

        var capacity = 4096
        while true {
            var buffer = [UInt8](repeating: 0, count: capacity)
            var outLen: size_t = 0
            let rc: Int32 = buffer.withUnsafeMutableBytes { bufPtr in
                let byteCount = bufPtr.count
                return {
                    withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                        nameBytes.withUnsafeBytes { namePtr in
                            af_xattr_get(
                                fsHandle,
                                callingPid,
                                cPath,
                                namePtr.bindMemory(to: CChar.self).baseAddress,
                                bufPtr.baseAddress,
                                byteCount,
                                &outLen
                            )
                        }
                    }
}()
            }

            if rc == Int32(POSIXError.ERANGE.rawValue) {
                capacity = max(capacity * 2, Int(outLen))
                continue
            }

            if rc != 0, let err = afResultToFSKitError(rc) { throw err }
            return Data(buffer.prefix(Int(outLen)))
        }
    }

    /// Write diagnostic line to a temp file for debugging.
    private static func debugLog(_ msg: String) {
        let path = "/tmp/agentharborfs-xattr-debug.log"
        let line = "\(Date()): \(msg)\n"
        if let fh = FileHandle(forWritingAtPath: path) {
            fh.seekToEndOfFile()
            fh.write(line.data(using: .utf8) ?? Data())
            fh.closeFile()
        } else {
            FileManager.default.createFile(atPath: path, contents: line.data(using: .utf8))
        }
    }

    func setXattr(named name: FSFileName, to value: Data?, on item: FSItem, policy: FSVolume.SetXattrPolicy) async throws {
        AgentHarborFsVolume.debugLog("setXattr called: name=\(name.string ?? "nil"), nameBytes=\(name.data.map { String(format: "%02x", $0) }.joined(separator: " ")), valueLen=\(value?.count ?? -1)")
        guard let agentItem = item as? AgentHarborFsItem else {
            AgentHarborFsVolume.debugLog("setXattr: cast to AgentHarborFsItem FAILED")
            throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
        }

        let nameStr = name.string
        let isControlRpc = nameStr == AgentHarborFsVolume.controlRpcXattr
        AgentHarborFsVolume.debugLog("setXattr: nameStr=\(nameStr ?? "nil"), isControlRpc=\(isControlRpc), itemPath=\(agentItem.path), itemId=\(agentItem.id)")
        if isControlRpc {
            guard let data = value, data.count >= 4 else {
                AgentHarborFsVolume.debugLog("setXattr RPC: EINVAL (no data or too short)")
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            // Parse 4-byte LE length prefix
            let payloadLen = data.withUnsafeBytes { ptr -> UInt32 in
                ptr.loadUnaligned(fromByteOffset: 0, as: UInt32.self)
            }
            let expectedTotal = 4 + Int(payloadLen)
            AgentHarborFsVolume.debugLog("setXattr RPC: payloadLen=\(payloadLen), expectedTotal=\(expectedTotal), dataCount=\(data.count)")
            if data.count < expectedTotal {
                AgentHarborFsVolume.debugLog("setXattr RPC: EINVAL (data too short for payload)")
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            let payload = data.subdata(in: 4..<expectedTotal)
            AgentHarborFsVolume.debugLog("setXattr RPC: v2 inlined, payload \(payload.count) bytes")
            // The response is stored under the caller's registered PID, so the
            // caller is resolved before the request runs: a call refused for
            // want of a caller identity (EPERM) runs no control operation.
            let callingPid = try getCallingPid()
            // Inline the FFI call directly to isolate crash point
            let handleId = coreHandleId
            AgentHarborFsVolume.debugLog("setXattr RPC: handleId=\(handleId)")
            let maxResponseLen = 4096
            var responseBuffer = [UInt8](repeating: 0, count: maxResponseLen)
            var actualLen: Int = 0
            AgentHarborFsVolume.debugLog("setXattr RPC: calling af_control_request")
            let ffiResult = payload.withUnsafeBytes { reqPtr -> Int32 in
                guard let base = reqPtr.baseAddress?.assumingMemoryBound(to: UInt8.self) else {
                    return -1
                }
                return af_control_request(handleId, base, payload.count, &responseBuffer, maxResponseLen, &actualLen)
            }
            AgentHarborFsVolume.debugLog("setXattr RPC: FFI returned \(ffiResult), actualLen=\(actualLen)")
            if ffiResult != 0 {
                // Reporting success here made `setxattr(2)` return 0 for a control
                // operation that FAILED, and stashed a zero-length framed response.
                // The client (FSKitControlClient::send_request) then could not
                // distinguish "the RPC failed" from "the RPC legitimately returned
                // nothing" — it surfaced later as an opaque response-decode error.
                // The client DOES map a setxattr errno to a clean provider error,
                // so failing here is both correct and more useful.
                logger.error("setXattr control RPC failed: af_control_request returned \(ffiResult)")
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
            let responsePayload: Data =
                actualLen > 0 ? Data(responseBuffer.prefix(actualLen)) : Data()
            AgentHarborFsVolume.debugLog("setXattr RPC: got response \(responsePayload.count) bytes")
            // Frame the response with 4-byte LE length prefix
            var framedResponse = Data(count: 4)
            var respLen = UInt32(responsePayload.count)
            framedResponse.replaceSubrange(0..<4, with: Data(bytes: &respLen, count: 4))
            framedResponse.append(responsePayload)
            // Per-PID storage: a concurrent client must not observe this
            // response when it issues its own `getxattr`.
            controlQueue.sync { controlRpcResponsesByPid[callingPid] = framedResponse }
            AgentHarborFsVolume.debugLog("setXattr RPC: stored \(framedResponse.count) byte response for pid=\(callingPid), returning success")
            return
        }
        // Handle overlay root configuration: user.afs.overlay
        if nameStr == AgentHarborFsVolume.overlayXattr {
            guard let data = value else {
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            let pathStr = String(decoding: data, as: UTF8.self)
            AgentHarborFsVolume.debugLog("setXattr overlay: path=\(pathStr)")
            let handleId = coreHandleId
            let rc = pathStr.withCString { cPath in
                af_set_overlay_root(handleId, cPath)
            }
            AgentHarborFsVolume.debugLog("setXattr overlay: result=\(rc)")
            if rc != 0 {
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
            return
        }
        // Handle backstore configuration: user.afs.backstore
        //
        // Two modes:
        //   {"device_path":"...", "block_size":4096}  — open existing device/file
        //   {"capacity":2147483648, "block_size":4096}  — create temp file (sandbox-safe)
        //   {"capacity":2147483648, "block_size":4096, "backing_dir":"..."}  — create in explicit directory
        if nameStr == AgentHarborFsVolume.backstoreXattr {
            guard let data = value else {
                AgentHarborFsVolume.debugLog("setXattr backstore: EINVAL (no data)")
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            let jsonStr = String(decoding: data, as: UTF8.self)
            AgentHarborFsVolume.debugLog("setXattr backstore: json=\(jsonStr), dataLen=\(data.count)")
            guard let jsonData = jsonStr.data(using: .utf8),
                  let json = try? JSONSerialization.jsonObject(with: jsonData) as? [String: Any] else {
                AgentHarborFsVolume.debugLog("setXattr backstore: EINVAL (JSON parse failed)")
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            AgentHarborFsVolume.debugLog("setXattr backstore: parsed keys=\(json.keys.sorted()), values=\(json)")
            // NSNumber from JSON may not cast directly to UInt64; use NSNumber intermediary
            let blockSize: UInt64
            if let bs = json["block_size"] as? NSNumber {
                blockSize = bs.uint64Value
            } else {
                blockSize = 4096
            }
            let handleId = coreHandleId
            AgentHarborFsVolume.debugLog("setXattr backstore: handleId=\(handleId), blockSize=\(blockSize)")
            let rc: Int32
            if let devicePath = json["device_path"] as? String {
                // Mode 1: open existing device/file by path
                AgentHarborFsVolume.debugLog("setXattr backstore: mode=device_path, path=\(devicePath)")
                rc = devicePath.withCString { cPath in
                    af_set_backstore(handleId, cPath, blockSize)
                }
            } else if let capacityNum = json["capacity"] as? NSNumber {
                // Mode 2: create a temp-file-backed bump allocator.
                let capacity = capacityNum.uint64Value
                if let backingDir = json["backing_dir"] as? String, !backingDir.isEmpty {
                    AgentHarborFsVolume.debugLog("setXattr backstore: mode=capacity, capacity=\(capacity), backingDir=\(backingDir)")
                    rc = backingDir.withCString { cBackingDir in
                        af_set_backstore_create_in_dir(handleId, capacity, blockSize, cBackingDir)
                    }
                } else {
                    AgentHarborFsVolume.debugLog("setXattr backstore: mode=capacity, capacity=\(capacity)")
                    rc = af_set_backstore_create(handleId, capacity, blockSize)
                }
            } else {
                AgentHarborFsVolume.debugLog("setXattr backstore: EINVAL (no device_path or capacity in JSON)")
                throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
            }
            AgentHarborFsVolume.debugLog("setXattr backstore: FFI result=\(rc)")
            if rc != 0 {
                AgentHarborFsVolume.debugLog("setXattr backstore: returning EIO for rc=\(rc)")
                throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
            }
            AgentHarborFsVolume.debugLog("setXattr backstore: SUCCESS")
            return
        }
        var nameBytes = [UInt8](name.data)
        nameBytes.append(0)
        let callingPid = try getCallingPid()
        let rc: Int32 = {
            withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                nameBytes.withUnsafeBytes { namePtr in
                    if let value = value {
                        return value.withUnsafeBytes { bufPtr in
                            af_xattr_set(
                                fsHandle,
                                callingPid,
                                cPath,
                                namePtr.bindMemory(to: CChar.self).baseAddress,
                                bufPtr.baseAddress,
                                bufPtr.count
                            )
                        }
                    } else {
                        return af_xattr_set(
                            fsHandle,
                            callingPid,
                            cPath,
                            namePtr.bindMemory(to: CChar.self).baseAddress,
                            nil,
                            0
                        )
                    }
                }
            }
}()
        if rc != 0, let err = afResultToFSKitError(rc) { throw err }
    }

    func xattrs(of item: FSItem) async throws -> [FSFileName] {
        logger.debug("listXattrs: \(item)")
        guard let agentItem = item as? AgentHarborFsItem else { throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue) }
        let callingPid = try getCallingPid()
        var capacity = 4096
        while true {
            var buffer = [UInt8](repeating: 0, count: capacity)
            var outLen: size_t = 0
            let rc: Int32 = buffer.withUnsafeMutableBytes { bufPtr in
                let byteCount = bufPtr.count
                return {
                    withNullTerminatedCStr(agentItem.pathBytes) { cPath in
                        af_xattr_list(
                            fsHandle,
                            callingPid,
                            cPath,
                            bufPtr.baseAddress,
                            byteCount,
                            &outLen
                        )
                    }
}()
            }

            if rc == Int32(POSIXError.ERANGE.rawValue) {
                capacity = max(capacity * 2, Int(outLen))
                continue
            }

            if rc != 0, let err = afResultToFSKitError(rc) { throw err }

            var names: [FSFileName] = []
            let total = Int(outLen)
            var offset = 0
            while offset < total {
                var end = offset
                while end < total && buffer[end] != 0 { end += 1 }
                if end > offset {
                    let dataSlice = Data(buffer[offset..<end])
                    names.append(FSFileName(data: dataSlice))
                }
                offset = end + 1
            }
            return names
        }
    }
}

// MARK: - Item Deactivation

@available(macOS 15.4, *)
extension AgentHarborFsVolume: FSVolume.ItemDeactivation {
    var itemDeactivationPolicy: FSVolume.ItemDeactivationOptions {
        [.forRemovedItems]
    }

    func deactivateItem(_ item: FSItem) async throws {
        // Called by the kernel after an item is removed (unlink/rmdir).
        if let agentItem = item as? AgentHarborFsItem {
            dbg("deactivateItem: path=\(agentItem.path) id=\(agentItem.id)")
        } else {
            dbg("deactivateItem: unknown item \(item)")
        }
    }
}

// MARK: - Kernel Offloaded I/O

/// Subclass of `AgentHarborFsVolume` that additionally conforms to
/// `FSVolumeKernelOffloadedIOOperations`. When FSKit sees this conformance it
/// routes **all** file I/O through `blockmapFile()` — the kernel reads/writes
/// the backing block device directly without user-space data copies.
///
/// This is a thin FFI relay: all extent allocation and tracking is done in the
/// Rust `DeviceAllocatorBackend`. Swift just calls `af_blockmap_file` and packs
/// the results into `FSExtentPacker`.
///
/// `AgentHarborFsUnary.loadResource()` instantiates this class when the resource is
/// an `FSBlockDeviceResource` (i.e. a backing sparse file was attached for the
/// BumpAllocator backstore). Otherwise the plain `AgentHarborFsVolume` is used and
/// I/O goes through the user-space `ReadWriteOperations` path.
@available(macOS 15.4, *)
final class AgentHarborFsVolumeOffloaded: AgentHarborFsVolume {}

@available(macOS 15.4, *)
extension AgentHarborFsVolumeOffloaded: FSVolumeKernelOffloadedIOOperations {

    /// Parse a mount-relative path (e.g. "/branches/00000001/foo.txt") into
    /// a branch-ID hex string and the path within that branch ("/foo.txt").
    /// For paths that are not under /branches/<hex>/, returns ("default", fullPath).
    private func parseBranchPath(_ pathBytes: Data) -> (branchHex: String, subpath: String) {
        let fullPath = String(decoding: pathBytes, as: UTF8.self)
        let trimmed = fullPath.hasPrefix("/") ? String(fullPath.dropFirst()) : fullPath

        guard trimmed.hasPrefix("branches/") else {
            return ("default", fullPath)
        }

        let rest = String(trimmed.dropFirst("branches/".count))
        if let slashIdx = rest.firstIndex(of: "/") {
            let hexId = String(rest[rest.startIndex..<slashIdx])
            let subpath = String(rest[slashIdx...])
            return (hexId, subpath)
        } else {
            return (rest, "/")
        }
    }

    func blockmapFile(
        _ file: FSItem,
        offset: off_t,
        length: Int,
        flags: FSBlockmapFlags,
        operationID: FSOperationID,
        packer: FSExtentPacker
    ) async throws {
        guard let agentItem = file as? AgentHarborFsItem else {
            throw fs_errorForPOSIXError(POSIXError.EINVAL.rawValue)
        }

        guard let blockResource = blockDeviceResource else {
            throw fs_errorForPOSIXError(POSIXError.ENOTSUP.rawValue)
        }

        let isWrite = flags.contains(.write)
        let (branchHex, subpath) = parseBranchPath(agentItem.pathBytes)

        // Single FFI call to Rust DeviceAllocator — handles COW, allocation, resolution.
        var extents = [AfBlockExtent](repeating: AfBlockExtent(device_offset: 0, length: 0), count: 16)
        var count: UInt32 = 0

        let result: Int32 = {
            branchHex.withCString { branchCStr in
                subpath.withCString { pathCStr in
                    af_blockmap_file(
                        fsHandle,
                        branchCStr,
                        pathCStr,
                        UInt64(offset),
                        UInt64(length),
                        isWrite ? 1 : 0,
                        &extents,
                        16,
                        &count
                    )
                }
            }
}()

        if result != 0 {
            if let error = afResultToFSKitError(result) { throw error }
            throw fs_errorForPOSIXError(POSIXError.EIO.rawValue)
        }

        if count == 0 {
            throw fs_errorForPOSIXError(POSIXError.ENOTSUP.rawValue)
        }

        var logicalPos = Int64(offset)
        for i in 0..<Int(count) {
            let canPackMore = packer.packExtent(
                resource: blockResource,
                type: .data,
                logicalOffset: logicalPos,
                physicalOffset: Int64(extents[i].device_offset),
                length: Int(extents[i].length)
            )
            logicalPos += Int64(extents[i].length)
            if !canPackMore { break }
        }
    }

    func completeIO(
        for file: FSItem,
        offset: off_t,
        length: Int,
        status: any Error,
        flags: FSCompleteIOFlags,
        operationID: FSOperationID
    ) async throws {
        guard let agentItem = file as? AgentHarborFsItem else { return }

        let isWrite = flags.contains(.write)
        let (branchHex, subpath) = parseBranchPath(agentItem.pathBytes)

        // Notify Rust VFS so it updates file size metadata.
        let _ = {
            branchHex.withCString { branchCStr in
                subpath.withCString { pathCStr in
                    af_complete_io(
                        fsHandle,
                        branchCStr,
                        pathCStr,
                        UInt64(offset),
                        UInt64(length),
                        isWrite ? 1 : 0
                    )
                }
            }
}()

        // Refresh cached attributes so FSKit sees updated size/times.
        if isWrite {
            do { let _ = try fetchAttributesFor(agentItem) } catch { }
        }
    }

    func createFile(
        name: FSFileName,
        in directory: FSItem,
        attributes: FSItem.SetAttributesRequest,
        packer: FSExtentPacker
    ) async throws -> (FSItem, FSFileName) {
        // Delegate to the standard createItem; the kernel will call
        // blockmapFile when it needs the extent mapping.
        return try await createItem(named: name, type: .file, inDirectory: directory, attributes: attributes)
    }

    func lookupItem(
        name: FSFileName,
        in directory: FSItem,
        packer: FSExtentPacker
    ) async throws -> (FSItem, FSFileName) {
        // Delegate to the standard lookupItem; the kernel will call
        // blockmapFile when it needs the extent mapping.
        return try await lookupItem(named: name, inDirectory: directory)
    }
}
