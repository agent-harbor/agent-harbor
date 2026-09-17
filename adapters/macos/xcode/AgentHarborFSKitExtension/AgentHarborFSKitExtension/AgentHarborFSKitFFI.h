/*
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// AgentHarborFSKitFFI.h
// Bridging header for AgentHarborFS Rust FFI functions

#ifndef AGENTHARBORFSKITFFI_H
#define AGENTHARBORFSKITFFI_H

#include <stdint.h>
#include <stddef.h>

// Core lifecycle functions
void* agentharborfs_bridge_core_create(void);
void agentharborfs_bridge_core_destroy(void* core);

// Error handling
size_t agentharborfs_bridge_get_error_message(char* buffer, size_t buffer_size);

// File system operations
int agentharborfs_bridge_statfs(void* core, char* buffer, size_t buffer_size);
int agentharborfs_bridge_getattr(void* core, const char* path, char* buffer, size_t buffer_size);
int agentharborfs_bridge_mkdir(void* core, uint32_t pid, const char* path, uint32_t mode);
int agentharborfs_bridge_readdir(void* core, const char* path, char* buffer, size_t buffer_size, size_t* out_len);
int agentharborfs_bridge_open(void* core, uint32_t pid, const char* path, const char* options, uint64_t* handle);
int agentharborfs_bridge_open_by_id(void* core, uint32_t pid, uint64_t node_id, const char* options, uint64_t* handle);
int agentharborfs_bridge_read(void* core, uint32_t pid, uint64_t handle, uint64_t offset, void* buffer, uint32_t length, uint32_t* bytes_read);
int agentharborfs_bridge_write(void* core, uint32_t pid, uint64_t handle, uint64_t offset, const void* buffer, uint32_t length, uint32_t* bytes_written);
int agentharborfs_bridge_close(void* core, uint32_t pid, uint64_t handle);
int agentharborfs_bridge_rename(void* core, const char* old_path, const char* new_path);
int agentharborfs_bridge_set_times(void* core, const char* path, int64_t atime, int64_t mtime, int64_t ctime, int64_t birthtime);
int agentharborfs_bridge_set_mode(void* core, const char* path, uint32_t mode);
int agentharborfs_bridge_set_owner(void* core, const char* path, uint32_t uid, uint32_t gid);

// Control plane operations
int agentharborfs_bridge_snapshot_create(void* core, const char* name, char* snapshot_id, size_t snapshot_id_size);
int agentharborfs_bridge_branch_create(void* core, const char* snapshot_id, const char* branch_name, char* branch_id, size_t branch_id_size);
int agentharborfs_bridge_bind_process(void* core, const char* branch_id);

// Resolve IDs
int af_resolve_id(uint64_t fs, const char* path, uint64_t* out_node_id, uint64_t* out_parent_id);
int agentharborfs_bridge_create_child_by_id(void* core, uint64_t parent_id, const uint8_t* name_ptr, size_t name_len, uint32_t item_type, uint32_t mode, uint64_t* out_node_id);

// Xattr
int agentharborfs_bridge_xattr_get(void* core, const char* path, const char* name, void* buffer, size_t buffer_size, size_t* out_len);
int agentharborfs_bridge_xattr_set(void* core, const char* path, const char* name, const void* value, size_t value_len);
int agentharborfs_bridge_xattr_list(void* core, const char* path, void* buffer, size_t buffer_size, size_t* out_len);
int af_control_request(uint64_t fs, const uint8_t* request_data, size_t request_len, uint8_t* response_data, size_t response_max_len, size_t* response_actual_len);
int af_set_overlay_root(uint64_t fs, const char* lower_root);
int af_set_backstore(uint64_t fs, const char* device_path, uint64_t block_size);
int af_set_backstore_create(uint64_t fs, uint64_t capacity_bytes, uint64_t block_size);
int af_set_backstore_create_in_dir(uint64_t fs, uint64_t capacity_bytes, uint64_t block_size, const char* backing_dir);

#endif // AGENTHARBORFSKITFFI_H
