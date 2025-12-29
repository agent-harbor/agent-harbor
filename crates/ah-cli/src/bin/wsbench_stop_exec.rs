// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::ffi::CString;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;

fn usage_and_exit() -> ! {
    let _ = writeln!(
        std::io::stderr(),
        "usage: wsbench_stop_exec <workspace_path> <program> [args...]"
    );
    std::process::exit(2);
}

fn main() {
    let mut args = std::env::args_os();
    let _self_path = args.next();

    let Some(workspace_path) = args.next() else {
        usage_and_exit();
    };
    let Some(program) = args.next() else {
        usage_and_exit();
    };
    let mut exec_args = Vec::new();
    exec_args.push(program);
    exec_args.extend(args);

    unsafe {
        libc::raise(libc::SIGSTOP);
    }

    if let Some(dyld_insert) =
        std::env::var_os("WSBENCH_DYLD_INSERT_LIBRARIES").filter(|val| !val.is_empty())
    {
        std::env::set_var("DYLD_INSERT_LIBRARIES", dyld_insert);
    }
    std::env::remove_var("WSBENCH_DYLD_INSERT_LIBRARIES");

    if let Err(err) = std::env::set_current_dir(&workspace_path) {
        let _ = writeln!(
            std::io::stderr(),
            "wsbench_stop_exec: chdir({}) failed: {}",
            workspace_path.to_string_lossy(),
            err
        );
        std::process::exit(1);
    }

    let cstrings: Vec<CString> = exec_args
        .iter()
        .map(|arg| CString::new(arg.as_bytes()))
        .collect::<Result<_, _>>()
        .unwrap_or_else(|err| {
            let _ = writeln!(
                std::io::stderr(),
                "wsbench_stop_exec: invalid argument string: {}",
                err
            );
            std::process::exit(2);
        });

    let mut argv: Vec<*const libc::c_char> = cstrings.iter().map(|s| s.as_ptr()).collect();
    argv.push(std::ptr::null());

    unsafe {
        libc::execvp(cstrings[0].as_ptr(), argv.as_ptr());
    }

    let _ = writeln!(
        std::io::stderr(),
        "wsbench_stop_exec: execvp({}) failed: {}",
        exec_args[0].to_string_lossy(),
        std::io::Error::last_os_error()
    );
    std::process::exit(127);
}
