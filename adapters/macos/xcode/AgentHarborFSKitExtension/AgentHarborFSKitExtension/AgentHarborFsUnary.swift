//
//  AgentHarborFsUnary.swift
//  AgentHarborFSKitExtension
//
//  Created by AgentHarborFS on 2025-01-22.
//

import Foundation
import FSKit
import os

// Functions from AgentHarborFSBridge.c are linked directly
@_silgen_name("agentharborfs_bridge_core_create")
func agentharborfs_bridge_core_create() -> UnsafeMutableRawPointer?

@_silgen_name("agentharborfs_bridge_core_destroy")
func agentharborfs_bridge_core_destroy(_ core: UnsafeMutableRawPointer?)

/// Magic marker written at offset 0 of a backing image to opt the mount out of
/// kernel-offloaded I/O. When this marker is present, `loadResource` uses the
/// user-space `AgentHarborFsVolume` (no `FSVolumeKernelOffloadedIOOperations`
/// conformance) and skips `af_init_device_allocator`, so the FsCore keeps its
/// default `InMemoryBackend` and content lives in process memory rather than
/// being routed through `blockmapFile` / `DeviceAllocatorBackend`.
///
/// Why a disk magic marker rather than a mount option:
/// `mount -F` on macOS rejects extra arguments (the only supported mount-time
/// flags for `FSUnaryFileSystem` are `-f` and `--rdonly` per Apple's docs), so
/// custom mount options aren't reachable via the standard CLI. The marker is
/// written by `scripts/create-test-filesystems.sh` for the InMemory test
/// mount only; the BumpAllocator mount has no marker and keeps the
/// kernel-offloaded path.
private let inMemoryBackstoreMarker: [UInt8] = Array("AGENTHARBORFS_MARKER_INMEMORY".utf8)

@available(macOS 15.4, *)
final class AgentHarborFsUnary: FSUnaryFileSystem, FSUnaryFileSystemOperations {

    private let logger = Logger(subsystem: "com.agentharbor.AgentHarborFS", category: "AgentHarborFsUnary")

    func probeResource(
        resource: FSResource,
        replyHandler: @escaping (FSProbeResult?, (any Error)?) -> Void
    ) {
        logger.debug("probeResource: \(resource, privacy: .public)")

        // Each mount gets a unique container ID so FSKit treats separate
        // backing devices as independent containers.  This allows multiple
        // simultaneous mounts (e.g. InMemory + BumpAllocator).
        replyHandler(
            FSProbeResult.usable(
                name: "AgentHarborFS",
                containerID: FSContainerIdentifier(uuid: UUID())
            ),
            nil
        )
    }

    /// Reads the first sector of `device` and returns true iff it begins with
    /// the InMemory backstore marker. Any I/O failure is treated as "no
    /// marker" so the default offloaded path remains the safe behavior.
    private func hasInMemoryMarker(_ device: FSBlockDeviceResource) -> Bool {
        let needed = inMemoryBackstoreMarker.count
        let bufLen = max(needed, Int(device.blockSize))
        var buffer = [UInt8](repeating: 0, count: bufLen)
        do {
            let read = try buffer.withUnsafeMutableBufferPointer { bp -> Int in
                let raw = UnsafeMutableRawBufferPointer(bp)
                return try device.read(into: raw, startingAt: 0, length: bufLen)
            }
            if read < needed { return false }
            return Array(buffer.prefix(needed)) == inMemoryBackstoreMarker
        } catch {
            logger.warning("hasInMemoryMarker: read failed: \(String(describing: error), privacy: .public)")
            return false
        }
    }

    func loadResource(
        resource: FSResource,
        options: FSTaskOptions,
        replyHandler: @escaping (FSVolume?, (any Error)?) -> Void
    ) {
        containerStatus = .ready
        logger.debug("loadResource: \(resource, privacy: .public)")

        // Each mount gets its own FsCore instance.  The volume takes
        // ownership of the handle and destroys it in deinit.
        let coreHandle = agentharborfs_bridge_core_create()

        if coreHandle == nil {
            logger.error("Failed to create AgentHarborFS core instance")
            replyHandler(nil, NSError(domain: "AgentHarborFS", code: -1, userInfo: [NSLocalizedDescriptionKey: "Failed to initialize filesystem core"]))
            return
        }

        logger.info("AgentHarborFS core initialized successfully")

        // Choose volume type based on resource and an on-disk marker:
        // - FSBlockDeviceResource WITHOUT marker → AgentHarborFsVolumeOffloaded
        //   (kernel-offloaded I/O backed by DeviceAllocator or, post-xattr,
        //   BumpAllocator). This is the production path.
        // - FSBlockDeviceResource WITH InMemory marker → AgentHarborFsVolume
        //   (user-space ReadWriteOperations). The default InMemoryBackend stays
        //   in place; `af_init_device_allocator` is intentionally NOT called.
        // - Any other resource → AgentHarborFsVolume.
        let volume: AgentHarborFsVolume
        if let blockDevice = resource as? FSBlockDeviceResource {
            if hasInMemoryMarker(blockDevice) {
                logger.info("Block device with InMemory marker (\(blockDevice.bsdName, privacy: .public)) — using user-space I/O, default InMemory backstore")
                volume = AgentHarborFsVolume(resource: resource, coreHandle: coreHandle)

                // Size the InMemory backstore to the volume the user actually
                // created. The block device's geometry is the only statement of
                // that intent available here, and it is what `statfs` reports,
                // so deriving the enforced ceiling from the same number keeps
                // "space the volume advertises" and "space the core will hand
                // out" identical by construction.
                //
                // Without this the core kept a default ceiling unrelated to the
                // mount, and writes failed with ENOSPC long before the volume
                // was full.
                let fsHandle = UInt64(UInt(bitPattern: coreHandle!))
                let deviceCapacity = UInt64(blockDevice.blockCount) * UInt64(blockDevice.blockSize)
                let rc = af_set_memory_limit(fsHandle, deviceCapacity)
                if rc != 0 {
                    // Not fatal: the core keeps its default ceiling, which may be
                    // larger or smaller than the volume. Log loudly because the
                    // symptom (premature ENOSPC, or overcommitting host memory)
                    // shows up far from here.
                    logger.error("Failed to set InMemory capacity to \(deviceCapacity) bytes (rc=\(rc)); the core's default ceiling applies and will not match this volume's advertised size")
                } else {
                    logger.info("InMemory backstore capacity set to \(deviceCapacity) bytes")
                }
            } else {
                logger.info("Block device detected (\(blockDevice.bsdName, privacy: .public)) — using kernel-offloaded I/O")
                volume = AgentHarborFsVolumeOffloaded(resource: resource, coreHandle: coreHandle)

                // Initialize the Rust DeviceAllocator with the block device's capacity.
                let fsHandle = UInt64(UInt(bitPattern: coreHandle!))
                let deviceCapacity = UInt64(blockDevice.blockCount) * UInt64(blockDevice.blockSize)
                let blockSize = UInt64(blockDevice.blockSize)
                let rc = af_init_device_allocator(fsHandle, deviceCapacity, blockSize)
                if rc != 0 {
                    logger.warning("Failed to initialize DeviceAllocator (rc=\(rc)), falling back to user-space I/O")
                } else {
                    logger.info("DeviceAllocator initialized: capacity=\(deviceCapacity), blockSize=\(blockSize)")
                }
            }
        } else {
            logger.info("Non-block-device resource — using user-space I/O")
            volume = AgentHarborFsVolume(resource: resource, coreHandle: coreHandle)
        }
        replyHandler(volume, nil)
    }

    func unloadResource(
        resource: FSResource,
        options: FSTaskOptions,
        replyHandler reply: @escaping ((any Error)?) -> Void
    ) {
        logger.debug("unloadResource: \(resource, privacy: .public)")
        // Core handle cleanup is handled by AgentHarborFsVolume.deinit
        logger.info("Container marked as unloaded")
        reply(nil)
    }

    func didFinishLoading() {
        logger.debug("didFinishLoading")
    }
}
