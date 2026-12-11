// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Parsing of `/proc/<pid>/maps` for memory mapping and symbol resolution.
//!
//! This module provides functionality to read and parse the memory mappings
//! from the Linux procfs filesystem. The `/proc/<pid>/maps` file shows all
//! memory regions mapped into the process's address space.
//!
//! # File Format
//!
//! Each line in `/proc/<pid>/maps` has the format:
//!
//! ```text
//! address           perms offset  dev   inode   pathname
//! 00400000-00401000 r-xp 00000000 08:01 123456  /path/to/binary
//! 7f1234560000-7f1234780000 r-xp 00000000 08:01 789012  /lib/x86_64-linux-gnu/libc.so.6
//! ```
//!
//! Key columns:
//! - `address`: Start and end addresses in hex (start-end)
//! - `perms`: Permissions (r=read, w=write, x=execute, p=private/s=shared)
//! - `offset`: Offset in the file
//! - `dev`: Device (major:minor)
//! - `inode`: Inode number
//! - `pathname`: Path to the mapped file (optional, may be empty or [heap], [stack], etc.)
//!
//! # Use Cases
//!
//! - Map addresses to module names (which library contains this code?)
//! - Identify executable regions
//! - Detect loaded shared libraries
//!
//! # References
//!
//! - `/proc/<pid>/maps`: <https://man7.org/linux/man-pages/man5/proc.5.html>

use super::error::StackSampleError;
use std::fs;

/// A memory mapping entry parsed from `/proc/<pid>/maps`.
///
/// This struct captures all information available in a single line
/// of the maps file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryMapping {
    /// Start address of the mapping.
    pub start: u64,

    /// End address of the mapping (exclusive).
    pub end: u64,

    /// Whether this region is readable.
    pub readable: bool,

    /// Whether this region is writable.
    pub writable: bool,

    /// Whether this region is executable.
    pub executable: bool,

    /// Whether this is a private mapping (vs shared).
    pub private: bool,

    /// Offset in the backing file.
    pub offset: u64,

    /// Device major number.
    pub dev_major: u8,

    /// Device minor number.
    pub dev_minor: u8,

    /// Inode number (0 for anonymous mappings).
    pub inode: u64,

    /// Pathname of the mapped file (may be empty).
    ///
    /// Common values:
    /// - Empty: anonymous mapping
    /// - `/path/to/file`: file-backed mapping
    /// - `[heap]`: process heap
    /// - `[stack]`: process stack
    /// - `[vdso]`: virtual dynamic shared object
    /// - `[vsyscall]`: virtual system call page
    pub pathname: String,
}

impl MemoryMapping {
    /// Returns the size of this mapping in bytes.
    pub fn size(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    /// Checks if the given address falls within this mapping.
    pub fn contains(&self, address: u64) -> bool {
        address >= self.start && address < self.end
    }

    /// Returns the module name for this mapping.
    ///
    /// This extracts the filename from the pathname, or returns
    /// the special name (like `[heap]`) if no file is mapped.
    ///
    /// # Returns
    ///
    /// - The filename portion of the path (e.g., `libc.so.6`)
    /// - The full pathname if it's a special mapping (starts with `[`)
    /// - `None` if the pathname is empty (anonymous mapping)
    pub fn module_name(&self) -> Option<&str> {
        if self.pathname.is_empty() {
            return None;
        }

        // Special mappings like [heap], [stack], [vdso] are returned as-is
        if self.pathname.starts_with('[') {
            return Some(&self.pathname);
        }

        // Extract the filename from the path
        self.pathname.rsplit('/').next().filter(|s| !s.is_empty())
    }

    /// Returns true if this is an executable code mapping.
    ///
    /// This typically identifies regions containing program code
    /// that could appear in a stack trace.
    pub fn is_code(&self) -> bool {
        self.executable && self.readable
    }
}

/// A collection of memory mappings for a process.
///
/// This struct provides efficient lookup of addresses to their
/// corresponding memory mappings.
#[derive(Debug, Clone)]
pub struct MemoryMap {
    /// All memory mappings, sorted by start address.
    mappings: Vec<MemoryMapping>,
}

impl MemoryMap {
    /// Creates a new memory map from a vector of mappings.
    ///
    /// The mappings are sorted by start address for efficient lookup.
    pub fn new(mut mappings: Vec<MemoryMapping>) -> Self {
        // Sort by start address for binary search
        mappings.sort_by_key(|m| m.start);
        Self { mappings }
    }

    /// Creates an empty memory map.
    pub fn empty() -> Self {
        Self {
            mappings: Vec::new(),
        }
    }

    /// Returns the number of mappings.
    pub fn len(&self) -> usize {
        self.mappings.len()
    }

    /// Returns true if there are no mappings.
    pub fn is_empty(&self) -> bool {
        self.mappings.is_empty()
    }

    /// Finds the mapping containing the given address.
    ///
    /// Uses binary search for efficient O(log n) lookup.
    ///
    /// # Arguments
    ///
    /// * `address` - The virtual address to look up
    ///
    /// # Returns
    ///
    /// The mapping containing the address, or `None` if not found.
    pub fn find(&self, address: u64) -> Option<&MemoryMapping> {
        // Binary search to find the potential mapping
        let idx = match self.mappings.binary_search_by_key(&address, |m| m.start) {
            Ok(i) => i,            // Exact match on start address
            Err(0) => return None, // Address is before all mappings
            Err(i) => i - 1,       // Check the previous mapping
        };

        let mapping = &self.mappings[idx];
        if mapping.contains(address) {
            Some(mapping)
        } else {
            None
        }
    }

    /// Returns the module name for an address.
    ///
    /// This is a convenience method that combines `find` and `module_name`.
    ///
    /// # Arguments
    ///
    /// * `address` - The virtual address to look up
    ///
    /// # Returns
    ///
    /// The module name if the address is in a named mapping.
    pub fn module_for_address(&self, address: u64) -> Option<&str> {
        self.find(address).and_then(|m| m.module_name())
    }

    /// Returns an iterator over all code (executable) mappings.
    pub fn code_mappings(&self) -> impl Iterator<Item = &MemoryMapping> {
        self.mappings.iter().filter(|m| m.is_code())
    }

    /// Returns an iterator over all mappings.
    pub fn iter(&self) -> impl Iterator<Item = &MemoryMapping> {
        self.mappings.iter()
    }
}

/// Reads and parses the memory mappings for a process.
///
/// This function reads `/proc/<pid>/maps` and returns a `MemoryMap`
/// that can be used to look up addresses to module names.
///
/// # Arguments
///
/// * `pid` - The process ID
///
/// # Returns
///
/// A `MemoryMap` containing all memory mappings for the process.
///
/// # Errors
///
/// - `StackSampleError::ProcessNotFound` - Process does not exist
/// - `StackSampleError::PermissionDenied` - Cannot read maps file
/// - `StackSampleError::IoError` - Other I/O errors
///
/// # Example
///
/// ```no_run
/// use ah_hang_diag::stack::linux::proc_maps::read_proc_maps;
///
/// let pid = std::process::id();
/// match read_proc_maps(pid) {
///     Ok(maps) => {
///         // Look up an address
///         if let Some(module) = maps.module_for_address(0x401000) {
///             // Found the module containing this address
///         }
///     }
///     Err(e) => {
///         // Handle error
///     }
/// }
/// ```
pub fn read_proc_maps(pid: u32) -> Result<MemoryMap, StackSampleError> {
    let path = format!("/proc/{}/maps", pid);
    let content = fs::read_to_string(&path)?;
    parse_proc_maps(&content)
}

/// Parses the content of a `/proc/<pid>/maps` file.
///
/// This function is separated from file I/O to enable testing with
/// synthetic map data.
///
/// # Arguments
///
/// * `content` - The raw content of the maps file
///
/// # Returns
///
/// A `MemoryMap` containing all parsed mappings.
pub fn parse_proc_maps(content: &str) -> Result<MemoryMap, StackSampleError> {
    let mut mappings = Vec::new();

    for line in content.lines() {
        let line = line.trim();

        if line.is_empty() {
            continue;
        }

        if let Some(mapping) = parse_maps_line(line) {
            mappings.push(mapping);
        }
        // Lines that don't parse are silently skipped
    }

    Ok(MemoryMap::new(mappings))
}

/// Parses a single line from `/proc/<pid>/maps`.
///
/// # Arguments
///
/// * `line` - A single line from the maps file
///
/// # Returns
///
/// The parsed mapping, or `None` if the line doesn't match the expected format.
fn parse_maps_line(line: &str) -> Option<MemoryMapping> {
    // Split into fields by whitespace
    let mut parts = line.split_whitespace();

    // Field 1: address range (start-end)
    let addr_range = parts.next()?;
    let mut addr_parts = addr_range.split('-');
    let start = u64::from_str_radix(addr_parts.next()?, 16).ok()?;
    let end = u64::from_str_radix(addr_parts.next()?, 16).ok()?;

    // Field 2: permissions (rwxp or rwxs)
    let perms = parts.next()?;
    if perms.len() < 4 {
        return None;
    }

    let perms_bytes = perms.as_bytes();
    let readable = perms_bytes.first() == Some(&b'r');
    let writable = perms_bytes.get(1) == Some(&b'w');
    let executable = perms_bytes.get(2) == Some(&b'x');
    let private = perms_bytes.get(3) == Some(&b'p');

    // Field 3: offset
    let offset_str = parts.next()?;
    let offset = u64::from_str_radix(offset_str, 16).ok()?;

    // Field 4: device (major:minor)
    let dev = parts.next()?;
    let mut dev_parts = dev.split(':');
    let dev_major = u8::from_str_radix(dev_parts.next()?, 16).unwrap_or(0);
    let dev_minor = u8::from_str_radix(dev_parts.next()?, 16).unwrap_or(0);

    // Field 5: inode
    let inode_str = parts.next()?;
    let inode = inode_str.parse::<u64>().unwrap_or(0);

    // Field 6: pathname (optional, rest of line)
    // Collect remaining parts as the pathname (may contain spaces)
    let pathname: String = parts.collect::<Vec<_>>().join(" ");

    Some(MemoryMapping {
        start,
        end,
        readable,
        writable,
        executable,
        private,
        offset,
        dev_major,
        dev_minor,
        inode,
        pathname,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Example /proc/pid/maps content
    const EXAMPLE_MAPS: &str = r#"00400000-00401000 r-xp 00000000 08:01 123456 /usr/bin/example
00601000-00602000 r--p 00001000 08:01 123456 /usr/bin/example
00602000-00603000 rw-p 00002000 08:01 123456 /usr/bin/example
7f8000000000-7f8000200000 r-xp 00000000 08:01 789012 /lib/x86_64-linux-gnu/libc.so.6
7f8000200000-7f8000400000 ---p 00200000 08:01 789012 /lib/x86_64-linux-gnu/libc.so.6
7f8000400000-7f8000404000 r--p 00200000 08:01 789012 /lib/x86_64-linux-gnu/libc.so.6
7f8000404000-7f8000406000 rw-p 00204000 08:01 789012 /lib/x86_64-linux-gnu/libc.so.6
7ffd00000000-7ffd00021000 rw-p 00000000 00:00 0 [stack]
7ffd00100000-7ffd00102000 r--p 00000000 00:00 0 [vvar]
7ffd00102000-7ffd00104000 r-xp 00000000 00:00 0 [vdso]
"#;

    #[test]
    fn test_parse_proc_maps() {
        let result = parse_proc_maps(EXAMPLE_MAPS);
        assert!(result.is_ok());

        let maps = result.unwrap_or_else(|_| MemoryMap::empty());
        assert_eq!(maps.len(), 10);
    }

    #[test]
    fn test_parse_maps_line_executable() {
        let line = "00400000-00401000 r-xp 00000000 08:01 123456 /usr/bin/example";
        let mapping = parse_maps_line(line);

        assert!(mapping.is_some());
        let mapping = mapping.unwrap_or_else(|| panic!("Expected mapping"));

        assert_eq!(mapping.start, 0x00400000);
        assert_eq!(mapping.end, 0x00401000);
        assert!(mapping.readable);
        assert!(!mapping.writable);
        assert!(mapping.executable);
        assert!(mapping.private);
        assert_eq!(mapping.offset, 0);
        assert_eq!(mapping.dev_major, 0x08);
        assert_eq!(mapping.dev_minor, 0x01);
        assert_eq!(mapping.inode, 123456);
        assert_eq!(mapping.pathname, "/usr/bin/example");
    }

    #[test]
    fn test_parse_maps_line_stack() {
        let line = "7ffd00000000-7ffd00021000 rw-p 00000000 00:00 0 [stack]";
        let mapping = parse_maps_line(line);

        assert!(mapping.is_some());
        let mapping = mapping.unwrap_or_else(|| panic!("Expected mapping"));

        assert!(mapping.readable);
        assert!(mapping.writable);
        assert!(!mapping.executable);
        assert_eq!(mapping.pathname, "[stack]");
    }

    #[test]
    fn test_parse_maps_line_anonymous() {
        let line = "7f8000000000-7f8000001000 rw-p 00000000 00:00 0";
        let mapping = parse_maps_line(line);

        assert!(mapping.is_some());
        let mapping = mapping.unwrap_or_else(|| panic!("Expected mapping"));

        assert!(mapping.pathname.is_empty());
        assert!(mapping.module_name().is_none());
    }

    #[test]
    fn test_parse_maps_line_invalid() {
        assert!(parse_maps_line("").is_none());
        assert!(parse_maps_line("garbage").is_none());
        assert!(parse_maps_line("00400000 r-xp").is_none()); // Missing end address
    }

    #[test]
    fn test_memory_mapping_contains() {
        let mapping = MemoryMapping {
            start: 0x1000,
            end: 0x2000,
            readable: true,
            writable: false,
            executable: true,
            private: true,
            offset: 0,
            dev_major: 0,
            dev_minor: 0,
            inode: 0,
            pathname: String::new(),
        };

        assert!(mapping.contains(0x1000)); // Start is inclusive
        assert!(mapping.contains(0x1500));
        assert!(mapping.contains(0x1fff));
        assert!(!mapping.contains(0x2000)); // End is exclusive
        assert!(!mapping.contains(0x0fff));
        assert!(!mapping.contains(0x3000));
    }

    #[test]
    fn test_memory_mapping_size() {
        let mapping = MemoryMapping {
            start: 0x1000,
            end: 0x2000,
            readable: true,
            writable: false,
            executable: false,
            private: true,
            offset: 0,
            dev_major: 0,
            dev_minor: 0,
            inode: 0,
            pathname: String::new(),
        };

        assert_eq!(mapping.size(), 0x1000);
    }

    #[test]
    fn test_memory_mapping_module_name() {
        // Regular file path
        let file_mapping = MemoryMapping {
            start: 0,
            end: 0,
            readable: true,
            writable: false,
            executable: true,
            private: true,
            offset: 0,
            dev_major: 0,
            dev_minor: 0,
            inode: 0,
            pathname: "/lib/x86_64-linux-gnu/libc.so.6".to_string(),
        };
        assert_eq!(file_mapping.module_name(), Some("libc.so.6"));

        // Special mapping
        let stack_mapping = MemoryMapping {
            start: 0,
            end: 0,
            readable: true,
            writable: true,
            executable: false,
            private: true,
            offset: 0,
            dev_major: 0,
            dev_minor: 0,
            inode: 0,
            pathname: "[stack]".to_string(),
        };
        assert_eq!(stack_mapping.module_name(), Some("[stack]"));

        // Anonymous mapping
        let anon_mapping = MemoryMapping {
            start: 0,
            end: 0,
            readable: true,
            writable: true,
            executable: false,
            private: true,
            offset: 0,
            dev_major: 0,
            dev_minor: 0,
            inode: 0,
            pathname: String::new(),
        };
        assert!(anon_mapping.module_name().is_none());
    }

    #[test]
    fn test_memory_mapping_is_code() {
        let code = MemoryMapping {
            start: 0,
            end: 0,
            readable: true,
            writable: false,
            executable: true,
            private: true,
            offset: 0,
            dev_major: 0,
            dev_minor: 0,
            inode: 0,
            pathname: String::new(),
        };
        assert!(code.is_code());

        let data = MemoryMapping {
            start: 0,
            end: 0,
            readable: true,
            writable: true,
            executable: false,
            private: true,
            offset: 0,
            dev_major: 0,
            dev_minor: 0,
            inode: 0,
            pathname: String::new(),
        };
        assert!(!data.is_code());
    }

    #[test]
    fn test_memory_map_find() {
        let maps = parse_proc_maps(EXAMPLE_MAPS).unwrap_or_else(|_| MemoryMap::empty());

        // Find address in executable region
        let mapping = maps.find(0x00400500);
        assert!(mapping.is_some());
        assert_eq!(
            mapping.map(|m| &m.pathname),
            Some(&"/usr/bin/example".to_string())
        );

        // Find address in libc
        let mapping = maps.find(0x7f8000100000);
        assert!(mapping.is_some());
        let pathname = mapping.map(|m| m.pathname.as_str());
        assert!(pathname.is_some());
        assert!(pathname.unwrap_or("").contains("libc"));

        // Address before all mappings
        assert!(maps.find(0x00100000).is_none());

        // Address in gap between mappings
        // (between example and libc regions)
        assert!(maps.find(0x01000000).is_none());
    }

    #[test]
    fn test_memory_map_module_for_address() {
        let maps = parse_proc_maps(EXAMPLE_MAPS).unwrap_or_else(|_| MemoryMap::empty());

        // Module name for executable
        assert_eq!(maps.module_for_address(0x00400500), Some("example"));

        // Module name for libc
        assert_eq!(maps.module_for_address(0x7f8000100000), Some("libc.so.6"));

        // Module name for stack
        assert_eq!(maps.module_for_address(0x7ffd00010000), Some("[stack]"));

        // Module name for vdso
        assert_eq!(maps.module_for_address(0x7ffd00102500), Some("[vdso]"));

        // Unknown address
        assert!(maps.module_for_address(0x00100000).is_none());
    }

    #[test]
    fn test_memory_map_code_mappings() {
        let maps = parse_proc_maps(EXAMPLE_MAPS).unwrap_or_else(|_| MemoryMap::empty());

        let code_count = maps.code_mappings().count();

        // Should include executable regions: example (1), libc (1), vdso (1)
        assert!(code_count >= 3);
    }

    #[test]
    fn test_memory_map_empty() {
        let maps = MemoryMap::empty();
        assert!(maps.is_empty());
        assert_eq!(maps.len(), 0);
        assert!(maps.find(0x1000).is_none());
    }

    #[test]
    fn test_read_proc_maps_self() {
        // Try to read our own maps - should succeed
        let pid = std::process::id();
        let result = read_proc_maps(pid);

        assert!(result.is_ok());

        let maps = result.unwrap_or_else(|_| MemoryMap::empty());

        // Should have at least some mappings
        assert!(!maps.is_empty());

        // Should have at least one code mapping (our own executable)
        assert!(maps.code_mappings().count() > 0);
    }

    #[test]
    fn test_read_proc_maps_nonexistent() {
        // Use an unlikely PID
        let result = read_proc_maps(99999999);
        assert!(matches!(result, Err(StackSampleError::ProcessNotFound)));
    }

    /// The permissions column holds four flags: read, write, execute, then
    /// private or shared (module docs, "r=read, w=write, x=execute,
    /// p=private/s=shared"; proc(5)). A line whose permissions stop after
    /// three does not match the expected format, so `parse_maps_line` gives
    /// `None` and `parse_proc_maps` skips that line ("Lines that don't parse
    /// are silently skipped") while keeping the others.
    #[test]
    fn test_parse_proc_maps_skips_a_line_with_truncated_permissions() {
        let valid = "00400000-00401000 r-xp 00000000 08:01 123456 /usr/bin/example";
        let truncated = "00601000-00602000 r-x 00001000 08:01 123456 /usr/bin/example";
        assert!(parse_maps_line(valid).is_some());
        assert!(parse_maps_line(truncated).is_none());

        let content = format!("{valid}\n{truncated}\n");
        let maps = parse_proc_maps(&content).unwrap_or_else(|_| MemoryMap::empty());
        assert_eq!(maps.len(), 1);
        assert!(maps.find(0x00400800).is_some());
        assert!(maps.find(0x00601500).is_none());
    }
}
