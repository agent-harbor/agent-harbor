// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helper binary that exercises forked and grandchild output without exec.

#![allow(clippy::print_stdout, clippy::print_stderr, clippy::disallowed_methods)]

#[cfg(not(target_os = "windows"))]
fn main() {
    println!("parent:before-fork");

    unsafe {
        let pid = libc::fork();
        if pid == 0 {
            // Child process: spawn a grandchild and emit stdout/stderr before exit.
            println!("child:direct-stdout");
            eprintln!("child:direct-stderr");

            let gpid = libc::fork();
            if gpid == 0 {
                println!("grandchild:stdout");
                eprintln!("grandchild:stderr");
                libc::_exit(0);
            } else if gpid > 0 {
                let mut status: libc::c_int = 0;
                let _ = libc::waitpid(gpid, &mut status, 0);
            }

            libc::_exit(0);
        } else if pid > 0 {
            let mut status: libc::c_int = 0;
            let _ = libc::waitpid(pid, &mut status, 0);
            println!("parent:after-wait");
        } else {
            eprintln!("fork failed");
        }
    }
}

#[cfg(target_os = "windows")]
fn main() {
    use std::process::Command;

    let mode = std::env::args().nth(1).unwrap_or_else(|| "parent".to_string());
    match mode.as_str() {
        "parent" => {
            println!("parent:before-fork");
            let status = Command::new(std::env::current_exe().expect("current exe"))
                .arg("child")
                .status()
                .expect("spawn child");
            if !status.success() {
                eprintln!("child process failed: {:?}", status);
                std::process::exit(1);
            }
            println!("parent:after-wait");
        }
        "child" => {
            println!("child:direct-stdout");
            eprintln!("child:direct-stderr");
            let status = Command::new(std::env::current_exe().expect("current exe"))
                .arg("grandchild")
                .status()
                .expect("spawn grandchild");
            if !status.success() {
                eprintln!("grandchild process failed: {:?}", status);
                std::process::exit(1);
            }
        }
        "grandchild" => {
            println!("grandchild:stdout");
            eprintln!("grandchild:stderr");
        }
        other => {
            eprintln!("unknown mode: {}", other);
            std::process::exit(2);
        }
    }
}
