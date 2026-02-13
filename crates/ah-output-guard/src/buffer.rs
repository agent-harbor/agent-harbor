// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Ring buffer implementation for constant-memory tail tracking.
//!
//! This module provides a [`RingBuffer`] that maintains a fixed-size window of the
//! most recent lines. It is used to capture the tail of output when the total output
//! exceeds configured limits.
//!
//! # Design
//!
//! The ring buffer uses a [`VecDeque`] internally to provide O(1) push and pop operations.
//! When the buffer reaches its capacity, the oldest line is automatically removed before
//! adding a new one, ensuring constant memory usage regardless of total output size.
//!
//! # Example
//!
//! ```
//! use ah_output_guard::RingBuffer;
//!
//! let mut buffer = RingBuffer::new(3);
//! buffer.push("line 1".to_string());
//! buffer.push("line 2".to_string());
//! buffer.push("line 3".to_string());
//! buffer.push("line 4".to_string()); // This pushes out "line 1"
//!
//! let lines: Vec<_> = buffer.lines().collect();
//! assert_eq!(lines, vec!["line 2", "line 3", "line 4"]);
//! ```

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// A fixed-capacity ring buffer for storing the most recent lines.
///
/// This data structure maintains a sliding window of lines with O(1) push
/// operations. When the capacity is reached, the oldest line is discarded
/// to make room for new lines.
///
/// # Memory Guarantee
///
/// The buffer will never hold more than `capacity` lines, providing
/// predictable memory usage even with unbounded input streams.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RingBuffer {
    /// The underlying storage for lines.
    buffer: VecDeque<String>,
    /// Maximum number of lines to retain.
    capacity: usize,
}

impl RingBuffer {
    /// Creates a new ring buffer with the specified capacity.
    ///
    /// # Arguments
    ///
    /// * `capacity` - Maximum number of lines to store. A capacity of 0 means
    ///   the buffer will never store any lines.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let buffer = RingBuffer::new(100);
    /// assert_eq!(buffer.capacity(), 100);
    /// assert!(buffer.is_empty());
    /// ```
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            buffer: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Pushes a new line into the buffer.
    ///
    /// If the buffer is at capacity, the oldest line is removed first.
    /// If capacity is 0, this is a no-op.
    ///
    /// # Arguments
    ///
    /// * `line` - The line to add to the buffer.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let mut buffer = RingBuffer::new(2);
    /// buffer.push("first".to_string());
    /// buffer.push("second".to_string());
    /// buffer.push("third".to_string()); // "first" is removed
    ///
    /// assert_eq!(buffer.len(), 2);
    /// ```
    pub fn push(&mut self, line: String) {
        // Handle zero capacity case - don't store anything
        if self.capacity == 0 {
            return;
        }

        // If at capacity, remove the oldest line to make room
        if self.buffer.len() >= self.capacity {
            self.buffer.pop_front();
        }

        self.buffer.push_back(line);
    }

    /// Returns an iterator over the lines in the buffer.
    ///
    /// Lines are yielded in order from oldest to newest (FIFO order).
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let mut buffer = RingBuffer::new(10);
    /// buffer.push("a".to_string());
    /// buffer.push("b".to_string());
    ///
    /// let lines: Vec<&str> = buffer.lines().map(|s| s.as_str()).collect();
    /// assert_eq!(lines, vec!["a", "b"]);
    /// ```
    pub fn lines(&self) -> impl Iterator<Item = &String> {
        self.buffer.iter()
    }

    /// Returns the number of lines currently in the buffer.
    ///
    /// This will always be less than or equal to the capacity.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let mut buffer = RingBuffer::new(5);
    /// assert_eq!(buffer.len(), 0);
    ///
    /// buffer.push("line".to_string());
    /// assert_eq!(buffer.len(), 1);
    /// ```
    #[must_use]
    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    /// Returns true if the buffer contains no lines.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let mut buffer = RingBuffer::new(5);
    /// assert!(buffer.is_empty());
    ///
    /// buffer.push("line".to_string());
    /// assert!(!buffer.is_empty());
    /// ```
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    /// Returns the maximum capacity of the buffer.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let buffer = RingBuffer::new(42);
    /// assert_eq!(buffer.capacity(), 42);
    /// ```
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Clears all lines from the buffer.
    ///
    /// The capacity remains unchanged.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let mut buffer = RingBuffer::new(5);
    /// buffer.push("line".to_string());
    /// assert!(!buffer.is_empty());
    ///
    /// buffer.clear();
    /// assert!(buffer.is_empty());
    /// assert_eq!(buffer.capacity(), 5);
    /// ```
    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    /// Converts the buffer into a vector of owned strings.
    ///
    /// Lines are returned in order from oldest to newest.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_output_guard::RingBuffer;
    ///
    /// let mut buffer = RingBuffer::new(3);
    /// buffer.push("a".to_string());
    /// buffer.push("b".to_string());
    ///
    /// let lines = buffer.into_vec();
    /// assert_eq!(lines, vec!["a", "b"]);
    /// ```
    #[must_use]
    pub fn into_vec(self) -> Vec<String> {
        self.buffer.into_iter().collect()
    }

    /// Returns a reference to the underlying VecDeque.
    ///
    /// This is useful for advanced operations that need direct access
    /// to the deque, though the iterator-based methods are preferred
    /// for most use cases.
    #[must_use]
    pub fn as_deque(&self) -> &VecDeque<String> {
        &self.buffer
    }
}

impl Default for RingBuffer {
    /// Creates a ring buffer with a default capacity of 10 lines.
    fn default() -> Self {
        Self::new(10)
    }
}

impl From<RingBuffer> for Vec<String> {
    fn from(buffer: RingBuffer) -> Self {
        buffer.into_vec()
    }
}

impl<'a> IntoIterator for &'a RingBuffer {
    type Item = &'a String;
    type IntoIter = std::collections::vec_deque::Iter<'a, String>;

    fn into_iter(self) -> Self::IntoIter {
        self.buffer.iter()
    }
}

impl IntoIterator for RingBuffer {
    type Item = String;
    type IntoIter = std::collections::vec_deque::IntoIter<String>;

    fn into_iter(self) -> Self::IntoIter {
        self.buffer.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_empty() {
        let buffer = RingBuffer::new(5);
        assert!(buffer.is_empty());
        assert_eq!(buffer.len(), 0);
        assert_eq!(buffer.capacity(), 5);
    }

    #[test]
    fn test_push_and_len() {
        let mut buffer = RingBuffer::new(5);

        buffer.push("line 1".to_string());
        assert_eq!(buffer.len(), 1);
        assert!(!buffer.is_empty());

        buffer.push("line 2".to_string());
        assert_eq!(buffer.len(), 2);

        buffer.push("line 3".to_string());
        assert_eq!(buffer.len(), 3);
    }

    #[test]
    fn test_ring_behavior() {
        let mut buffer = RingBuffer::new(3);

        // Fill to capacity
        buffer.push("a".to_string());
        buffer.push("b".to_string());
        buffer.push("c".to_string());
        assert_eq!(buffer.len(), 3);

        // Adding one more should evict the oldest
        buffer.push("d".to_string());
        assert_eq!(buffer.len(), 3);

        let lines: Vec<_> = buffer.lines().cloned().collect();
        assert_eq!(lines, vec!["b", "c", "d"]);

        // Add more
        buffer.push("e".to_string());
        buffer.push("f".to_string());
        assert_eq!(buffer.len(), 3);

        let lines: Vec<_> = buffer.lines().cloned().collect();
        assert_eq!(lines, vec!["d", "e", "f"]);
    }

    #[test]
    fn test_zero_capacity() {
        let mut buffer = RingBuffer::new(0);

        // Push operations should be no-ops
        buffer.push("line".to_string());
        assert!(buffer.is_empty());
        assert_eq!(buffer.len(), 0);
        assert_eq!(buffer.capacity(), 0);

        // Push many lines
        for i in 0..100 {
            buffer.push(format!("line {i}"));
        }
        assert!(buffer.is_empty());
    }

    #[test]
    fn test_lines_iterator() {
        let mut buffer = RingBuffer::new(4);
        buffer.push("first".to_string());
        buffer.push("second".to_string());
        buffer.push("third".to_string());

        let lines: Vec<_> = buffer.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        assert_eq!(lines[1], "second");
        assert_eq!(lines[2], "third");
    }

    #[test]
    fn test_clear() {
        let mut buffer = RingBuffer::new(5);
        buffer.push("a".to_string());
        buffer.push("b".to_string());
        buffer.push("c".to_string());

        assert_eq!(buffer.len(), 3);

        buffer.clear();
        assert!(buffer.is_empty());
        assert_eq!(buffer.len(), 0);
        assert_eq!(buffer.capacity(), 5);

        // Should still work after clearing
        buffer.push("new".to_string());
        assert_eq!(buffer.len(), 1);
    }

    #[test]
    fn test_into_vec() {
        let mut buffer = RingBuffer::new(3);
        buffer.push("x".to_string());
        buffer.push("y".to_string());
        buffer.push("z".to_string());
        buffer.push("w".to_string()); // Evicts "x"

        let vec = buffer.into_vec();
        assert_eq!(vec, vec!["y", "z", "w"]);
    }

    #[test]
    fn test_default() {
        let buffer = RingBuffer::default();
        assert_eq!(buffer.capacity(), 10);
        assert!(buffer.is_empty());
    }

    #[test]
    fn test_from_into_vec() {
        let mut buffer = RingBuffer::new(3);
        buffer.push("1".to_string());
        buffer.push("2".to_string());

        let vec: Vec<String> = buffer.into();
        assert_eq!(vec, vec!["1", "2"]);
    }

    #[test]
    fn test_into_iterator() {
        let mut buffer = RingBuffer::new(3);
        buffer.push("a".to_string());
        buffer.push("b".to_string());

        // Test owned iterator
        let collected: Vec<String> = buffer.into_iter().collect();
        assert_eq!(collected, vec!["a", "b"]);
    }

    #[test]
    fn test_ref_into_iterator() {
        let mut buffer = RingBuffer::new(3);
        buffer.push("a".to_string());
        buffer.push("b".to_string());

        // Test reference iterator
        let collected: Vec<&String> = (&buffer).into_iter().collect();
        assert_eq!(collected.len(), 2);
        assert_eq!(collected[0], "a");
        assert_eq!(collected[1], "b");

        // Buffer should still be usable
        assert_eq!(buffer.len(), 2);
    }

    #[test]
    fn test_constant_memory_usage() {
        let mut buffer = RingBuffer::new(10);

        // Push many more lines than capacity
        for i in 0..10_000 {
            buffer.push(format!("line {i}"));
        }

        // Should only have capacity lines
        assert_eq!(buffer.len(), 10);

        // Should have the last 10 lines
        let lines: Vec<_> = buffer.lines().cloned().collect();
        assert_eq!(lines[0], "line 9990");
        assert_eq!(lines[9], "line 9999");
    }

    #[test]
    fn test_single_capacity() {
        let mut buffer = RingBuffer::new(1);

        buffer.push("first".to_string());
        assert_eq!(buffer.len(), 1);

        buffer.push("second".to_string());
        assert_eq!(buffer.len(), 1);

        let lines: Vec<_> = buffer.lines().cloned().collect();
        assert_eq!(lines, vec!["second"]);
    }

    #[test]
    fn test_as_deque() {
        let mut buffer = RingBuffer::new(3);
        buffer.push("a".to_string());
        buffer.push("b".to_string());

        let deque = buffer.as_deque();
        assert_eq!(deque.len(), 2);
        assert_eq!(deque.front(), Some(&"a".to_string()));
        assert_eq!(deque.back(), Some(&"b".to_string()));
    }

    #[test]
    fn test_serialization_roundtrip() {
        let mut buffer = RingBuffer::new(5);
        buffer.push("line1".to_string());
        buffer.push("line2".to_string());
        buffer.push("line3".to_string());

        // Serialize
        let json = serde_json::to_string(&buffer);
        assert!(json.is_ok());

        // Deserialize
        let deserialized: Result<RingBuffer, _> =
            serde_json::from_str(json.as_ref().ok().map_or("", |s| s));
        assert!(deserialized.is_ok());

        let restored = deserialized.ok();
        if let Some(rb) = restored {
            assert_eq!(rb.len(), 3);
            assert_eq!(rb.capacity(), 5);
            let lines: Vec<_> = rb.lines().cloned().collect();
            assert_eq!(lines, vec!["line1", "line2", "line3"]);
        }
    }
}
