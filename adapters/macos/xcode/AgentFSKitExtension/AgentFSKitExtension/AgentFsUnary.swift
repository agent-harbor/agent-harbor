//
//  AgentFsUnary.swift
//  AgentFSKitExtension
//
//  Created by AgentFS on 2025-01-22.
//

import Foundation
import FSKit
import os

// Functions from AgentFSBridge.c are linked directly
@_silgen_name("agentfs_bridge_core_create")
func agentfs_bridge_core_create() -> UnsafeMutableRawPointer?

@_silgen_name("agentfs_bridge_core_destroy")
func agentfs_bridge_core_destroy(_ core: UnsafeMutableRawPointer?)

@available(macOS 15.4, *)
final class AgentFsUnary: FSUnaryFileSystem, FSUnaryFileSystemOperations {

    private let logger = Logger(subsystem: "com.agentharbor.AgentHarborFS", category: "AgentFsUnary")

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

    func loadResource(
        resource: FSResource,
        options: FSTaskOptions,
        replyHandler: @escaping (FSVolume?, (any Error)?) -> Void
    ) {
        containerStatus = .ready
        logger.debug("loadResource: \(resource, privacy: .public)")

        // Each mount gets its own FsCore instance.  The volume takes
        // ownership of the handle and destroys it in deinit.
        let coreHandle = agentfs_bridge_core_create()

        if coreHandle == nil {
            logger.error("Failed to create AgentFS core instance")
            replyHandler(nil, NSError(domain: "AgentHarborFS", code: -1, userInfo: [NSLocalizedDescriptionKey: "Failed to initialize filesystem core"]))
            return
        }

        logger.info("AgentFS core initialized successfully")

        // Choose volume type based on resource:
        // - FSBlockDeviceResource → AgentFsVolumeOffloaded (kernel-offloaded I/O)
        // - Other → AgentFsVolume (user-space ReadWriteOperations)
        let volume: AgentFsVolume
        if let blockDevice = resource as? FSBlockDeviceResource {
            logger.info("Block device detected (\(blockDevice.bsdName, privacy: .public)) — using kernel-offloaded I/O")
            volume = AgentFsVolumeOffloaded(resource: resource, coreHandle: coreHandle)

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
        } else {
            logger.info("Non-block-device resource — using user-space I/O")
            volume = AgentFsVolume(resource: resource, coreHandle: coreHandle)
        }
        replyHandler(volume, nil)
    }

    func unloadResource(
        resource: FSResource,
        options: FSTaskOptions,
        replyHandler reply: @escaping ((any Error)?) -> Void
    ) {
        logger.debug("unloadResource: \(resource, privacy: .public)")
        // Core handle cleanup is handled by AgentFsVolume.deinit
        logger.info("Container marked as unloaded")
        reply(nil)
    }

    func didFinishLoading() {
        logger.debug("didFinishLoading")
    }
}
