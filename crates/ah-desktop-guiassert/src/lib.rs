// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor's binding to the **GuiAssert** desktop substrate.
//!
//! Spec: `specs/Computer-Use/GuiAssert-Substrate.md`. Wire contract:
//! GuiAssert's `Planned-Work/Desktop-Substrate.md` §5–§9, contract
//! `guiassert-desktop/1` (frozen at 1.0):
//! <https://github.com/metacraft-labs/GuiAssert/blob/agents/Planned-Work/Desktop-Substrate.md>.
//!
//! GuiAssert is a separate program with a fixed JSON contract. Agent Harbor
//! does not link it and contains none of its code: this crate runs the
//! `guiassert` binary and parses what it prints. It has **no capture, OCR,
//! tree, input or session logic of its own** — every desktop mechanism is a
//! GuiAssert verb.
//!
//! # Transports
//!
//! | Transport | How a verb runs | Where the envelope is |
//! |-----------|-----------------|-----------------------|
//! | [`TransportKind::Cli`] | a `guiassert --contract 1 [globals] <verb> …` child per verb | its stdout (one line); exit code = `error.code` |
//! | [`TransportKind::Serve`] | a `{"v":1,"op":"run","argv":[…]}` request to `guiassert serve --stdio` (a child) or `--listen unix:<path>` | the request's terminal `result` (`exit`, `envelope`) |
//!
//! Both send the same argv ([`GuiAssert::full_argv`]) and both end in the same
//! envelope parser, so a byte-identical envelope means the same thing whichever
//! transport carried it.
//!
//! # Contract version
//!
//! The binding requires major [`contract::REQUIRED_CONTRACT_MAJOR`] (any
//! minor). The CLI passes `--contract 1` on every invocation; serve checks the
//! `ready` line and sends `hello` with `contract: [1]`. A mismatch is
//! [`GuiAssertError::ContractMismatch`]; nothing falls back to another
//! substrate.
//!
//! # Errors
//!
//! [`GuiAssertError`] is the spec's error-mapping table: it branches on the
//! frozen exit code (0–8) and the machine-readable `reason`, never on message
//! text. [`GuiAssertError::to_desktop_error`] renders Agent Harbor's
//! [`ah_domain_types::desktop_protocol::DesktopError`] payload.
//!
//! # Secrets
//!
//! Typed text (`type`) and `set-value` values travel on standard input
//! (`type --stdin`, `element-action … --value-stdin`; serve's `stdin` key),
//! never in `argv`, where the process table would show them to other local
//! users. GuiAssert reports a typed text's length, never its characters.
//!
//! # Vision verbs and scroll units
//!
//! `vision-compare`, `vision-segment` and `vision-windows` are typed like
//! every other verb ([`GuiAssert::vision_compare`] and its siblings); they
//! touch no session and are always bounded by a deadline. A pixel scroll on a
//! session whose input backend scrolls only by notches (`linux-xtest`, X11)
//! is sent in notches ([`GuiAssert::scroll_request_for_session`]).
//!
//! # Configuration
//!
//! [`GuiAssertConfig::from_env`] reads `AH_GUIASSERT_BIN`,
//! `AH_GUIASSERT_TRANSPORT`, `AH_GUIASSERT_SOCKET`, `AH_GUIASSERT_STATE_DIR`
//! and `AH_GUIASSERT_TIMEOUT_MS` (see [`config`]). Selecting the substrate
//! (`ah desktop --substrate guiassert`, `AH_DESKTOP_SUBSTRATE`) is Agent
//! Harbor policy and happens in `ah-cli`.

mod cli;
mod client;
pub mod config;
pub mod contract;
mod error;
pub mod mapping;
pub mod requests;
mod serve;
mod transport;

pub use client::{GuiAssert, HOST_SESSION, InFlight};
pub use config::{GuiAssertConfig, TransportKind};
pub use error::{GuiAssertError, NotFoundObject, TimeoutCause};
pub use serve::{ReadyInfo, ServeConnection, ServeEvent, ShutdownSummary};
