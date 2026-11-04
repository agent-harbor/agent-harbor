// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A plain-HTTP inference backend that runs a command while it serves.
//!
//! ```text
//! http_canned_backend <listen-addr> <response-body-file> <request-log> -- <command> [args...]
//! ```
//!
//! It binds `listen-addr`, then runs `command` and exits with its status. Every
//! request received meanwhile is answered `200` with the contents of
//! `response-body-file` (as `application/json`), and its request line is
//! appended to `request-log`.
//!
//! A sandboxed launch's network namespace has only its own loopback, so a test
//! backend on the host cannot be reached from inside it. A stand-in agent runs
//! this helper inside the sandbox instead, around the request it sends, and
//! binding before the command starts means the request never races the
//! listener.

#![allow(clippy::print_stderr, clippy::disallowed_methods)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let usage = "usage: http_canned_backend <listen-addr> <response-body-file> <request-log> -- \
                 <command> [args...]";
    let (Some(addr), Some(body_file), Some(log), Some("--")) = (
        args.first(),
        args.get(1),
        args.get(2),
        args.get(3).map(String::as_str),
    ) else {
        eprintln!("{usage}");
        return ExitCode::from(64);
    };
    let Some((program, command_args)) = args[4..].split_first() else {
        eprintln!("{usage}");
        return ExitCode::from(64);
    };
    let body = match std::fs::read(body_file) {
        Ok(body) => body,
        Err(error) => {
            eprintln!("http_canned_backend: read {body_file}: {error}");
            return ExitCode::from(66);
        }
    };
    let listener = match TcpListener::bind(addr) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("http_canned_backend: bind {addr}: {error}");
            return ExitCode::from(69);
        }
    };
    let log = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Err(error) = serve(stream, &body, &log) {
                eprintln!("http_canned_backend: {error}");
            }
        }
    });
    match Command::new(program).args(command_args).status() {
        Ok(status) => ExitCode::from(status.code().unwrap_or(1).clamp(0, 255) as u8),
        Err(error) => {
            eprintln!("http_canned_backend: run {program}: {error}");
            ExitCode::from(69)
        }
    }
}

fn serve(stream: TcpStream, body: &[u8], log: &str) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut content_length = 0usize;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut request_body = vec![0u8; content_length];
    reader.read_exact(&mut request_body)?;
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)?
        .write_all(request_line.as_bytes())?;
    let mut stream = stream;
    write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: \
         close\r\n\r\n",
        body.len()
    )?;
    stream.write_all(body)?;
    stream.flush()
}
