// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use crate::format::Record;
use crate::writer::AhrWriter;
use anyhow::{Result, anyhow};
use portable_pty::ChildKiller;
use std::sync::{Arc, Mutex};
use std::thread;
use tokio::sync::mpsc;

#[derive(Debug, Clone)]
pub struct PtyRecorderConfig {
    pub cols: u16,
    pub rows: u16,
    pub read_buffer_size: usize,
    pub capture_input: bool,
    pub env_vars: Vec<(String, String)>,
}

impl Default for PtyRecorderConfig {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            read_buffer_size: 8192,
            capture_input: false,
            env_vars: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PtyEvent {
    Data(Vec<u8>),
    Resize { cols: u16, rows: u16 },
    Exit { code: Option<u32> },
    Error(String),
}

#[derive(Clone, Default)]
pub struct PtyController;

impl PtyController {
    pub fn resize(&self, _cols: u16, _rows: u16) -> Result<()> {
        Err(anyhow!(
            "PTY resize is not supported on Windows in ah-recorder"
        ))
    }
}

#[derive(Debug, Default)]
struct NoopChildKiller;

impl ChildKiller for NoopChildKiller {
    fn kill(&mut self) -> std::io::Result<()> {
        Ok(())
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(Self)
    }
}

pub struct PtyRecorder {
    writer: Option<Box<dyn std::io::Write + Send>>,
    tx: mpsc::UnboundedSender<PtyEvent>,
}

impl PtyRecorder {
    pub fn spawn(
        _cmd: &str,
        _args: &[String],
        _config: PtyRecorderConfig,
    ) -> Result<(Self, mpsc::UnboundedReceiver<PtyEvent>)> {
        let (tx, rx) = mpsc::unbounded_channel();
        Ok((Self { writer: None, tx }, rx))
    }

    pub fn start_capture(self) -> thread::JoinHandle<Result<()>> {
        thread::spawn(move || {
            let _ = self.tx.send(PtyEvent::Error(
                "PTY capture is not supported on Windows in ah-recorder".to_string(),
            ));
            Ok(())
        })
    }

    pub fn resize(&mut self, _cols: u16, _rows: u16) -> Result<()> {
        Err(anyhow!(
            "PTY resize is not supported on Windows in ah-recorder"
        ))
    }

    pub fn kill(&mut self) -> Result<()> {
        Ok(())
    }

    pub fn start_capture_and_get_killer(
        self,
    ) -> (
        thread::JoinHandle<Result<()>>,
        Box<dyn ChildKiller + Send + Sync>,
        PtyController,
    ) {
        let handle = self.start_capture();
        (handle, Box::new(NoopChildKiller), PtyController)
    }

    pub fn take_writer(&mut self) -> Option<Box<dyn std::io::Write + Send>> {
        self.writer.take()
    }

    pub fn write_input(&mut self, _data: &[u8]) -> Result<()> {
        Err(anyhow!(
            "PTY input is not supported on Windows in ah-recorder"
        ))
    }
}

pub struct RecordingSession {
    pub pty_writer: Arc<Mutex<Option<Box<dyn std::io::Write + Send>>>>,
    rx: mpsc::UnboundedReceiver<PtyEvent>,
    writer: Option<Arc<Mutex<AhrWriter>>>,
}

impl RecordingSession {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        pty_writer: Option<Box<dyn std::io::Write + Send>>,
        _recorder_handle: thread::JoinHandle<Result<()>>,
        _child_killer: Box<dyn ChildKiller + Send + Sync>,
        rx: mpsc::UnboundedReceiver<PtyEvent>,
        writer: Option<AhrWriter>,
        _recording_terminal_state: Option<std::rc::Rc<std::cell::RefCell<crate::TerminalState>>>,
    ) -> Self {
        Self {
            pty_writer: Arc::new(Mutex::new(pty_writer)),
            rx,
            writer: writer.map(|w| Arc::new(Mutex::new(w))),
        }
    }

    pub fn current_byte_offset(&self) -> u64 {
        self.writer.as_ref().map(|w| w.lock().unwrap().global_byte_off()).unwrap_or(0)
    }

    pub fn append_record(&self, _record: Record) -> Result<()> {
        Ok(())
    }

    pub fn append_record_sync(&self, _record: Record) -> Result<()> {
        Ok(())
    }

    pub async fn next_event(&mut self) -> Option<PtyEvent> {
        self.rx.recv().await
    }

    pub fn kill_child(&mut self) -> Result<()> {
        Ok(())
    }

    pub fn write_input(&mut self, _data: &[u8]) -> Result<()> {
        Err(anyhow!(
            "PTY input is not supported on Windows in ah-recorder"
        ))
    }

    pub fn write_bytes(&self, _bytes: &[u8]) {}

    pub fn write_fmt(&self, _s: &str) {}

    pub fn term_features(&self) -> crate::TermFeatures {
        crate::TermFeatures::default()
    }

    pub fn process_pty_event(&mut self, _event: PtyEvent) -> Result<()> {
        Ok(())
    }

    pub fn process_snapshot_event(
        &mut self,
        _snapshot_id: u64,
        _label: Option<&str>,
        _ts_ns: u64,
    ) -> Result<()> {
        Ok(())
    }

    pub async fn finalize(self) -> Result<()> {
        Ok(())
    }
}
