// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ssz_derive::{Decode as SszDecode, Encode as SszEncode};
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tokio::sync::mpsc;

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum Request {
    Snapshot((u64, Vec<u8>)),
}

impl Request {
    pub fn snapshot(snapshot_id: u64, label: String) -> Self {
        Self::Snapshot((snapshot_id, label.into_bytes()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, SszEncode, SszDecode)]
#[ssz(enum_behaviour = "union")]
pub enum Response {
    Success((u64, u64, u64)),
    Error(Vec<u8>),
}

impl Response {
    pub fn success(snapshot_id: u64, anchor_byte: u64, ts_ns: u64) -> Self {
        Self::Success((snapshot_id, anchor_byte, ts_ns))
    }

    pub fn error(message: String) -> Self {
        Self::Error(message.into_bytes())
    }

    pub fn snapshot_id(&self) -> Option<u64> {
        match self {
            Self::Success((id, _, _)) => Some(*id),
            _ => None,
        }
    }

    pub fn anchor_byte(&self) -> Option<u64> {
        match self {
            Self::Success((_, anchor, _)) => Some(*anchor),
            _ => None,
        }
    }

    pub fn ts_ns(&self) -> Option<u64> {
        match self {
            Self::Success((_, _, ts)) => Some(*ts),
            _ => None,
        }
    }

    pub fn error_message(&self) -> Option<String> {
        match self {
            Self::Error(bytes) => Some(String::from_utf8_lossy(bytes).to_string()),
            _ => None,
        }
    }

    pub fn is_success(&self) -> bool {
        matches!(self, Self::Success(_))
    }
}

#[derive(Debug)]
pub enum IpcCommand {
    Snapshot {
        snapshot_id: u64,
        label: String,
        response_tx: tokio::sync::oneshot::Sender<Response>,
    },
    Shutdown,
}

#[derive(Debug, Clone)]
pub struct IpcServerConfig {
    pub socket_path: PathBuf,
}

pub struct IpcServer {
    command_tx: mpsc::UnboundedSender<IpcCommand>,
    shutdown: Arc<AtomicBool>,
    current_byte_offset: Arc<AtomicU64>,
}

impl IpcServer {
    pub async fn start(
        _config: IpcServerConfig,
        current_byte_offset: Arc<AtomicU64>,
    ) -> io::Result<(Self, mpsc::UnboundedReceiver<IpcCommand>)> {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let server = Self {
            command_tx,
            shutdown: Arc::new(AtomicBool::new(false)),
            current_byte_offset,
        };
        Ok((server, command_rx))
    }

    pub fn current_byte_offset(&self) -> u64 {
        self.current_byte_offset.load(Ordering::Relaxed)
    }

    pub async fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Relaxed);
        let _ = self.command_tx.send(IpcCommand::Shutdown);
    }
}

pub struct IpcClient {
    socket_path: PathBuf,
}

impl IpcClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    pub async fn notify_snapshot(&self, _snapshot_id: u64, _label: String) -> io::Result<Response> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "IPC snapshot notifications are not supported on Windows ({})",
                self.socket_path.display()
            ),
        ))
    }
}
