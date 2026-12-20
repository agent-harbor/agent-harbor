// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words pidversion

// Tests for `CallerResolution`, who an FSKit call runs as
// (specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md § Caller Identity and
// specs/AgentHarborFS/AgentHarborFS-Permissions.md § Terminology, SEC-984).
//
// Fake: `FakeCoreIdentity` answers the resolution's two questions to the core
// (register this identity; do you enforce permissions?) from a fixed table
// and counts how often each is asked. It is justified because those two
// closures are the resolution's whole interface to the core, the cases under
// test (a refused registration, a missing audit token) cannot be produced
// through FSKit in a unit test, and the real core's answers are covered
// elsewhere: `af_fs_enforces_permissions` by the FFI's Rust tests
// (crates/agentharborfs-ffi/src/c_api.rs), registration by the core's own.
//
// Every test that expects no caller also asserts what was (or was not)
// registered, and its positive twin runs the same inputs in the other mode.

import Testing

@testable import AgentHarborFSOpenRecords

// MARK: - Fixtures

private let tokenA = CallerProcessIdentity(pid: 501, pidVersion: 7, uid: 501, gid: 20)
private let extensionSelf = CallerProcessIdentity(pid: 90, pidVersion: 0, uid: 501, gid: 20)

/// The PID the fake core registers an identity as; distinct from the host
/// PID so a test can tell a registered PID from a raw one.
private func registeredPid(_ identity: CallerProcessIdentity) -> UInt32 {
    UInt32(identity.pid) + 9000
}

/// The core side of one resolution: which identities it refuses to register,
/// whether it enforces permissions, and what it was asked.
private final class FakeCoreIdentity {
    let enforces: Bool
    let refused: Set<CallerIdentityKey>
    private(set) var registrations: [CallerIdentityKey] = []
    private(set) var enforcementQueries = 0

    init(enforces: Bool, refusing refused: Set<CallerIdentityKey> = []) {
        self.enforces = enforces
        self.refused = refused
    }

    func resolution(token: CallerProcessIdentity?) -> CallerResolution {
        CallerResolution(
            token: token,
            extensionIdentity: extensionSelf,
            coreEnforcesPermissions: {
                self.enforcementQueries += 1
                return self.enforces
            },
            register: { identity in
                self.registrations.append(identity.key)
                return self.refused.contains(identity.key) ? nil : registeredPid(identity)
            }
        )
    }
}

// MARK: - A token the core registers

@Test(arguments: [true, false])
func registeredTokenResolvesToItsCallerInBothModes(enforcing: Bool) throws {
    let core = FakeCoreIdentity(enforces: enforcing)
    let caller = try #require(core.resolution(token: tokenA).resolve())
    #expect(caller == ResolvedCaller(identity: tokenA.key, registeredPid: registeredPid(tokenA)))
    #expect(core.registrations == [tokenA.key])
    // The setting matters only to a call with no caller identity.
    #expect(core.enforcementQueries == 0)
}

// MARK: - Enforcing: no caller identity is no caller

@Test func noTokenWhenEnforcingResolvesToNoCaller() {
    let core = FakeCoreIdentity(enforces: true)
    let resolution = core.resolution(token: nil)
    #expect(resolution.resolve() == nil)
    #expect(throws: NoCallerIdentity.self) { try resolution.requireCaller() }
    // The extension's identity is never registered or used in its place.
    #expect(core.registrations.isEmpty)
}

@Test func refusedTokenWhenEnforcingResolvesToNoCaller() {
    let core = FakeCoreIdentity(enforces: true, refusing: [tokenA.key])
    let resolution = core.resolution(token: tokenA)
    // Neither the token's raw host PID nor the extension's identity stands in.
    #expect(resolution.resolve() == nil)
    #expect(core.registrations == [tokenA.key])
    #expect(throws: NoCallerIdentity.self) { try resolution.requireCaller() }
}

// MARK: - Not enforcing: the extension's own identity

@Test func noTokenWhenNotEnforcingRunsAsTheRegisteredExtension() throws {
    let core = FakeCoreIdentity(enforces: false)
    let caller = try core.resolution(token: nil).requireCaller()
    #expect(caller == ResolvedCaller(identity: extensionSelf.key, registeredPid: registeredPid(extensionSelf)))
    #expect(core.registrations == [extensionSelf.key])
}

@Test func refusedTokenWhenNotEnforcingRunsAsTheRegisteredExtension() throws {
    let core = FakeCoreIdentity(enforces: false, refusing: [tokenA.key])
    let caller = try core.resolution(token: tokenA).requireCaller()
    #expect(caller == ResolvedCaller(identity: extensionSelf.key, registeredPid: registeredPid(extensionSelf)))
    #expect(core.registrations == [tokenA.key, extensionSelf.key])
}

@Test func refusedExtensionRegistrationWhenNotEnforcingResolvesToNoCaller() {
    // Never a PID the core has not registered, even for the extension itself.
    let core = FakeCoreIdentity(enforces: false, refusing: [tokenA.key, extensionSelf.key])
    let resolution = core.resolution(token: tokenA)
    #expect(resolution.resolve() == nil)
    #expect(core.registrations == [tokenA.key, extensionSelf.key])
    #expect(throws: NoCallerIdentity.self) { try resolution.requireCaller() }

    let noToken = FakeCoreIdentity(enforces: false, refusing: [extensionSelf.key])
    #expect(noToken.resolution(token: nil).resolve() == nil)
}

@Test(arguments: [true, false])
func coreSettingIsAskedOnceForACallWithNoIdentity(enforcing: Bool) {
    let core = FakeCoreIdentity(enforces: enforcing)
    _ = core.resolution(token: nil).resolve()
    #expect(core.enforcementQueries == 1)
}

// MARK: - The core query's answer

@Test func coreQueryAnswerZeroMeansNotEnforcingAndAnyOtherMeansEnforcing() {
    #expect(CallerResolution.coreEnforcesPermissions(queryAnswer: 0) == false)
    #expect(CallerResolution.coreEnforcesPermissions(queryAnswer: 1) == true)
    // The query's answer for an unknown core handle: refused, not run as the extension.
    #expect(CallerResolution.coreEnforcesPermissions(queryAnswer: -1) == true)
}

@Test func identityKeyIsPidAndPidVersion() {
    #expect(tokenA.key == CallerIdentityKey(pid: 501, pidVersion: 7))
    #expect(extensionSelf.key != tokenA.key)
}
