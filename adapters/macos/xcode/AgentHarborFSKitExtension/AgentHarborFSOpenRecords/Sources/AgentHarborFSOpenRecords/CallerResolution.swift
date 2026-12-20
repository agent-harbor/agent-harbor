// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words pidversion

// Who an FSKit call runs as: specs/AgentHarborFS/AgentHarborFS-FsKit-Adapter.md
// § Caller Identity, and the FSKit exception in
// specs/AgentHarborFS/AgentHarborFS-Permissions.md § Terminology (SEC-984).
//
// The decision takes four inputs: the identity read from the call's audit
// token (if any), whether the core registers it, whether the core enforces
// permissions, and the extension's own identity. It is kept here, apart from
// FSKit and the core's C API, so it is tested on its own; the volume supplies
// the audit token, the core registration and the core's answer.

/// A process identity: the caller identity an FSKit audit token carries, or
/// the extension's own.
public struct CallerProcessIdentity: Hashable, Sendable {
    /// The host PID (`pid_t`).
    public let pid: Int32
    /// The audit token's `pidversion`; it tells apart processes that reuse a PID.
    public let pidVersion: UInt32
    /// The effective user ID.
    public let uid: UInt32
    /// The effective group ID.
    public let gid: UInt32

    public init(pid: Int32, pidVersion: UInt32, uid: UInt32, gid: UInt32) {
        self.pid = pid
        self.pidVersion = pidVersion
        self.uid = uid
        self.gid = gid
    }

    /// The key the identity's open records and its core registration are
    /// kept under: `(pid, pidversion)`, so a later process that reuses the
    /// PID is a different caller.
    public var key: CallerIdentityKey {
        CallerIdentityKey(pid: pid, pidVersion: pidVersion)
    }
}

/// The caller an FSKit call runs as: the identity its open records are kept
/// under and the PID the core registered for that identity.
public struct ResolvedCaller: Hashable, Sendable {
    public let identity: CallerIdentityKey
    public let registeredPid: UInt32

    public init(identity: CallerIdentityKey, registeredPid: UInt32) {
        self.identity = identity
        self.registeredPid = registeredPid
    }
}

/// A call refused because no caller identity could be resolved for it while
/// the core enforces permissions. The volume answers it with `EPERM`.
public struct NoCallerIdentity: Error, Hashable, Sendable {
    public init() {}
}

/// The caller resolution of one FSKit call.
///
/// The rules, from § Caller Identity:
///
/// - A token whose identity the core registers: the call runs as that
///   identity, under the PID the core registered, whatever the core's
///   permission setting.
/// - No token, or a token the core refuses to register, is a call with no
///   caller identity:
///   - when the core enforces permissions, it resolves to no caller, and the
///     call fails with `EPERM`, creating and selecting no open record;
///   - when it does not, the call runs as the extension's own identity,
///     registered with the core. If the core refuses that registration too,
///     the call resolves to no caller: it never runs under a PID the core has
///     not registered (Permissions.md § Terminology).
///
/// The core's setting is asked through `coreEnforcesPermissions` only when
/// the call has no caller identity, and at most once per resolution; the
/// resolution keeps no copy of it.
public struct CallerResolution {
    /// The identity read from the call's audit token; nil when the call
    /// carries no token or the token cannot be read.
    public let token: CallerProcessIdentity?
    /// The extension process's own identity.
    public let extensionIdentity: CallerProcessIdentity
    /// Asks the core whether it enforces permissions.
    public let coreEnforcesPermissions: () -> Bool
    /// Registers an identity with the core and returns the registered PID,
    /// or nil when the core refuses the registration.
    public let register: (CallerProcessIdentity) -> UInt32?

    public init(
        token: CallerProcessIdentity?,
        extensionIdentity: CallerProcessIdentity,
        coreEnforcesPermissions: @escaping () -> Bool,
        register: @escaping (CallerProcessIdentity) -> UInt32?
    ) {
        self.token = token
        self.extensionIdentity = extensionIdentity
        self.coreEnforcesPermissions = coreEnforcesPermissions
        self.register = register
    }

    /// The caller the call runs as, or nil when it has none (see the type's
    /// rules).
    public func resolve() -> ResolvedCaller? {
        if let token, let registeredPid = register(token) {
            return ResolvedCaller(identity: token.key, registeredPid: registeredPid)
        }
        if coreEnforcesPermissions() {
            return nil
        }
        guard let registeredPid = register(extensionIdentity) else {
            return nil
        }
        return ResolvedCaller(identity: extensionIdentity.key, registeredPid: registeredPid)
    }

    /// The caller the call runs as; throws `NoCallerIdentity` when it has
    /// none. Every identity-dependent call but a close or a reclaim resolves
    /// its caller through this, so a call with no caller identity fails
    /// before it reaches the core.
    public func requireCaller() throws -> ResolvedCaller {
        guard let caller = resolve() else {
            throw NoCallerIdentity()
        }
        return caller
    }

    /// Read the answer of the core's `af_fs_enforces_permissions` query:
    /// 0 means the core does not enforce permissions, 1 that it does.
    ///
    /// Any other answer (the query's answer for an unknown core handle) is
    /// read as enforcing: without an answer the adapter cannot show that the
    /// exception for a non-enforcing core applies, so an identity-less call
    /// is refused rather than run as the extension.
    public static func coreEnforcesPermissions(queryAnswer: Int32) -> Bool {
        queryAnswer != 0
    }
}
