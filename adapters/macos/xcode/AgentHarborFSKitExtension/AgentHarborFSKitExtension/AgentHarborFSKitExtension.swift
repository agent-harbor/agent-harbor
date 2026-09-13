//
//  AgentHarborFSKitExtension.swift
//  AgentHarborFSKitExtension
//
//  Created by AgentHarborFS on 2025-01-22.
//

import Foundation
import FSKit

// AgentHarborFS FFI functions
@_silgen_name("af_fs_create")
func af_fs_create(_ config_json: UnsafePointer<CChar>?, _ out_fs: UnsafeMutablePointer<UInt64>?) -> Int32

@_silgen_name("af_fs_destroy")
func af_fs_destroy(_ fs: UInt64) -> Int32

@_silgen_name("af_snapshot_create")
func af_snapshot_create(_ fs: UInt64, _ name: UnsafePointer<CChar>?, _ out_id: UnsafeMutablePointer<UInt8>?) -> Int32

@_silgen_name("af_branch_create_from_snapshot")
func af_branch_create_from_snapshot(_ fs: UInt64, _ snap: UnsafePointer<UInt8>?, _ name: UnsafePointer<CChar>?, _ out_id: UnsafeMutablePointer<UInt8>?) -> Int32

// NOTE: af_bind_process_to_branch is for interpose mode only
// FSKit uses branch directories instead of process binding
// @_silgen_name("af_bind_process_to_branch")
// func af_bind_process_to_branch(_ fs: UInt64, _ branch: UnsafePointer<UInt8>?) -> Int32

@available(macOS 15.4, *)
@main
struct AgentHarborFSKitExtension : UnaryFileSystemExtension {

    let fileSystem: AgentHarborFsUnary = AgentHarborFsUnary()
}
