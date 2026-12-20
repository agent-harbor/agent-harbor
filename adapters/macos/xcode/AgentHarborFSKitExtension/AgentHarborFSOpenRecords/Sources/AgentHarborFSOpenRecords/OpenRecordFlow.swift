// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The FSKit volume's open-record flow: what `openItem`, `closeItem`,
// `reclaimItem`, `read` and `write` do with the open records and the core's
// handles (specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Open Records
// and § Caller Identity, SEC-984).
//
// The volume is a thin adapter around `OpenRecordFlow`: it converts FSKit's
// types, supplies the caller resolution of each call, and implements
// `CoreHandleOperations` with the core's C API. Keeping the flow here, with
// no FSKit or C API dependency, lets it be tested against a recording core
// (`just test-fskit-open-records`).

import Dispatch

/// An error code of the AgentHarborFS core's C API (its `AfResult`, POSIX
/// errno values where they apply).
public struct CoreError: Error, Hashable, Sendable {
    public let code: Int32

    public init(code: Int32) {
        self.code = code
    }

    /// `AfErrPerm` (`EPERM`): the core does not permit the operation.
    public static let operationNotPermitted = CoreError(code: 1)
    /// `AfErrAcces` (`EACCES`): the core denies access, as `FsError::AccessDenied`.
    public static let accessDenied = CoreError(code: 13)

    /// True when the core refused access to the object, as opposed to
    /// failing to find or open it.
    public var refusesAccess: Bool {
        self == .accessDenied || self == .operationNotPermitted
    }
}

/// The handle operations the flow needs from the core. The volume implements
/// them with `af_open_by_id`, `af_open` and `af_close`, passing
/// `OpenRecordModes.coreOpenOptionsJSON` as the open options.
public protocol CoreHandleOperations {
    /// Open the node `nodeID` with exactly `modes`, under the registered PID `pid`.
    func open(nodeID: UInt64, modes: OpenRecordModes, pid: UInt32) -> Result<UInt64, CoreError>
    /// Open the file at `path` (bytes, no terminating NUL) with exactly
    /// `modes`, under the registered PID `pid`.
    func open(path: [UInt8], modes: OpenRecordModes, pid: UInt32) -> Result<UInt64, CoreError>
    /// Close `handle` under the registered PID `pid`; nil on success.
    func close(handle: UInt64, pid: UInt32) -> CoreError?
}

/// A regular file as the flow sees it.
public struct OpenRecordItem: Hashable, Sendable {
    /// The item's key in the open-record table. The volume's FSKit item
    /// identifier is the core's node ID, so this is also the node a by-ID open names.
    public let key: OpenRecordTable.ItemKey
    /// The item's path bytes in the core's namespace; empty when it has none.
    public let path: [UInt8]

    public init(key: OpenRecordTable.ItemKey, path: [UInt8]) {
        self.key = key
        self.path = path
    }
}

/// The handle one read or write runs on.
public struct IOHandle: Hashable, Sendable {
    /// The core handle.
    public let handle: UInt64
    /// The registered PID the operation runs under: the PID that opened
    /// `handle`.
    public let pid: UInt32
    /// True for a handle opened for this one operation and closed after it.
    public let transient: Bool
}

/// A record a close or a reclaim retired, with the core's answer to closing
/// its handle (nil on success).
public struct ClosedRecord: Hashable, Sendable {
    public let record: OpenRecord
    public let closeError: CoreError?
}

/// The open-record flow of one volume.
///
/// ## Thread safety
///
/// The table is read and written only on a private serial queue, one `sync`
/// per table step, so each step is atomic with respect to the others (two
/// closes never retire the same record). Core calls run outside that queue:
/// the core is the synchronization authority for its own state, and holding
/// the queue across a core call would serialize every open and close of the
/// volume behind one blocking core operation.
public final class OpenRecordFlow: @unchecked Sendable {
    // @unchecked: `table` is touched only on `queue`, which the compiler
    // cannot see; `core` is the volume's stateless C API adapter.
    private var table = OpenRecordTable()
    private let queue = DispatchQueue(label: "com.agentharbor.AgentHarborFS.openRecords")
    private let core: any CoreHandleOperations

    public init(core: any CoreHandleOperations) {
        self.core = core
    }

    // MARK: Inspection

    /// The open records of `item`, oldest first.
    public func records(of item: OpenRecordTable.ItemKey) -> [OpenRecord] {
        queue.sync { table.records(of: item) }
    }

    /// True when no item has an open record.
    public var isEmpty: Bool {
        queue.sync { table.isEmpty }
    }

    // MARK: openItem

    /// `openItem(_:modes:)` for a regular file: open a core handle by path
    /// under the caller's registered PID with exactly `modes`, and add one
    /// record for it.
    ///
    /// Throws `NoCallerIdentity` when the call has no caller identity and the
    /// core enforces permissions; then nothing is opened and no record is
    /// added. Throws the core's `CoreError` when the open fails; then no
    /// record is added either.
    @discardableResult
    public func open(_ item: OpenRecordItem, modes: OpenRecordModes, caller resolution: CallerResolution) throws -> OpenRecord {
        let caller = try resolution.requireCaller()
        let handle = try core.open(path: item.path, modes: modes, pid: caller.registeredPid).get()
        let record = OpenRecord(handle: handle, identity: caller.identity, registeredPid: caller.registeredPid, modes: modes)
        queue.sync { table.add(record, to: item.key) }
        return record
    }

    // MARK: closeItem and reclaimItem

    /// `closeItem(_:modes:)` for a regular file, where `kept` is the union of
    /// the modes the item keeps after this close: retire the record(s) the
    /// table's keep-modes rule picks and close each retired handle under the
    /// registered PID that opened it.
    ///
    /// A close never fails for want of a caller identity: with none, the
    /// table picks by the kept modes alone, with no preference for any
    /// identity's records. A retired handle is only closed, never handed on.
    @discardableResult
    public func close(_ item: OpenRecordTable.ItemKey, keeping kept: OpenRecordModes, caller resolution: CallerResolution) -> [ClosedRecord] {
        let closingIdentity = resolution.resolve()?.identity
        let retired = queue.sync {
            table.retireOnClose(of: item, closingIdentity: closingIdentity, keeping: kept)
        }
        return closeHandles(of: retired)
    }

    /// `reclaimItem(_:)`: retire every record of `item` and close each handle
    /// under the registered PID that opened it. It needs no caller identity.
    @discardableResult
    public func reclaim(_ item: OpenRecordTable.ItemKey) -> [ClosedRecord] {
        let retired = queue.sync { table.retireAll(of: item) }
        return closeHandles(of: retired)
    }

    private func closeHandles(of records: [OpenRecord]) -> [ClosedRecord] {
        records.map { record in
            ClosedRecord(record: record, closeError: core.close(handle: record.handle, pid: record.registeredPid))
        }
    }

    // MARK: read and write

    /// Run `body` on the handle a read or write by the caller runs on.
    ///
    /// The caller's own record whose modes include `needed` serves the
    /// operation, under the registered PID that opened it; another identity's
    /// record never does. With no such record a transient handle is opened
    /// under the caller's registered PID with exactly `needed`, and closed
    /// after `body` on every exit path, a thrown error included.
    ///
    /// The transient handle is opened by node ID, and by path only when the
    /// by-ID open failed without refusing access: a by-ID open cannot name a
    /// file that exists only in an overlay's lower layer, which only the path
    /// open copies up. An access refusal is returned as is, because the item's
    /// path may be stale after a rename and could name a different file.
    ///
    /// Throws `NoCallerIdentity` when the call has no caller identity and the
    /// core enforces permissions (no record is selected and nothing is
    /// opened), the core's `CoreError` when the transient open fails, and
    /// whatever `body` throws.
    public func withHandle<T>(
        for item: OpenRecordItem,
        needing needed: OpenRecordModes,
        caller resolution: CallerResolution,
        _ body: (IOHandle) throws -> T
    ) throws -> T {
        let caller = try resolution.requireCaller()
        if let record = queue.sync(execute: {
            table.selectRecord(for: item.key, identity: caller.identity, needing: needed)
        }) {
            return try body(IOHandle(handle: record.handle, pid: record.registeredPid, transient: false))
        }

        let handle = try openTransient(item, needing: needed, pid: caller.registeredPid)
        defer { _ = core.close(handle: handle, pid: caller.registeredPid) }
        return try body(IOHandle(handle: handle, pid: caller.registeredPid, transient: true))
    }

    /// Open the transient handle of a read or write.
    ///
    /// An overlay pass-through file exists only in the lower layer, so there
    /// is no upper node for a by-ID open to name; only the core's path open
    /// copies it up (`copy_up_from_lower`). Without the path open, a read of
    /// such a file would get no bytes for the size the kernel already took
    /// from `getattr`, and the kernel would zero-fill the range: wrong data,
    /// not an error (the overlay corpus's `test_overlay_read_lower` covers it
    /// through FSKit).
    ///
    /// The path open is not tried after an access refusal: the
    /// refusal is about the node the caller is reading, and the item's path
    /// may have been renamed away from that node and onto another file.
    private func openTransient(_ item: OpenRecordItem, needing needed: OpenRecordModes, pid: UInt32) throws -> UInt64 {
        switch core.open(nodeID: item.key, modes: needed, pid: pid) {
        case .success(let handle):
            return handle
        case .failure(let error) where error.refusesAccess || item.path.isEmpty:
            throw error
        case .failure:
            return try core.open(path: item.path, modes: needed, pid: pid).get()
        }
    }
}
