// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Tests for the core open options the FSKit volume derives from open modes
// (`OpenRecordModes.coreOpenOptionsJSON`) and for the modes a read and a write
// need (specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Open Records).
//
// The JSON is parsed back with Foundation's JSONSerialization, as the core
// parses it with serde_json, so a test fails on malformed JSON as well as on a
// wrong value. No mock stands in for anything: the tests run the real type.

import Foundation
import Testing

@testable import AgentHarborFSOpenRecords

/// The options object `modes` produce, parsed back into a dictionary.
private func parsedOptions(_ modes: OpenRecordModes) throws -> [String: Bool] {
    let data = Data(modes.coreOpenOptionsJSON.utf8)
    let object = try JSONSerialization.jsonObject(with: data)
    let dictionary = try #require(object as? [String: Any])
    return try dictionary.mapValues { try #require($0 as? Bool) }
}

@Test func readModesOpenAReadOnlyHandle() throws {
    #expect(try parsedOptions(.read) == ["read": true, "write": false, "create": false, "truncate": false])
}

@Test func writeModesOpenAWriteOnlyHandle() throws {
    #expect(try parsedOptions(.write) == ["read": false, "write": true, "create": false, "truncate": false])
}

@Test func readWriteModesOpenAReadWriteHandle() throws {
    #expect(try parsedOptions([.read, .write]) == ["read": true, "write": true, "create": false, "truncate": false])
}

@Test func noModesAndUnknownBitsGrantNoAccess() throws {
    let noAccess = ["read": false, "write": false, "create": false, "truncate": false]
    #expect(try parsedOptions([]) == noAccess)
    // A bit FSKit might add later grants nothing on its own and does not
    // disturb the bits it is combined with.
    #expect(try parsedOptions(OpenRecordModes(rawValue: 4)) == noAccess)
    #expect(try parsedOptions(OpenRecordModes(rawValue: 4 | 2))["write"] == true)
    #expect(try parsedOptions(OpenRecordModes(rawValue: 4 | 2))["read"] == false)
}

@Test func readNeedsReadAndWriteNeedsOnlyWrite() {
    #expect(OpenRecordModes.neededForRead == .read)
    #expect(OpenRecordModes.neededForWrite == .write)
}

@Test func neededModesSelectOnlyRecordsThatAllowTheOperation() {
    let item: OpenRecordTable.ItemKey = 0x30
    let caller = CallerIdentityKey(pid: 600, pidVersion: 1)
    var table = OpenRecordTable()
    table.add(OpenRecord(handle: 1, identity: caller, registeredPid: 9600, modes: .read), to: item)
    table.add(OpenRecord(handle: 2, identity: caller, registeredPid: 9600, modes: .write), to: item)

    // The write-only record serves a write and the read-only record a read,
    // never the other way round.
    #expect(table.selectRecord(for: item, identity: caller, needing: .neededForWrite)?.handle == 2)
    #expect(table.selectRecord(for: item, identity: caller, needing: .neededForRead)?.handle == 1)
}
