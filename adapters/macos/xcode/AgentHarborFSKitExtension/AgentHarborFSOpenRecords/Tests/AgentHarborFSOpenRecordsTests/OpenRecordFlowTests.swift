// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words pidversion

// Volume-wiring tests: `OpenRecordFlow`, the component the FSKit volume's
// `openItem`, `closeItem`, `reclaimItem`, `read` and `write` delegate to
// (specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Open Records and
// § Caller Identity, SEC-984). Each test replays FSKit calls in a core that
// enforces permissions, in one that does not, or in both, and checks which
// core calls the volume makes: open or close, by node ID or by path, under
// which registered PID, on which handle and with which modes.
//
// Double: `RecordingCore` stands in for the AgentHarborFS core behind
// `CoreHandleOperations` (`af_open_by_id`, `af_open`, `af_close`). It records
// every call and hands out fresh handles, or fails an open with a chosen
// error code. It is justified because FSKit cannot be driven in a unit test
// (its volume calls come only from fskitd for a mounted volume), and what
// these tests check is the volume's side of the boundary: which handle
// operation it asks for, under whose PID. The real core behind those
// operations is exercised through FSKit by the shared FS suite
// (`just test-agentharborfs-fskit`), and the caller registration and
// permission query by `CallerResolutionTests` and the FFI's Rust tests.
//
// Every refusal test also asserts that the core saw no call and that no
// record exists, and is paired with the same inputs in the other mode.

import Testing

@testable import AgentHarborFSOpenRecords

// MARK: - Recording core

private final class RecordingCore: CoreHandleOperations {
    enum Call: Hashable {
        case openByID(nodeID: UInt64, modes: OpenRecordModes, pid: UInt32)
        case openByPath(path: [UInt8], modes: OpenRecordModes, pid: UInt32)
        case close(handle: UInt64, pid: UInt32)
    }

    private(set) var calls: [Call] = []
    /// When set, every by-ID open fails with this error.
    var openByIDError: CoreError?
    /// When set, every by-path open fails with this error.
    var openByPathError: CoreError?
    private var nextHandle: UInt64 = 100
    /// Handles opened and not yet closed, with the PID each was opened under.
    private(set) var openHandles: [UInt64: UInt32] = [:]
    /// When set, runs inside every core call, as a blocking core operation
    /// would run while the flow waits for it.
    var duringEachCall: (() -> Void)?

    func open(nodeID: UInt64, modes: OpenRecordModes, pid: UInt32) -> Result<UInt64, CoreError> {
        duringEachCall?()
        calls.append(.openByID(nodeID: nodeID, modes: modes, pid: pid))
        if let openByIDError { return .failure(openByIDError) }
        return .success(issue(pid))
    }

    func open(path: [UInt8], modes: OpenRecordModes, pid: UInt32) -> Result<UInt64, CoreError> {
        duringEachCall?()
        calls.append(.openByPath(path: path, modes: modes, pid: pid))
        if let openByPathError { return .failure(openByPathError) }
        return .success(issue(pid))
    }

    func close(handle: UInt64, pid: UInt32) -> CoreError? {
        duringEachCall?()
        calls.append(.close(handle: handle, pid: pid))
        guard openHandles.removeValue(forKey: handle) != nil else {
            return CoreError(code: 9) // EBADF: never opened, or closed twice
        }
        return nil
    }

    private func issue(_ pid: UInt32) -> UInt64 {
        nextHandle += 1
        openHandles[nextHandle] = pid
        return nextHandle
    }

    func forgetCalls() {
        calls.removeAll()
    }
}

// MARK: - Fixtures

private let itemX = OpenRecordItem(key: 0x10, path: Array("/branches/1/x.txt".utf8))
private let itemY = OpenRecordItem(key: 0x20, path: Array("/branches/1/y.txt".utf8))

private let procA = CallerProcessIdentity(pid: 501, pidVersion: 7, uid: 501, gid: 20)
private let procB = CallerProcessIdentity(pid: 502, pidVersion: 3, uid: 502, gid: 20)
private let extensionSelf = CallerProcessIdentity(pid: 90, pidVersion: 0, uid: 501, gid: 20)

private let readOnly: OpenRecordModes = .read
private let writeOnly: OpenRecordModes = .write
private let readWrite: OpenRecordModes = [.read, .write]
private let keepNothing: OpenRecordModes = []

/// The core-registered PID of an identity, distinct from its host PID.
private func pidOf(_ identity: CallerProcessIdentity) -> UInt32 {
    UInt32(identity.pid) + 9000
}

/// The caller resolution of one FSKit call by `token` (nil: no token) in a
/// core that does or does not enforce permissions. `refused` lists the
/// identities whose registration the core refuses.
private func call(
    by token: CallerProcessIdentity?,
    enforcing: Bool,
    refused: Set<CallerIdentityKey> = []
) -> CallerResolution {
    CallerResolution(
        token: token,
        extensionIdentity: extensionSelf,
        coreEnforcesPermissions: { enforcing },
        register: { identity in refused.contains(identity.key) ? nil : pidOf(identity) }
    )
}

/// A flow over a fresh recording core.
private func makeFlow() -> (OpenRecordFlow, RecordingCore) {
    let core = RecordingCore()
    return (OpenRecordFlow(core: core), core)
}

/// The handle `body` ran on, with nothing else done.
private func handleFor(
    _ flow: OpenRecordFlow,
    _ item: OpenRecordItem,
    needing needed: OpenRecordModes,
    caller: CallerResolution
) throws -> IOHandle {
    try flow.withHandle(for: item, needing: needed, caller: caller) { $0 }
}

private struct BodyFailure: Error {}

// MARK: - openItem

@Test(arguments: [true, false])
func openAddsOneRecordForTheCallerUnderItsRegisteredPid(enforcing: Bool) throws {
    let (flow, core) = makeFlow()
    let record = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    #expect(core.calls == [.openByPath(path: itemX.path, modes: readOnly, pid: pidOf(procA))])
    #expect(record.identity == procA.key)
    #expect(record.registeredPid == pidOf(procA))
    #expect(record.modes == readOnly)
    #expect(flow.records(of: itemX.key) == [record])
    #expect(flow.records(of: itemY.key).isEmpty)
}

@Test func openWithNoTokenWhenEnforcingIsRefusedAndAddsNoRecord() {
    let (flow, core) = makeFlow()
    #expect(throws: NoCallerIdentity.self) {
        try flow.open(itemX, modes: readWrite, caller: call(by: nil, enforcing: true))
    }
    #expect(core.calls.isEmpty)
    #expect(flow.records(of: itemX.key).isEmpty)
    #expect(flow.isEmpty)
}

@Test func openWithARefusedRegistrationWhenEnforcingIsRefusedAndAddsNoRecord() {
    let (flow, core) = makeFlow()
    #expect(throws: NoCallerIdentity.self) {
        try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: true, refused: [procA.key]))
    }
    #expect(core.calls.isEmpty)
    #expect(flow.isEmpty)
}

@Test func openWithNoTokenWhenNotEnforcingRunsAsTheExtension() throws {
    let (flow, core) = makeFlow()
    let record = try flow.open(itemX, modes: readWrite, caller: call(by: nil, enforcing: false))
    #expect(core.calls == [.openByPath(path: itemX.path, modes: readWrite, pid: pidOf(extensionSelf))])
    #expect(record == OpenRecord(handle: record.handle, identity: extensionSelf.key, registeredPid: pidOf(extensionSelf), modes: readWrite))
    #expect(flow.records(of: itemX.key) == [record])
}

@Test func openWithARefusedRegistrationWhenNotEnforcingRunsAsTheExtension() throws {
    let (flow, core) = makeFlow()
    let record = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: false, refused: [procA.key]))
    #expect(core.calls == [.openByPath(path: itemX.path, modes: readOnly, pid: pidOf(extensionSelf))])
    #expect(record.identity == extensionSelf.key)
}

@Test func openWhenEvenTheExtensionIsRefusedRegistrationIsRefused() {
    let (flow, core) = makeFlow()
    #expect(throws: NoCallerIdentity.self) {
        try flow.open(itemX, modes: readOnly, caller: call(by: nil, enforcing: false, refused: [extensionSelf.key]))
    }
    #expect(core.calls.isEmpty)
    #expect(flow.isEmpty)
}

@Test func openThatTheCoreFailsAddsNoRecord() {
    let (flow, core) = makeFlow()
    core.openByPathError = .accessDenied
    #expect(throws: CoreError.accessDenied) {
        try flow.open(itemX, modes: writeOnly, caller: call(by: procA, enforcing: true))
    }
    #expect(core.calls == [.openByPath(path: itemX.path, modes: writeOnly, pid: pidOf(procA))])
    #expect(flow.isEmpty)
}

// MARK: - read and write: record selection

@Test(arguments: [true, false])
func readRunsOnTheCallersOwnRecordUnderItsPid(enforcing: Bool) throws {
    let (flow, core) = makeFlow()
    let record = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    core.forgetCalls()

    let io = try handleFor(flow, itemX, needing: .neededForRead, caller: call(by: procA, enforcing: enforcing))
    #expect(io == IOHandle(handle: record.handle, pid: pidOf(procA), transient: false))
    #expect(core.calls.isEmpty)
    #expect(flow.records(of: itemX.key) == [record])
}

@Test(arguments: [true, false])
func anotherIdentitysRecordNeverServesTheCallerATransientHandleDoes(enforcing: Bool) throws {
    let (flow, core) = makeFlow()
    let bRecord = try flow.open(itemX, modes: readWrite, caller: call(by: procB, enforcing: enforcing))
    core.forgetCalls()

    var ranOn: IOHandle?
    try flow.withHandle(for: itemX, needing: .neededForWrite, caller: call(by: procA, enforcing: enforcing)) { io in
        ranOn = io
        // While the body runs, the transient handle is open under A's PID.
        #expect(core.openHandles[io.handle] == pidOf(procA))
    }
    let io = try #require(ranOn)
    #expect(io.transient)
    #expect(io.pid == pidOf(procA))
    #expect(io.handle != bRecord.handle)
    #expect(core.calls == [
        .openByID(nodeID: itemX.key, modes: writeOnly, pid: pidOf(procA)),
        .close(handle: io.handle, pid: pidOf(procA)),
    ])
    #expect(core.openHandles.keys.sorted() == [bRecord.handle])
    #expect(flow.records(of: itemX.key) == [bRecord])
}

@Test func readOnlyRecordNeverServesAWriteATransientWriteOnlyHandleDoes() throws {
    let (flow, core) = makeFlow()
    let record = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: true))
    core.forgetCalls()

    let io = try handleFor(flow, itemX, needing: .neededForWrite, caller: call(by: procA, enforcing: true))
    #expect(io.transient)
    #expect(io.handle != record.handle)
    #expect(core.calls == [
        .openByID(nodeID: itemX.key, modes: writeOnly, pid: pidOf(procA)),
        .close(handle: io.handle, pid: pidOf(procA)),
    ])
}

@Test func transientHandleIsClosedWhenTheOperationThrows() throws {
    let (flow, core) = makeFlow()
    var opened: UInt64?
    #expect(throws: BodyFailure.self) {
        try flow.withHandle(for: itemX, needing: .neededForRead, caller: call(by: procA, enforcing: true)) { io in
            opened = io.handle
            throw BodyFailure()
        }
    }
    let handle = try #require(opened)
    #expect(core.calls == [
        .openByID(nodeID: itemX.key, modes: readOnly, pid: pidOf(procA)),
        .close(handle: handle, pid: pidOf(procA)),
    ])
    #expect(core.openHandles.isEmpty)
    #expect(flow.isEmpty)
}

@Test func readOrWriteWithNoTokenWhenEnforcingIsRefusedAndTouchesNothing() throws {
    let (flow, core) = makeFlow()
    let record = try flow.open(itemX, modes: readWrite, caller: call(by: procA, enforcing: true))
    core.forgetCalls()

    for needed in [OpenRecordModes.neededForRead, .neededForWrite] {
        var bodyRan = false
        #expect(throws: NoCallerIdentity.self) {
            try flow.withHandle(for: itemX, needing: needed, caller: call(by: nil, enforcing: true)) { _ in
                bodyRan = true
            }
        }
        #expect(!bodyRan)
    }
    #expect(throws: NoCallerIdentity.self) {
        try handleFor(flow, itemX, needing: .neededForRead, caller: call(by: procA, enforcing: true, refused: [procA.key]))
    }
    #expect(core.calls.isEmpty)
    #expect(flow.records(of: itemX.key) == [record])
}

@Test func readWithNoTokenWhenNotEnforcingRunsOnTheExtensionsRecord() throws {
    let (flow, core) = makeFlow()
    let extRecord = try flow.open(itemX, modes: readOnly, caller: call(by: nil, enforcing: false))
    core.forgetCalls()

    let io = try handleFor(flow, itemX, needing: .neededForRead, caller: call(by: nil, enforcing: false))
    #expect(io == IOHandle(handle: extRecord.handle, pid: pidOf(extensionSelf), transient: false))
    #expect(core.calls.isEmpty)

    // A caller with an identity never runs on the extension's record.
    let aIO = try handleFor(flow, itemX, needing: .neededForRead, caller: call(by: procA, enforcing: false))
    #expect(aIO.transient)
    #expect(aIO.pid == pidOf(procA))
}

// MARK: - Transient open: by ID, then by path unless access was refused

@Test(arguments: [CoreError.accessDenied, CoreError.operationNotPermitted])
func accessRefusalOfTheByIdOpenIsReturnedWithoutAPathOpen(refusal: CoreError) {
    let (flow, core) = makeFlow()
    core.openByIDError = refusal
    #expect(throws: refusal) {
        try handleFor(flow, itemX, needing: .neededForWrite, caller: call(by: procA, enforcing: true))
    }
    #expect(core.calls == [.openByID(nodeID: itemX.key, modes: writeOnly, pid: pidOf(procA))])
    #expect(core.openHandles.isEmpty)
}

@Test(arguments: [true, false])
func otherByIdFailuresFallBackToAPathOpenUnderTheCallersPid(enforcing: Bool) throws {
    let (flow, core) = makeFlow()
    core.openByIDError = CoreError(code: 2) // ENOENT: e.g. an overlay pass-through file
    let io = try handleFor(flow, itemX, needing: .neededForRead, caller: call(by: procA, enforcing: enforcing))
    #expect(io.transient)
    #expect(core.calls == [
        .openByID(nodeID: itemX.key, modes: readOnly, pid: pidOf(procA)),
        .openByPath(path: itemX.path, modes: readOnly, pid: pidOf(procA)),
        .close(handle: io.handle, pid: pidOf(procA)),
    ])
    #expect(core.openHandles.isEmpty)
}

@Test func byIdFailureOfAnItemWithoutAPathIsReturned() {
    let (flow, core) = makeFlow()
    core.openByIDError = CoreError(code: 2)
    let pathless = OpenRecordItem(key: 0x30, path: [])
    #expect(throws: CoreError(code: 2)) {
        try handleFor(flow, pathless, needing: .neededForRead, caller: call(by: procA, enforcing: true))
    }
    #expect(core.calls == [.openByID(nodeID: 0x30, modes: readOnly, pid: pidOf(procA))])
}

@Test func failedPathFallbackReturnsThePathOpensErrorAndClosesNothing() {
    let (flow, core) = makeFlow()
    core.openByIDError = CoreError(code: 2)
    core.openByPathError = CoreError(code: 21)
    #expect(throws: CoreError(code: 21)) {
        try handleFor(flow, itemX, needing: .neededForRead, caller: call(by: procA, enforcing: true))
    }
    #expect(core.calls.count == 2)
    #expect(!core.calls.contains { if case .close = $0 { return true } else { return false } })
}

// MARK: - closeItem

@Test(arguments: [true, false])
func closeKeepingModesRetiresTheClosersRecordUnderItsPid(enforcing: Bool) throws {
    // A opens read-only, B read-write; A closes, keeping read+write.
    let (flow, core) = makeFlow()
    let aRecord = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    let bRecord = try flow.open(itemX, modes: readWrite, caller: call(by: procB, enforcing: enforcing))
    core.forgetCalls()

    let closed = flow.close(itemX.key, keeping: readWrite, caller: call(by: procA, enforcing: enforcing))
    #expect(closed == [ClosedRecord(record: aRecord, closeError: nil)])
    #expect(core.calls == [.close(handle: aRecord.handle, pid: pidOf(procA))])
    #expect(flow.records(of: itemX.key) == [bRecord])

    // B still writes on its own record.
    core.forgetCalls()
    let io = try handleFor(flow, itemX, needing: .neededForWrite, caller: call(by: procB, enforcing: enforcing))
    #expect(io == IOHandle(handle: bRecord.handle, pid: pidOf(procB), transient: false))
    #expect(core.calls.isEmpty)
}

@Test(arguments: [true, false])
func closeByAnotherIdentityClosesTheHandleUnderTheOpenersPid(enforcing: Bool) throws {
    // B holds no record; its close retires one of A's, closed under A's PID.
    let (flow, core) = makeFlow()
    let a1 = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    let a2 = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    core.forgetCalls()

    let closed = flow.close(itemX.key, keeping: readOnly, caller: call(by: procB, enforcing: enforcing))
    #expect(closed.map(\.record) == [a2])
    #expect(core.calls == [.close(handle: a2.handle, pid: pidOf(procA))])
    #expect(closed.allSatisfy { $0.closeError == nil })

    core.forgetCalls()
    flow.close(itemX.key, keeping: keepNothing, caller: call(by: procB, enforcing: enforcing))
    #expect(core.calls == [.close(handle: a1.handle, pid: pidOf(procA))])
    #expect(core.openHandles.isEmpty)
    #expect(flow.isEmpty)
}

@Test func closeWithNoIdentityWhenEnforcingStillRetiresByTheKeptModes() throws {
    // A and B each hold a read-only record; a close with no caller identity
    // keeping read retires one record, by the kept modes and the newest-first
    // tie-break alone, and closes it under its opener's PID.
    let (flow, core) = makeFlow()
    let aRecord = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: true))
    let bRecord = try flow.open(itemX, modes: readOnly, caller: call(by: procB, enforcing: true))
    let aWrite = try flow.open(itemX, modes: writeOnly, caller: call(by: procA, enforcing: true))
    core.forgetCalls()

    // Keeping read+write: only a read-only record qualifies; the newest goes.
    let closed = flow.close(itemX.key, keeping: readWrite, caller: call(by: nil, enforcing: true))
    #expect(closed.map(\.record) == [bRecord])
    #expect(core.calls == [.close(handle: bRecord.handle, pid: pidOf(procB))])
    #expect(flow.records(of: itemX.key) == [aRecord, aWrite])

    // A refused registration is no identity too.
    core.forgetCalls()
    let closed2 = flow.close(itemX.key, keeping: readOnly, caller: call(by: procB, enforcing: true, refused: [procB.key]))
    #expect(closed2.map(\.record) == [aWrite])
    #expect(core.calls == [.close(handle: aWrite.handle, pid: pidOf(procA))])

    // A final close with no identity retires every record.
    core.forgetCalls()
    flow.close(itemX.key, keeping: keepNothing, caller: call(by: nil, enforcing: true))
    #expect(core.calls == [.close(handle: aRecord.handle, pid: pidOf(procA))])
    #expect(core.openHandles.isEmpty)
    #expect(flow.isEmpty)
}

@Test func closeWithNoTokenWhenNotEnforcingPrefersTheExtensionsRecords() throws {
    // With enforcement off an identity-less call is the extension's: its
    // close prefers the records identity-less opens made.
    let (flow, core) = makeFlow()
    let extRecord = try flow.open(itemX, modes: readOnly, caller: call(by: nil, enforcing: false))
    let aRecord = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: false))
    core.forgetCalls()

    let closed = flow.close(itemX.key, keeping: readOnly, caller: call(by: nil, enforcing: false))
    #expect(closed.map(\.record) == [extRecord])
    #expect(core.calls == [.close(handle: extRecord.handle, pid: pidOf(extensionSelf))])
    #expect(flow.records(of: itemX.key) == [aRecord])
}

@Test(arguments: [true, false])
func finalCloseRetiresEveryIdentitysRecordUnderEachOpenersPid(enforcing: Bool) throws {
    // A close keeping no mode retires every record of the item, whichever
    // identity opened it, also when the closing call has no caller identity,
    // and closes each handle under its opener's PID; other items keep theirs.
    let (flow, core) = makeFlow()
    let a = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    let b = try flow.open(itemX, modes: readWrite, caller: call(by: procB, enforcing: enforcing))
    let y = try flow.open(itemY, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    core.forgetCalls()

    let closed = flow.close(itemX.key, keeping: keepNothing, caller: call(by: nil, enforcing: enforcing))
    #expect(closed.map(\.record) == [a, b])
    #expect(core.calls == [
        .close(handle: a.handle, pid: pidOf(procA)),
        .close(handle: b.handle, pid: pidOf(procB)),
    ])
    #expect(flow.records(of: itemX.key).isEmpty)
    #expect(flow.records(of: itemY.key) == [y])
    #expect(core.openHandles.keys.sorted() == [y.handle])
}

@Test func closeOfAnItemWithNoRecordsClosesNothing() {
    let (flow, core) = makeFlow()
    #expect(flow.close(itemX.key, keeping: keepNothing, caller: call(by: procA, enforcing: true)).isEmpty)
    #expect(flow.close(itemX.key, keeping: readOnly, caller: call(by: nil, enforcing: true)).isEmpty)
    #expect(core.calls.isEmpty)
}

// MARK: - reclaimItem

@Test func reclaimRetiresEveryRecordUnderEachOpenersPidAndLeavesOtherItems() throws {
    let (flow, core) = makeFlow()
    let a = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: true))
    let b = try flow.open(itemX, modes: readWrite, caller: call(by: procB, enforcing: true))
    let y = try flow.open(itemY, modes: readOnly, caller: call(by: procA, enforcing: true))
    core.forgetCalls()

    let closed = flow.reclaim(itemX.key)
    #expect(closed.map(\.record) == [a, b])
    #expect(core.calls == [
        .close(handle: a.handle, pid: pidOf(procA)),
        .close(handle: b.handle, pid: pidOf(procB)),
    ])
    #expect(flow.records(of: itemX.key).isEmpty)
    #expect(flow.records(of: itemY.key) == [y])
    #expect(core.openHandles.keys.sorted() == [y.handle])
}

@Test func closeErrorsFromTheCoreAreReportedNotThrown() throws {
    let (flow, core) = makeFlow()
    let a = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: true))
    #expect(core.close(handle: a.handle, pid: pidOf(procA)) == nil) // closed behind the flow's back
    core.forgetCalls()

    let closed = flow.close(itemX.key, keeping: keepNothing, caller: call(by: procA, enforcing: true))
    #expect(closed == [ClosedRecord(record: a, closeError: CoreError(code: 9))])
    #expect(flow.isEmpty)
}

// MARK: - Whole sequences

@Test(arguments: [true, false])
func everyHandleTheFlowOpensIsClosedByTheFinalClose(enforcing: Bool) throws {
    let (flow, core) = makeFlow()
    try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: enforcing))
    try flow.open(itemX, modes: readWrite, caller: call(by: procB, enforcing: enforcing))
    _ = try handleFor(flow, itemX, needing: .neededForWrite, caller: call(by: procA, enforcing: enforcing))
    _ = try handleFor(flow, itemX, needing: .neededForRead, caller: call(by: procB, enforcing: enforcing))
    #expect(core.openHandles.count == 2)

    flow.close(itemX.key, keeping: readWrite, caller: call(by: procA, enforcing: enforcing))
    flow.close(itemX.key, keeping: keepNothing, caller: call(by: procB, enforcing: enforcing))
    #expect(core.openHandles.isEmpty)
    #expect(flow.isEmpty)
}

// MARK: - The table's queue is never held across core I/O

@Test func coreCallsAndTheOperationBodyRunOutsideTheFlowsQueue() throws {
    // Core calls and a read's or write's body block on the core, so the flow
    // runs them outside the queue that guards its table: other calls on the
    // flow proceed meanwhile instead of waiting behind them. Each core call
    // and each body here calls back into the flow; done while that queue is
    // held, the nested `sync` would trap.
    let (flow, core) = makeFlow()
    var reentered = 0
    core.duringEachCall = {
        _ = flow.isEmpty
        reentered += 1
    }

    let record = try flow.open(itemX, modes: readOnly, caller: call(by: procA, enforcing: true))
    let y = try flow.open(itemY, modes: readOnly, caller: call(by: procA, enforcing: true))

    // On a record: the body closes another item's open meanwhile.
    try flow.withHandle(for: itemX, needing: .neededForRead, caller: call(by: procA, enforcing: true)) { io in
        #expect(io == IOHandle(handle: record.handle, pid: pidOf(procA), transient: false))
        #expect(flow.close(itemY.key, keeping: keepNothing, caller: call(by: procA, enforcing: true)).map(\.record) == [y])
    }
    // On a transient handle (opened by ID, then closed).
    try flow.withHandle(for: itemX, needing: .neededForWrite, caller: call(by: procA, enforcing: true)) { io in
        #expect(io.transient)
        #expect(flow.records(of: itemX.key) == [record])
    }
    flow.reclaim(itemX.key)

    // open X, open Y, close Y, open by ID, close transient, close X's record.
    #expect(reentered == 6)
    #expect(core.openHandles.isEmpty)
    #expect(flow.isEmpty)
}
