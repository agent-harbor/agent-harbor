// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Exercise the recorder's actual observe/settle/inject pipe without linking the
//! dashboard and HTTP server. Its dependencies are already in ah-agents. The
//! included tests use real vt100 recognition and a byte sink at the PTY writer
//! boundary, so no subprocess or LLM is needed for deterministic screen replay.

// The recorder also uses parts of it that these tests do not.
#[allow(dead_code)]
#[path = "../../ah-tui/src/native_tui_question_pipe.rs"]
pub mod recorder_question_pipe;
