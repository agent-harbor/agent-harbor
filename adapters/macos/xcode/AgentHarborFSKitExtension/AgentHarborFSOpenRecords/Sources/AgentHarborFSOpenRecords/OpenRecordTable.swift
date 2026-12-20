// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words pidversion typealias

// The FSKit adapter's open records: one record per FSKit open of a regular
// file, holding the core handle that open created, the caller identity that
// made it, the PID the core registered for that identity, and the open's
// modes. specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Open Records is
// the governing text; this file implements its selection and close rules.
//
// The module imports neither FSKit nor the AgentHarborFS core's C API, so its
// rules are tested on their own (`just test-fskit-open-records`). The volume
// converts at the boundary: `FSVolume.OpenModes` to `OpenRecordModes` by raw
// value, `FSItem.Identifier` to `OpenRecordTable.ItemKey` by raw value, and
// its audit-token identity to `CallerIdentityKey`.

/// The access modes of one FSKit open.
///
/// The raw values are FSKit's: `FSVolume.OpenModes` is an `NSUInteger` option
/// set whose `read` is POSIX `FREAD` (1) and whose `write` is `FWRITE` (2)
/// (FSKit SDK header `FSVolume.h`, `FSVolumeOpenModes`), so
/// `OpenRecordModes(rawValue: modes.rawValue)` converts without a table.
public struct OpenRecordModes: OptionSet, Hashable, Sendable {
    public let rawValue: UInt

    public init(rawValue: UInt) {
        self.rawValue = rawValue
    }

    /// Opened for reading (`FREAD`).
    public static let read = OpenRecordModes(rawValue: 1)
    /// Opened for writing (`FWRITE`).
    public static let write = OpenRecordModes(rawValue: 2)
}

/// The caller identity an open record belongs to: a process, named by its PID
/// and its pidversion.
///
/// The pidversion is part of the key because PIDs are reused: a later process
/// that receives the same PID has a different pidversion, so it is a
/// different identity and never shares an earlier process's records (§ Caller
/// Identity caches registrations under the same pair for the same reason).
public struct CallerIdentityKey: Hashable, Sendable {
    /// The host PID (`pid_t`) from the call's audit token.
    public let pid: Int32
    /// The audit token's `pidversion`.
    public let pidVersion: UInt32

    public init(pid: Int32, pidVersion: UInt32) {
        self.pid = pid
        self.pidVersion = pidVersion
    }
}

/// One open of a regular file through FSKit.
public struct OpenRecord: Hashable, Sendable {
    /// The core handle the open created.
    public let handle: UInt64
    /// The caller identity that opened it; only this identity's I/O runs on
    /// `handle`.
    public let identity: CallerIdentityKey
    /// The PID the core registered for `identity`. The handle is closed in the
    /// core under this PID when the record is retired, whoever's call retires it.
    public let registeredPid: UInt32
    /// The modes the open requested; an operation runs on the handle only when
    /// these modes allow it.
    public let modes: OpenRecordModes

    public init(handle: UInt64, identity: CallerIdentityKey, registeredPid: UInt32, modes: OpenRecordModes) {
        self.handle = handle
        self.identity = identity
        self.registeredPid = registeredPid
        self.modes = modes
    }
}

/// The open records of every item, keyed per item.
///
/// ## Ownership and thread safety
///
/// `OpenRecordTable` is a value type with no internal synchronization. The
/// volume's `OpenRecordFlow` holds one instance and touches it only on the
/// flow's private serial queue. One owner and one queue keep each operation
/// atomic with respect to the others: `retireOnClose` decides which record
/// goes and removes it in a single mutating call, so two concurrent closes
/// cannot pick the same record.
/// A lock inside the table would add a second synchronization domain for the
/// same state without making any compound volume step atomic.
///
/// ## Order and tie-breaking
///
/// Each item's records are kept in the order they were added. Whenever the
/// rules below leave more than one record to choose from, the table picks the
/// most recently added one. The rules decide every case that matters to
/// correctness; the tie-break only makes the result deterministic.
public struct OpenRecordTable: Sendable {
    /// The key of an item: the raw value of its `FSItem.Identifier`.
    public typealias ItemKey = UInt64

    /// Each item's records, oldest first. An item with no records has no entry,
    /// so `isEmpty` means no open records at all.
    private var recordsByItem: [ItemKey: [OpenRecord]] = [:]

    public init() {}

    /// True when no item has an open record.
    public var isEmpty: Bool {
        recordsByItem.isEmpty
    }

    /// The records of `item`, oldest first.
    public func records(of item: ItemKey) -> [OpenRecord] {
        recordsByItem[item] ?? []
    }

    /// The number of records `item` has.
    public func recordCount(of item: ItemKey) -> Int {
        recordsByItem[item]?.count ?? 0
    }

    /// Record one FSKit open of `item` (`openItem(_:modes:)`).
    ///
    /// Core handles are unique while open, so a record is added once per
    /// successful core open and never merged with another.
    public mutating func add(_ record: OpenRecord, to item: ItemKey) {
        recordsByItem[item, default: []].append(record)
    }

    /// The record a read or write by `identity` runs on.
    ///
    /// Returns a record of `item` whose identity is `identity` and whose modes
    /// include all of `needed` (`.read` for a read, `.write` for a write); the
    /// newest such record when there are several. Returns nil when `identity`
    /// holds no such record — including when another identity holds one, since
    /// a handle never serves another identity's I/O. On nil the volume runs the
    /// operation on a transient handle opened under the caller's identity.
    public func selectRecord(
        for item: ItemKey,
        identity: CallerIdentityKey,
        needing needed: OpenRecordModes
    ) -> OpenRecord? {
        recordsByItem[item]?.last { $0.identity == identity && $0.modes.isSuperset(of: needed) }
    }

    /// Retire the records one FSKit close of `item` ends, and return them.
    ///
    /// FSKit calls `closeItem(_:modes:)` once per open file description that is
    /// closed (the close of its last descriptor, or the `munmap` that ends a
    /// close deferred while a mapping is alive), and `kept` is the union of
    /// the modes the item keeps open AFTER this close — not the modes
    /// being closed (FSKit SDK header `FSVolume.h`, `closeItem:keepingModes:`:
    /// "The set of mode flags to keep after this close"). The call does not say
    /// which open it ends, so the table infers one consistent with `kept`:
    ///
    /// - `kept` empty is the final close: every record of the item is retired,
    ///   whichever identity opened it.
    /// - Otherwise exactly one record is retired: one whose removal leaves the
    ///   remaining records' modes with `kept` as their union. When
    ///   `closingIdentity` holds such a record, the retired record is one of
    ///   its own; otherwise it is another identity's qualifying record.
    /// - When no record qualifies, one of `closingIdentity`'s records is
    ///   retired, else any record of the item, so the number of records still
    ///   follows the number of closes.
    ///
    /// A nil `closingIdentity` is a close for which no caller identity could
    /// be resolved (§ Caller Identity). It is never refused: it retires a
    /// record by the same kept-modes rule with no preference for any
    /// identity's records, so the kernel's close still ends one record, and
    /// the retired handle is only closed, never handed to anyone.
    ///
    /// The caller closes each returned handle in the core under the record's
    /// `registeredPid`. Returns an empty array when `item` has no records.
    public mutating func retireOnClose(
        of item: ItemKey,
        closingIdentity: CallerIdentityKey?,
        keeping kept: OpenRecordModes
    ) -> [OpenRecord] {
        guard let records = recordsByItem[item], !records.isEmpty else {
            return []
        }
        if kept.isEmpty {
            return retireAll(of: item)
        }

        let index = Self.indexToRetire(from: records, closingIdentity: closingIdentity, keeping: kept)
        var remaining = records
        let retired = remaining.remove(at: index)
        recordsByItem[item] = remaining.isEmpty ? nil : remaining
        return [retired]
    }

    /// Retire every record of `item` and return them, oldest first. Used when
    /// the item is reclaimed; removing or renaming over an item retires none
    /// of its records. The caller closes each returned handle in the core
    /// under the record's `registeredPid`.
    public mutating func retireAll(of item: ItemKey) -> [OpenRecord] {
        recordsByItem.removeValue(forKey: item) ?? []
    }

    /// The index of the record a non-final close retires, by the preference
    /// order `retireOnClose` documents. `records` is non-empty.
    private static func indexToRetire(
        from records: [OpenRecord],
        closingIdentity: CallerIdentityKey?,
        keeping kept: OpenRecordModes
    ) -> Int {
        let qualifying = indicesWhoseRemovalLeaves(kept, in: records)
        // With no closing identity no record is the closer's, so only the
        // kept-modes rule and the newest-first tie-break decide.
        let isClosers = { (index: Int) -> Bool in
            guard let closingIdentity else { return false }
            return records[index].identity == closingIdentity
        }

        // Each candidate list is in insertion order, so `last` is the newest.
        if let index = qualifying.last(where: isClosers) ?? qualifying.last {
            return index
        }
        if let index = records.indices.last(where: isClosers) {
            return index
        }
        return records.count - 1
    }

    /// The indices `i` for which the union of the modes of every record except
    /// `records[i]` equals `kept`, in ascending order.
    ///
    /// Prefix and suffix unions give each "all but one" union in one pass, so
    /// the comparison covers the full raw value, not only the read and write
    /// bits.
    private static func indicesWhoseRemovalLeaves(_ kept: OpenRecordModes, in records: [OpenRecord]) -> [Int] {
        // suffix[i] is the union of the modes of records[i...].
        var suffix = [OpenRecordModes](repeating: [], count: records.count + 1)
        for i in records.indices.reversed() {
            suffix[i] = suffix[i + 1].union(records[i].modes)
        }

        var result: [Int] = []
        var prefix: OpenRecordModes = [] // union of the modes of records[..<i]
        for i in records.indices {
            if prefix.union(suffix[i + 1]) == kept {
                result.append(i)
            }
            prefix.formUnion(records[i].modes)
        }
        return result
    }
}
