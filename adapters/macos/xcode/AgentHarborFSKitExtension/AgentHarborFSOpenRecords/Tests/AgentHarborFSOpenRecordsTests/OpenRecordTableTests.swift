// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words pidversion

// Tests for `OpenRecordTable`, the FSKit adapter's store of open records
// (specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Open Records).
//
// The table is a plain value with no FSKit or core dependency, so these tests
// drive the real type directly: no mock, stub or fake stands in for anything.
// Each scenario replays a sequence of FSKit calls as the kernel issues them —
// one `openItem` per open(2) with that open's modes, one `closeItem` per
// closed open file description with the modes the item KEEPS afterwards
// (FSKit SDK header `FSVolume.h`, `closeItem:keepingModes:`) — and checks
// which record each read, write and close lands on.
//
// Every test that expects a negative answer (no record selected, a record
// left in place) also asserts the matching positive answer, or the record
// counts before and after, so that an empty table cannot pass it vacuously.

import Testing

@testable import AgentHarborFSOpenRecords

// MARK: - Fixtures

/// Two items: every scenario runs on `itemX`; `itemY` is the bystander the
/// negative controls check is never touched.
private let itemX: OpenRecordTable.ItemKey = 0x10
private let itemY: OpenRecordTable.ItemKey = 0x20

/// Three distinct caller identities. `procA2` reuses `procA`'s PID with a new
/// pidversion, i.e. a later process that got the same PID.
private let procA = CallerIdentityKey(pid: 501, pidVersion: 7)
private let procB = CallerIdentityKey(pid: 502, pidVersion: 3)
private let procC = CallerIdentityKey(pid: 503, pidVersion: 1)
private let procA2 = CallerIdentityKey(pid: 501, pidVersion: 8)

/// The registered core PID of each identity. Distinct from the host PIDs so a
/// test can tell which one a retired record carries.
private func registeredPid(_ identity: CallerIdentityKey) -> UInt32 {
    UInt32(identity.pid) + 9000
}

private let readOnly: OpenRecordModes = .read
private let writeOnly: OpenRecordModes = .write
private let readWrite: OpenRecordModes = [.read, .write]
private let keepNothing: OpenRecordModes = []

/// Build the record an `openItem` by `identity` with `modes` creates.
private func record(_ handle: UInt64, _ identity: CallerIdentityKey, _ modes: OpenRecordModes) -> OpenRecord {
    OpenRecord(handle: handle, identity: identity, registeredPid: registeredPid(identity), modes: modes)
}

/// A table holding `records` on `item`, added in order (oldest first).
private func table(_ records: [OpenRecord], on item: OpenRecordTable.ItemKey = itemX) -> OpenRecordTable {
    var table = OpenRecordTable()
    for rec in records {
        table.add(rec, to: item)
    }
    return table
}

private func handles(_ records: [OpenRecord]) -> [UInt64] {
    records.map(\.handle)
}

// MARK: - Modes

@Test func openModesMirrorFSKitRawValues() {
    // FSVolume.OpenModes: read == FREAD == 1, write == FWRITE == 2.
    #expect(OpenRecordModes.read.rawValue == 1)
    #expect(OpenRecordModes.write.rawValue == 2)
    #expect(OpenRecordModes(rawValue: 3) == [.read, .write])
}

// MARK: - Selection

@Test func secondIdentityNeverSelectsARecordOfTheFirst() {
    let t = table([record(1, procA, readWrite)])

    // Anti-vacuity: the record exists and serves its own identity.
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write)?.handle == 1)

    // Another identity gets no record, for either operation: the volume then
    // opens a transient handle under that identity instead.
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .read) == nil)
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .write) == nil)
    // A later process that reuses A's PID is a different identity.
    #expect(t.selectRecord(for: itemX, identity: procA2, needing: .read) == nil)
}

@Test func selectionSkipsANewerRecordOfAnotherIdentity() {
    // B's record is the newest on the item; A must still get its own.
    let t = table([record(1, procA, readWrite), record(2, procB, readWrite)])

    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write)?.handle == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 1)
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .write)?.handle == 2)
}

@Test func readOnlyRecordIsNeverSelectedForAWrite() {
    let t = table([record(1, procA, readOnly)])

    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write) == nil)
}

@Test func readOnlyRecordIsNeverSelectedForAWriteEvenWhenNewest() {
    // A holds a read-write record and, newer, a read-only one. A write must
    // land on the read-write record, a read may use either.
    let t = table([record(1, procA, readWrite), record(2, procA, readOnly)])

    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write)?.handle == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read) != nil)
}

@Test func writeOnlyRecordIsNeverSelectedForARead() {
    let t = table([record(1, procA, writeOnly)])

    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write)?.handle == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read) == nil)
}

@Test func readWriteRecordServesTheReadsOfItsOwnIdentity() {
    let t = table([record(1, procA, readWrite)])

    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 1)
}

@Test func selectionAmongEqualRecordsPicksTheNewest() {
    // Documented tie-break: among the caller's records that allow the
    // operation, the most recently added.
    let t = table([record(1, procA, readOnly), record(2, procA, readOnly)])

    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 2)
}

@Test func selectionOnAnItemWithoutRecordsIsNil() {
    let t = OpenRecordTable()

    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read) == nil)
    #expect(t.isEmpty)
}

// MARK: - Close: keep-modes rule

@Test func closeOfReadOnlyOpenLeavesTheReadWriteRecordOfTheOtherIdentity() {
    // A opens read-only, B opens read-write, A closes. The item keeps
    // read+write (B's open), so the retired record is A's, and B's write
    // still lands on its own read-write record.
    var t = table([record(1, procA, readOnly), record(2, procB, readWrite)])
    #expect(t.recordCount(of: itemX) == 2)

    let retired = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readWrite)

    #expect(handles(retired) == [1])
    #expect(retired.first?.registeredPid == registeredPid(procA))
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .write)?.handle == 2)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read) == nil)
}

@Test func sameIdentityClosesRetireReadThenReadWriteThenLastRead() {
    // One identity opens R, R, RW; the kernel then closes keeping 3, 1, 0.
    var t = table([record(1, procA, readOnly), record(2, procA, readOnly), record(3, procA, readWrite)])

    // keep=read|write: the read-write record must stay, so a read-only one goes.
    let first = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readWrite)
    #expect(first.count == 1)
    #expect(first.first?.modes == readOnly)
    #expect(t.recordCount(of: itemX) == 2)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write)?.handle == 3)

    // keep=read: removing the read-write record leaves read only.
    let second = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly)
    #expect(handles(second) == [3])
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write) == nil)

    // keep=nothing: the final close retires the last read-only record.
    let third = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: keepNothing)
    #expect(third.count == 1)
    #expect(third.first?.modes == readOnly)
    #expect(Set(handles(first + second + third)) == [1, 2, 3])
    #expect(t.recordCount(of: itemX) == 0)
}

@Test func closeLeavesExactlyTheKeptModesNotMore() {
    // RW (older) and R (newer), keep=read. Removing R would leave read|write,
    // which contains the kept read but is not equal to it; only removing RW
    // leaves exactly read, so RW goes although R is newer.
    var t = table([record(1, procA, readWrite), record(2, procA, readOnly)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly)

    #expect(handles(retired) == [1])
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 2)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write) == nil)
}

@Test func twoReadOnlyIdentitiesCloseRetiresTheRecordOfTheClosingIdentity() {
    // Both records qualify (either removal leaves read); the closing
    // caller's own record is the one retired, even though B's is newer.
    var t = table([record(1, procA, readOnly), record(2, procB, readOnly)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly)

    #expect(handles(retired) == [1])
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .read)?.handle == 2)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read) == nil)
}

@Test func closeRetiresAQualifyingRecordOfTheClosingIdentityBeforeOneOfAnother() {
    // B (older) and A (newer) both read-write; B closes keeping read|write.
    var t = table([record(1, procB, readWrite), record(2, procA, readWrite)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procB, keeping: readWrite)

    #expect(handles(retired) == [1])
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .write)?.handle == 2)
}

@Test func closeKeepingNothingRetiresTheRecordsOfEveryIdentityWithTheirRegisteredPids() {
    var t = table([record(1, procA, readOnly), record(2, procB, readWrite), record(3, procA, writeOnly)])
    #expect(t.recordCount(of: itemX) == 3)

    let retired = t.retireOnClose(of: itemX, closingIdentity: procB, keeping: keepNothing)

    #expect(Set(handles(retired)) == [1, 2, 3])
    #expect(retired.count == 3)
    for rec in retired {
        #expect(rec.registeredPid == registeredPid(rec.identity))
    }
    #expect(t.recordCount(of: itemX) == 0)
    #expect(t.isEmpty)
}

@Test func closeRetiresAnotherIdentitysQualifyingRecordWhenNoneOfTheClosersQualifies() {
    // B holds a record, but removing it would leave read only, not the kept
    // read|write. The kept modes bind before the closer preference, so A's
    // read-only record goes and B keeps its read-write record.
    var t = table([record(1, procA, readOnly), record(2, procB, readWrite)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procB, keeping: readWrite)

    #expect(handles(retired) == [1])
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .write)?.handle == 2)
}

@Test func closeByAnIdentityWithoutRecordsRetiresARecordSatisfyingTheKeptModes() {
    // C holds nothing on the item. Keeping read|write, only A's read-only
    // record can go: removing B's read-write record would leave read only.
    var t = table([record(1, procA, readOnly), record(2, procB, readWrite)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procC, keeping: readWrite)

    #expect(handles(retired) == [1])
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .write)?.handle == 2)
}

@Test func closeWithNoQualifyingRecordStillRetiresExactlyOneRecordOfTheClosingIdentity() {
    // Both records are read-only, yet the close claims the item keeps
    // read|write: no removal can leave that union. One record still goes,
    // so the record count tracks FSKit's one close per open file
    // description, and it is the closing caller's (B's, the older one).
    var t = table([record(1, procB, readOnly), record(2, procA, readOnly)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procB, keeping: readWrite)

    #expect(handles(retired) == [1])
    #expect(t.recordCount(of: itemX) == 1)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 2)
}

@Test func closeWithNoQualifyingRecordAndNoRecordOfTheClosingIdentityRetiresExactlyOne() {
    var t = table([record(1, procA, readOnly), record(2, procB, readOnly)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procC, keeping: readWrite)

    #expect(retired.count == 1)
    #expect(t.recordCount(of: itemX) == 1)
}

@Test func closeOfTheOnlyRecordKeepingModesStillRetiresIt() {
    // The kernel claims a kept mode but the item has one record: removing it
    // cannot leave that union, so the fallback retires it.
    var t = table([record(1, procA, readOnly)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly)

    #expect(handles(retired) == [1])
    #expect(t.recordCount(of: itemX) == 0)
    // The item's last record is gone, so the table holds no open record.
    #expect(t.isEmpty)
}

@Test func closeAmongEqualCandidatesRetiresTheNewest() {
    // Documented tie-break: among the records the rule leaves to choose
    // from, the most recently added.
    var t = table([record(1, procA, readOnly), record(2, procA, readOnly)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly)

    #expect(handles(retired) == [2])
}

@Test func recordWithNoModesServesNoIOAndIsRetiredFirstByAClose() {
    // An open that requested no mode still gets a record (one per openItem),
    // but it allows neither a read nor a write, and it adds nothing to the
    // item's modes: a close keeping read retires it, not the read record.
    let newestHasNoModes = table([record(1, procA, readOnly), record(2, procA, [])])
    #expect(newestHasNoModes.recordCount(of: itemX) == 2)
    #expect(newestHasNoModes.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 1)
    #expect(newestHasNoModes.selectRecord(for: itemX, identity: procA, needing: .write) == nil)

    var t = table([record(1, procA, []), record(2, procA, readOnly)])

    let first = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly)
    #expect(handles(first) == [1])
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 2)

    let last = t.retireOnClose(of: itemX, closingIdentity: procA, keeping: keepNothing)
    #expect(handles(last) == [2])
    #expect(t.isEmpty)
}

// MARK: - Close with no closing identity (§ Caller Identity)

@Test func closeWithNoClosingIdentityRetiresAQualifyingRecordWithoutPreferringAnyIdentity() {
    // A's read-only record is older than B's. With A closing, A's record
    // goes; with no closing identity, the newest qualifying record (B's)
    // goes: the kept modes and the tie-break decide, no identity does.
    var withCloser = table([record(1, procA, readOnly), record(2, procB, readOnly)])
    #expect(handles(withCloser.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly)) == [1])

    var withoutCloser = table([record(1, procA, readOnly), record(2, procB, readOnly)])
    let retired = withoutCloser.retireOnClose(of: itemX, closingIdentity: nil, keeping: readOnly)
    #expect(retired == [record(2, procB, readOnly)])
    #expect(withoutCloser.recordCount(of: itemX) == 1)
    #expect(withoutCloser.selectRecord(for: itemX, identity: procA, needing: .read)?.handle == 1)
}

@Test func closeWithNoClosingIdentityStillAppliesTheKeptModes() {
    // Keeping read|write, only A's read-only record qualifies, though B's
    // record is newer.
    var t = table([record(1, procA, readOnly), record(2, procB, readWrite)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: nil, keeping: readWrite)

    #expect(handles(retired) == [1])
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .write)?.handle == 2)
}

@Test func closeWithNoClosingIdentityAndNoQualifyingRecordRetiresExactlyOne() {
    var t = table([record(1, procA, readOnly), record(2, procB, readOnly)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: nil, keeping: readWrite)

    #expect(handles(retired) == [2])
    #expect(t.recordCount(of: itemX) == 1)
}

@Test func finalCloseWithNoClosingIdentityRetiresEveryRecord() {
    var t = table([record(1, procA, readOnly), record(2, procB, readWrite)])

    let retired = t.retireOnClose(of: itemX, closingIdentity: nil, keeping: keepNothing)

    #expect(retired == [record(1, procA, readOnly), record(2, procB, readWrite)])
    #expect(t.isEmpty)
}

@Test func closeOfAnItemWithoutRecordsRetiresNothing() {
    var t = OpenRecordTable()

    #expect(t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly).isEmpty)
    #expect(t.retireOnClose(of: itemX, closingIdentity: procA, keeping: keepNothing).isEmpty)
    #expect(t.isEmpty)
}

// MARK: - Retire all (reclaim, removal)

@Test func retireAllReturnsEveryRecordOfTheItemAndLeavesOtherItemsUntouched() {
    var t = table([record(1, procA, readOnly), record(2, procB, readWrite)])
    t.add(record(3, procA, readWrite), to: itemY)
    #expect(t.recordCount(of: itemX) == 2)
    #expect(t.recordCount(of: itemY) == 1)

    let retired = t.retireAll(of: itemX)

    #expect(Set(handles(retired)) == [1, 2])
    #expect(retired.count == 2)
    for rec in retired {
        #expect(rec.registeredPid == registeredPid(rec.identity))
    }
    #expect(t.recordCount(of: itemX) == 0)
    #expect(t.records(of: itemY) == [record(3, procA, readWrite)])
    #expect(t.retireAll(of: itemX).isEmpty)
}

// MARK: - Negative control: items are independent

@Test func operationsOnOneItemNeverTouchAnother() {
    var t = OpenRecordTable()
    let bystander = [record(10, procA, readOnly), record(11, procB, readWrite)]
    for rec in bystander {
        t.add(rec, to: itemY)
    }

    // A record on X does not serve Y, and Y's records do not serve X.
    t.add(record(1, procC, readWrite), to: itemX)
    #expect(t.selectRecord(for: itemY, identity: procC, needing: .read) == nil)
    #expect(t.selectRecord(for: itemX, identity: procA, needing: .read) == nil)
    #expect(t.selectRecord(for: itemX, identity: procB, needing: .write) == nil)

    // Every kind of retirement on X.
    t.add(record(2, procA, readOnly), to: itemX)
    #expect(t.recordCount(of: itemX) == 2)
    #expect(handles(t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readWrite)) == [2])
    #expect(handles(t.retireOnClose(of: itemX, closingIdentity: procB, keeping: keepNothing)) == [1])
    t.add(record(3, procA, readWrite), to: itemX)
    #expect(handles(t.retireAll(of: itemX)) == [3])
    // Closing an X that has no records left must not reach into Y.
    #expect(t.retireOnClose(of: itemX, closingIdentity: procA, keeping: readOnly).isEmpty)

    #expect(t.records(of: itemY) == bystander)
    #expect(t.selectRecord(for: itemY, identity: procB, needing: .write)?.handle == 11)
    #expect(t.recordCount(of: itemX) == 0)
}
