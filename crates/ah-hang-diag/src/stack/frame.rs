// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stack frame representation for hang diagnosis.
//!
//! This module defines the `StackFrame` struct which represents a single frame
//! in a process's call stack. Stack frames are collected during L2 diagnosis
//! to detect busy loops, deadlocks, and other blocking scenarios.
//!
//! # Fields
//!
//! Each stack frame captures:
//! - **address**: The instruction pointer address
//! - **symbol**: The demangled function name (if available)
//! - **module**: The shared library or executable containing the code
//! - **offset**: The offset within the function (for debugging)
//!
//! # Example
//!
//! ```
//! use ah_hang_diag::stack::StackFrame;
//!
//! let frame = StackFrame {
//!     address: 0x7fff12345678,
//!     symbol: Some("std::thread::park".to_string()),
//!     module: Some("libstd.so".to_string()),
//!     offset: Some(0x42),
//! };
//!
//! assert!(frame.has_symbol());
//! ```

#![deny(clippy::unwrap_used, clippy::expect_used)]

use serde::{Deserialize, Serialize};

/// A single frame in a call stack.
///
/// Represents one entry in a process's stack trace. Each frame corresponds
/// to a function call, from the current instruction pointer up to the
/// entry point of the thread.
///
/// Frames are collected during stack sampling and used for:
/// - Fingerprinting stacks for fast comparison
/// - Detecting stable (unchanging) call stacks indicative of hangs
/// - Computing similarity between stack samples
///
/// # Serialization
///
/// This struct derives `Serialize` and `Deserialize` for inclusion in
/// diagnostic evidence bundles and JSON reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StackFrame {
    /// The instruction pointer address for this frame.
    ///
    /// This is the virtual memory address of the instruction being executed
    /// (or about to be executed) at this stack level. For return addresses,
    /// this points to the instruction following the call.
    pub address: u64,

    /// The demangled symbol (function) name, if resolved.
    ///
    /// Symbol resolution may fail if:
    /// - Debug symbols are stripped from the binary
    /// - The address is in JIT-compiled code
    /// - The address is in dynamically generated trampolines
    ///
    /// When `None`, the frame can still be compared by address for
    /// fingerprinting purposes.
    pub symbol: Option<String>,

    /// The module (shared library or executable) containing this code.
    ///
    /// This helps identify which component of the program is executing.
    /// Common values include:
    /// - The main executable name
    /// - libc.so, libpthread.so (system libraries)
    /// - Application-specific shared libraries
    ///
    /// May be `None` if the module cannot be determined (e.g., for
    /// anonymous memory mappings or vDSO).
    pub module: Option<String>,

    /// The offset from the start of the function, if known.
    ///
    /// Combined with the symbol name, this can help identify exactly
    /// which instruction within a function is executing. Useful for
    /// debugging but not typically used in hang classification.
    pub offset: Option<u64>,
}

impl StackFrame {
    /// Creates a new stack frame with only an address.
    ///
    /// Use this when symbol resolution is not available or not needed.
    /// The frame can still participate in fingerprinting and comparison.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::StackFrame;
    ///
    /// let frame = StackFrame::from_address(0x12345678);
    /// assert_eq!(frame.address, 0x12345678);
    /// assert!(frame.symbol.is_none());
    /// ```
    pub fn from_address(address: u64) -> Self {
        Self {
            address,
            symbol: None,
            module: None,
            offset: None,
        }
    }

    /// Creates a new stack frame with address and symbol.
    ///
    /// This is the common case when symbol resolution succeeds.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::StackFrame;
    ///
    /// let frame = StackFrame::with_symbol(0x12345678, "my_function");
    /// assert_eq!(frame.symbol, Some("my_function".to_string()));
    /// ```
    pub fn with_symbol(address: u64, symbol: impl Into<String>) -> Self {
        Self {
            address,
            symbol: Some(symbol.into()),
            module: None,
            offset: None,
        }
    }

    /// Creates a builder for constructing a stack frame with all fields.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::StackFrame;
    ///
    /// let frame = StackFrame::builder(0x12345678)
    ///     .symbol("pthread_cond_wait")
    ///     .module("libpthread.so.0")
    ///     .offset(0x100)
    ///     .build();
    /// ```
    pub fn builder(address: u64) -> StackFrameBuilder {
        StackFrameBuilder::new(address)
    }

    /// Returns `true` if this frame has a resolved symbol name.
    pub fn has_symbol(&self) -> bool {
        self.symbol.is_some()
    }

    /// Returns `true` if this frame has module information.
    pub fn has_module(&self) -> bool {
        self.module.is_some()
    }

    /// Returns the symbol name or a hex address string if not available.
    ///
    /// Useful for display purposes when you need some identifier for the frame.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_hang_diag::stack::StackFrame;
    ///
    /// let resolved = StackFrame::with_symbol(0x1234, "foo");
    /// assert_eq!(resolved.symbol_or_address(), "foo");
    ///
    /// let unresolved = StackFrame::from_address(0x1234);
    /// assert_eq!(unresolved.symbol_or_address(), "0x1234");
    /// ```
    pub fn symbol_or_address(&self) -> String {
        match &self.symbol {
            Some(sym) => sym.clone(),
            None => format!("{:#x}", self.address),
        }
    }

    /// Checks if this frame appears to be a synchronization primitive.
    ///
    /// This is a heuristic based on common function names that indicate
    /// the thread is waiting on a lock, condition variable, or semaphore.
    ///
    /// Used during classification to detect potential deadlocks or contention.
    ///
    /// # Returns
    ///
    /// `true` if the symbol name suggests this is a synchronization wait,
    /// `false` otherwise (including when the symbol is not resolved).
    pub fn is_sync_primitive(&self) -> bool {
        let Some(sym) = &self.symbol else {
            return false;
        };

        let sym_lower = sym.to_lowercase();

        // Common synchronization function patterns
        sym_lower.contains("mutex")
            || sym_lower.contains("lock")
            || sym_lower.contains("cond_wait")
            || sym_lower.contains("condvar")
            || sym_lower.contains("semaphore")
            || sym_lower.contains("rwlock")
            || sym_lower.contains("futex")
            || sym_lower.contains("__lll_lock")
            || sym_lower.contains("pthread_join")
    }

    /// Checks if this frame appears to be a futex wait.
    ///
    /// Futex waits are low-level Linux synchronization primitives used by
    /// mutexes, condition variables, and other higher-level constructs.
    /// A process stuck in a futex wait with low CPU usage is likely
    /// deadlocked or waiting on a lock held by another process.
    ///
    /// # Returns
    ///
    /// `true` if the symbol name suggests a futex wait operation.
    pub fn is_futex_wait(&self) -> bool {
        let Some(sym) = &self.symbol else {
            return false;
        };

        let sym_lower = sym.to_lowercase();
        sym_lower.contains("futex") || sym_lower.contains("__lll_lock_wait")
    }
}

/// Builder for constructing `StackFrame` instances.
///
/// Provides a fluent API for setting optional fields.
#[derive(Debug, Clone)]
pub struct StackFrameBuilder {
    frame: StackFrame,
}

impl StackFrameBuilder {
    /// Creates a new builder with the given address.
    pub fn new(address: u64) -> Self {
        Self {
            frame: StackFrame {
                address,
                symbol: None,
                module: None,
                offset: None,
            },
        }
    }

    /// Sets the symbol name.
    pub fn symbol(mut self, symbol: impl Into<String>) -> Self {
        self.frame.symbol = Some(symbol.into());
        self
    }

    /// Sets the module name.
    pub fn module(mut self, module: impl Into<String>) -> Self {
        self.frame.module = Some(module.into());
        self
    }

    /// Sets the offset within the function.
    pub fn offset(mut self, offset: u64) -> Self {
        self.frame.offset = Some(offset);
        self
    }

    /// Builds the `StackFrame`.
    pub fn build(self) -> StackFrame {
        self.frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_from_address() {
        let frame = StackFrame::from_address(0xDEADBEEF);
        assert_eq!(frame.address, 0xDEADBEEF);
        assert!(frame.symbol.is_none());
        assert!(frame.module.is_none());
        assert!(frame.offset.is_none());
    }

    #[test]
    fn test_with_symbol() {
        let frame = StackFrame::with_symbol(0x1234, "test_function");
        assert_eq!(frame.address, 0x1234);
        assert_eq!(frame.symbol, Some("test_function".to_string()));
    }

    #[test]
    fn test_builder() {
        let frame = StackFrame::builder(0xCAFEBABE)
            .symbol("my_func")
            .module("mylib.so")
            .offset(0x42)
            .build();

        assert_eq!(frame.address, 0xCAFEBABE);
        assert_eq!(frame.symbol, Some("my_func".to_string()));
        assert_eq!(frame.module, Some("mylib.so".to_string()));
        assert_eq!(frame.offset, Some(0x42));
    }

    #[test]
    fn test_has_symbol() {
        let with_sym = StackFrame::with_symbol(0x1, "foo");
        let without_sym = StackFrame::from_address(0x1);

        assert!(with_sym.has_symbol());
        assert!(!without_sym.has_symbol());
    }

    #[test]
    fn test_has_module() {
        let with_mod = StackFrame::builder(0x1).module("test.so").build();
        let without_mod = StackFrame::from_address(0x1);

        assert!(with_mod.has_module());
        assert!(!without_mod.has_module());
    }

    #[test]
    fn test_symbol_or_address() {
        let resolved = StackFrame::with_symbol(0x1234, "foo_bar");
        assert_eq!(resolved.symbol_or_address(), "foo_bar");

        let unresolved = StackFrame::from_address(0x1234);
        assert_eq!(unresolved.symbol_or_address(), "0x1234");
    }

    #[test]
    fn test_is_sync_primitive() {
        // Positive cases
        let mutex = StackFrame::with_symbol(0x1, "pthread_mutex_lock");
        assert!(mutex.is_sync_primitive());

        let cond = StackFrame::with_symbol(0x1, "pthread_cond_wait");
        assert!(cond.is_sync_primitive());

        let futex = StackFrame::with_symbol(0x1, "__lll_lock_wait");
        assert!(futex.is_sync_primitive());

        let rwlock = StackFrame::with_symbol(0x1, "std::sync::rwlock::RwLock");
        assert!(rwlock.is_sync_primitive());

        // Negative cases
        let normal = StackFrame::with_symbol(0x1, "process_data");
        assert!(!normal.is_sync_primitive());

        let no_symbol = StackFrame::from_address(0x1);
        assert!(!no_symbol.is_sync_primitive());
    }

    #[test]
    fn test_is_futex_wait() {
        let futex = StackFrame::with_symbol(0x1, "futex_wait");
        assert!(futex.is_futex_wait());

        let lll = StackFrame::with_symbol(0x1, "__lll_lock_wait");
        assert!(lll.is_futex_wait());

        let normal = StackFrame::with_symbol(0x1, "read");
        assert!(!normal.is_futex_wait());

        let no_symbol = StackFrame::from_address(0x1);
        assert!(!no_symbol.is_futex_wait());
    }

    #[test]
    fn test_equality() {
        let frame1 =
            StackFrame::builder(0x1234).symbol("foo").module("bar.so").offset(0x10).build();

        let frame2 =
            StackFrame::builder(0x1234).symbol("foo").module("bar.so").offset(0x10).build();

        let frame3 = StackFrame::builder(0x1234).symbol("different").build();

        assert_eq!(frame1, frame2);
        assert_ne!(frame1, frame3);
    }

    #[test]
    fn test_hash_consistency() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let frame1 = StackFrame::with_symbol(0x1234, "test");
        let frame2 = StackFrame::with_symbol(0x1234, "test");

        let mut hasher1 = DefaultHasher::new();
        let mut hasher2 = DefaultHasher::new();

        frame1.hash(&mut hasher1);
        frame2.hash(&mut hasher2);

        assert_eq!(hasher1.finish(), hasher2.finish());
    }

    #[test]
    fn test_serialization() {
        let frame = StackFrame::builder(0xDEADBEEF)
            .symbol("my_function")
            .module("mylib.so")
            .offset(0x42)
            .build();

        let json = serde_json::to_string(&frame);
        assert!(json.is_ok());

        if let Ok(json_str) = json {
            let restored: Result<StackFrame, _> = serde_json::from_str(&json_str);
            assert!(restored.is_ok());
            if let Ok(restored_frame) = restored {
                assert_eq!(frame, restored_frame);
            }
        }
    }

    #[test]
    fn test_default() {
        let frame = StackFrame::default();
        assert_eq!(frame.address, 0);
        assert!(frame.symbol.is_none());
        assert!(frame.module.is_none());
        assert!(frame.offset.is_none());
    }

    /// `is_sync_primitive` is "a heuristic based on common function names
    /// that indicate the thread is waiting on a lock, condition variable, or
    /// semaphore", and each name counts on its own: a kernel spin lock whose
    /// symbol names only the lock, and a mutex spinning path whose symbol
    /// names only the mutex, both read as synchronization primitives.
    #[test]
    fn test_is_sync_primitive_matches_each_pattern_on_its_own() {
        for symbol in ["_raw_spin_lock", "mutex_spin_on_owner"] {
            assert!(
                StackFrame::with_symbol(0x1000, symbol).is_sync_primitive(),
                "{symbol} is a synchronization primitive"
            );
        }
    }
}
