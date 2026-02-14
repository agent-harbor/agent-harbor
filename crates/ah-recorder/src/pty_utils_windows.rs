// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use anyhow::{Result, anyhow};
use std::io;
type RawFd = i32;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub const MAX_FDS_PER_MESSAGE: usize = 253;

pub struct PtyPair {
    pub master: RawFd,
    pub slave: RawFd,
}

impl std::fmt::Debug for PtyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PtyPair")
            .field("master_fd", &self.master)
            .field("slave_fd", &self.slave)
            .finish()
    }
}

pub fn create_pty_pair(_cols: u16, _rows: u16) -> Result<PtyPair> {
    Err(anyhow!("PTY is not supported on Windows in ah-recorder"))
}

#[derive(Debug, Clone, Default)]
pub struct PtyMasterHandle;

impl PtyMasterHandle {
    pub fn from_owned_fd(_fd: RawFd) -> Result<Self> {
        Err(anyhow!("PTY is not supported on Windows in ah-recorder"))
    }

    pub fn resize(&self, _cols: u16, _rows: u16) -> Result<()> {
        Err(anyhow!(
            "PTY resize is not supported on Windows in ah-recorder"
        ))
    }

    pub fn get_size(&self) -> Result<(u16, u16)> {
        Err(anyhow!(
            "PTY size query is not supported on Windows in ah-recorder"
        ))
    }

    pub fn as_raw_fd(&self) -> RawFd {
        -1
    }

    pub fn split(self) -> (PtyMasterReader, PtyMasterWriter) {
        (PtyMasterReader, PtyMasterWriter)
    }
}

#[derive(Debug, Clone, Default)]
pub struct PtyMasterReader;

impl PtyMasterReader {
    pub fn as_raw_fd(&self) -> RawFd {
        -1
    }

    pub fn resize(&self, _cols: u16, _rows: u16) -> Result<()> {
        Err(anyhow!(
            "PTY resize is not supported on Windows in ah-recorder"
        ))
    }
}

impl AsyncRead for PtyMasterReader {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "PTY read is not supported on Windows in ah-recorder",
        )))
    }
}

#[derive(Debug, Clone, Default)]
pub struct PtyMasterWriter;

impl PtyMasterWriter {
    pub fn as_raw_fd(&self) -> RawFd {
        -1
    }

    pub fn resize(&self, _cols: u16, _rows: u16) -> Result<()> {
        Err(anyhow!(
            "PTY resize is not supported on Windows in ah-recorder"
        ))
    }
}

impl AsyncWrite for PtyMasterWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "PTY write is not supported on Windows in ah-recorder",
        )))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

pub fn dup_fd<Fd>(_fd: Fd) -> io::Result<RawFd> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "FD duplication is not supported on Windows in ah-recorder",
    ))
}

pub fn send_fds<S>(_socket: &S, _fds: &[RawFd], _data: &[u8]) -> io::Result<usize> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "SCM_RIGHTS is not supported on Windows in ah-recorder",
    ))
}

pub fn recv_fds<S>(
    _socket: &S,
    _max_fds: usize,
    _data_buf: &mut [u8],
) -> io::Result<(Vec<RawFd>, usize)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "SCM_RIGHTS is not supported on Windows in ah-recorder",
    ))
}

pub fn send_pty_slave<S>(_socket: &S, _slave_fd: &RawFd, _cols: u16, _rows: u16) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "PTY FD transfer is not supported on Windows in ah-recorder",
    ))
}

pub fn recv_pty_slave<S>(_socket: &S) -> io::Result<(RawFd, u16, u16)> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "PTY FD transfer is not supported on Windows in ah-recorder",
    ))
}

/// No-op placeholder on Windows.
///
/// # Safety
/// This function is unsafe in Unix builds; on Windows it always returns an error.
pub unsafe fn setup_controlling_terminal(_slave_fd: RawFd) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Controlling-terminal setup is not supported on Windows in ah-recorder",
    ))
}
