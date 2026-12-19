// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test helper binary uses println!/eprintln! to communicate with the test harness.
#![allow(clippy::disallowed_methods)]

//! Test helper binary for Windows sandbox e2e tests.
//!
//! This binary is launched inside the sandbox (with or without DLL injection)
//! and performs various operations whose results are printed to stdout for
//! the test harness to verify.
//!
//! Subcommands:
//!   createfile <path>        - Open via CreateFileW, read content, print it
//!   getfinalpath <path>      - Open via CreateFileW, call GetFinalPathNameByHandleW, print result
//!   ntcreatefile <path>      - Open via NtCreateFile, read content, print it
//!   enum-processes           - List all visible processes (PID + name)
//!   openprocess <pid>        - Try OpenProcess on the PID, print success/failure
//!   connect <ip> <port>      - Try TCP connect, print success/failure
//!   bind-port <port>         - Try TCP bind on 127.0.0.1:<port>, print BIND:OK:<actual_port> or BIND:FAILED:<error>
//!   sleep <seconds>          - Sleep for N seconds (for kill tests)
//!   echo <message>           - Print the message to stdout (basic smoke test)
//!   token-info               - Print token privileges, integrity, elevation, AppContainer status
//!   traverse-dotdot <path>   - Try accessing <path>\..\..\Windows\System32\cmd.exe, print result
//!   long-path <directory>    - Create a deeply nested path structure and try file operations
//!   concurrent-io <dir> <threads> <iterations> - Multiple threads doing file I/O simultaneously

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: sandbox_test_helper <subcommand> [args...]");
        std::process::exit(1);
    }

    let subcommand = args[1].as_str();
    let result = match subcommand {
        "createfile" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper createfile <path>");
                std::process::exit(1);
            }
            cmd_createfile(&args[2])
        }
        "getfinalpath" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper getfinalpath <path>");
                std::process::exit(1);
            }
            cmd_getfinalpath(&args[2])
        }
        "ntcreatefile" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper ntcreatefile <path>");
                std::process::exit(1);
            }
            cmd_ntcreatefile(&args[2])
        }
        "enum-processes" => cmd_enum_processes(),
        "openprocess" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper openprocess <pid>");
                std::process::exit(1);
            }
            let pid: u32 = match args[2].parse() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("invalid pid: {e}");
                    std::process::exit(1);
                }
            };
            cmd_openprocess(pid)
        }
        "connect" => {
            if args.len() < 4 {
                eprintln!("usage: sandbox_test_helper connect <ip> <port>");
                std::process::exit(1);
            }
            let port: u16 = match args[3].parse() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("invalid port: {e}");
                    std::process::exit(1);
                }
            };
            cmd_connect(&args[2], port)
        }
        "sleep" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper sleep <seconds>");
                std::process::exit(1);
            }
            let secs: u64 = match args[2].parse() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("invalid seconds: {e}");
                    std::process::exit(1);
                }
            };
            cmd_sleep(secs)
        }
        "bind-port" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper bind-port <port>");
                std::process::exit(1);
            }
            let port: u16 = match args[2].parse() {
                Ok(p) => p,
                Err(e) => {
                    eprintln!("invalid port: {e}");
                    std::process::exit(1);
                }
            };
            cmd_bind_port(port)
        }
        "spawn-connect" => {
            if args.len() < 4 {
                eprintln!("usage: sandbox_test_helper spawn-connect <ip> <port>");
                std::process::exit(1);
            }
            cmd_spawn_connect(&args[2], &args[3])
        }
        "echo" => {
            let msg = if args.len() >= 3 { &args[2] } else { "" };
            println!("{msg}");
            Ok(())
        }
        "cpu-spin" => {
            let secs: u64 = if args.len() >= 3 {
                match args[2].parse() {
                    Ok(s) => s,
                    Err(e) => {
                        eprintln!("invalid seconds: {e}");
                        std::process::exit(1);
                    }
                }
            } else {
                5
            };
            cmd_cpu_spin(secs)
        }
        "write-file" => {
            if args.len() < 4 {
                eprintln!("usage: sandbox_test_helper write-file <path> <content>");
                std::process::exit(1);
            }
            cmd_write_file(&args[2], &args[3])
        }
        "check-access" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper check-access <path>");
                std::process::exit(1);
            }
            cmd_check_access(&args[2])
        }
        "token-info" => cmd_token_info(),
        "probe" => {
            if args.len() < 4 {
                eprintln!(
                    "usage: sandbox_test_helper probe <read|write|list|set-dacl|child-read> <path>"
                );
                std::process::exit(1);
            }
            cmd_probe(&args[2], &args[3])
        }
        "traverse-dotdot" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper traverse-dotdot <base_path>");
                std::process::exit(1);
            }
            cmd_traverse_dotdot(&args[2])
        }
        "long-path" => {
            if args.len() < 3 {
                eprintln!("usage: sandbox_test_helper long-path <directory>");
                std::process::exit(1);
            }
            cmd_long_path(&args[2])
        }
        "concurrent-io" => {
            if args.len() < 5 {
                eprintln!(
                    "usage: sandbox_test_helper concurrent-io <directory> <threads> <iterations>"
                );
                std::process::exit(1);
            }
            let threads: usize = match args[3].parse() {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("invalid threads: {e}");
                    std::process::exit(1);
                }
            };
            let iterations: usize = match args[4].parse() {
                Ok(i) => i,
                Err(e) => {
                    eprintln!("invalid iterations: {e}");
                    std::process::exit(1);
                }
            };
            cmd_concurrent_io(&args[2], threads, iterations)
        }
        other => {
            eprintln!("unknown subcommand: {other}");
            std::process::exit(1);
        }
    };

    if let Err(e) = result {
        eprintln!("ERROR: {e}");
        std::process::exit(1);
    }
}

// ── Platform-specific implementations ───────────────────────────────────────

#[cfg(windows)]
fn cmd_createfile(path: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, OPEN_EXISTING, ReadFile,
    };

    let wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        return Err(format!("CreateFileW failed: {err}"));
    }

    // Read file content
    let mut buf = [0u8; 4096];
    let mut bytes_read = 0u32;
    let ok = unsafe {
        ReadFile(
            handle,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut bytes_read,
            std::ptr::null_mut(),
        )
    };

    unsafe {
        CloseHandle(handle);
    }

    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("ReadFile failed: {err}"));
    }

    let content = String::from_utf8_lossy(&buf[..bytes_read as usize]);
    println!("CONTENT:{content}");
    Ok(())
}

#[cfg(windows)]
fn cmd_getfinalpath(path: &str) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ,
        GetFinalPathNameByHandleW, OPEN_EXISTING, VOLUME_NAME_DOS,
    };

    let wide_path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();

    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        return Err(format!("CreateFileW failed: {err}"));
    }

    let mut buf = [0u16; 1024];
    let len = unsafe {
        GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, VOLUME_NAME_DOS)
    };

    unsafe {
        CloseHandle(handle);
    }

    if len == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("GetFinalPathNameByHandleW failed: {err}"));
    }

    let final_path = String::from_utf16_lossy(&buf[..len as usize]);
    println!("FINALPATH:{final_path}");
    Ok(())
}

#[cfg(windows)]
fn cmd_ntcreatefile(path: &str) -> Result<(), String> {
    // NtCreateFile uses NT-style paths. For a regular file path, we
    // open it via CreateFileW (which internally calls NtCreateFile) and
    // read the content. The interpose DLL hooks NtCreateFile at the NT
    // layer, so this test exercises that hook path indirectly.
    //
    // A direct NtCreateFile call requires ntdll linking and UNICODE_STRING
    // setup. We use the approach of calling CreateFileW which goes through
    // NtCreateFile internally (the hook intercepts at that layer).
    //
    // To explicitly exercise the NT path layer, we use the \\?\ prefix
    // which goes through a more direct NT path.
    use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, OPEN_EXISTING, ReadFile,
    };

    // Use \\?\ prefix to exercise the extended-length path code path
    // which goes through NtCreateFile more directly
    let nt_path = if path.starts_with(r"\\?\") || path.starts_with(r"\??\") {
        path.to_string()
    } else {
        format!(r"\\?\{path}")
    };

    let wide_path: Vec<u16> = nt_path.encode_utf16().chain(std::iter::once(0)).collect();

    let handle = unsafe {
        CreateFileW(
            wide_path.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };

    if handle == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        return Err(format!("CreateFileW (NT path) failed: {err}"));
    }

    let mut buf = [0u8; 4096];
    let mut bytes_read = 0u32;
    let ok = unsafe {
        ReadFile(
            handle,
            buf.as_mut_ptr(),
            buf.len() as u32,
            &mut bytes_read,
            std::ptr::null_mut(),
        )
    };

    unsafe {
        CloseHandle(handle);
    }

    if ok == 0 {
        let err = std::io::Error::last_os_error();
        return Err(format!("ReadFile (NT path) failed: {err}"));
    }

    let content = String::from_utf8_lossy(&buf[..bytes_read as usize]);
    println!("CONTENT:{content}");
    Ok(())
}

#[cfg(windows)]
fn cmd_enum_processes() -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        let err = std::io::Error::last_os_error();
        return Err(format!("CreateToolhelp32Snapshot failed: {err}"));
    }

    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;

    let ok = unsafe { Process32FirstW(snapshot, &mut entry) };
    if ok == 0 {
        unsafe { CloseHandle(snapshot) };
        return Err("Process32FirstW failed".to_string());
    }

    loop {
        let name_len =
            entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..name_len]);
        println!("PID:{}:{}", entry.th32ProcessID, name);

        let ok = unsafe { Process32NextW(snapshot, &mut entry) };
        if ok == 0 {
            break;
        }
    }

    unsafe { CloseHandle(snapshot) };
    Ok(())
}

#[cfg(windows)]
fn cmd_openprocess(pid: u32) -> Result<(), String> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION};

    let handle = unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, 0, pid) };
    if handle.is_null() {
        let err = std::io::Error::last_os_error();
        println!("OPENPROCESS:DENIED:{err}");
    } else {
        println!("OPENPROCESS:OK");
        unsafe {
            CloseHandle(handle);
        }
    }
    Ok(())
}

#[cfg(windows)]
/// Re-execute this helper as a CHILD process running `connect <ip> <port>`,
/// and relay the child's stdout.
///
/// This is the propagation probe for the sandbox interpose shim. Every
/// isolation property the shim enforces lives in Detours trampolines inside
/// ONE process image; a child created without the DLL runs completely
/// unhooked. Without propagation, `connect` in this process is blocked while
/// the identical `connect` one process deeper succeeds — which is how an
/// agent escapes network isolation just by shelling out.
///
/// Output is the child's own `CONNECT:...` line, prefixed with `CHILD:` so a
/// test cannot mistake the parent's result for the child's.
fn cmd_spawn_connect(ip: &str, port: &str) -> Result<(), String> {
    use ah_process_output::ReliableOutput;
    let exe = std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    let output = std::process::Command::new(exe)
        .args(["connect", ip, port])
        .reliable_output()
        .map_err(|e| format!("failed to spawn child: {e}"))?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        println!("CHILD:{line}");
    }
    if !output.status.success() {
        return Err(format!("child exited with {:?}", output.status.code()));
    }
    Ok(())
}

#[cfg(windows)]
fn cmd_connect(ip: &str, port: u16) -> Result<(), String> {
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, SOCKADDR_IN, SOCKET_ERROR, WSACleanup,
        WSADATA, WSAGetLastError, WSAStartup, closesocket, connect, socket,
    };

    // Winsock error codes used below.
    const WSAEACCES: i32 = 10013;
    const WSAEPROVIDERFAILEDINIT: i32 = 10106;

    let addr: std::net::IpAddr = ip.parse().map_err(|e| format!("invalid IP: {e}"))?;

    // Explicitly initialize Winsock
    let mut wsa_data: WSADATA = unsafe { std::mem::zeroed() };
    let wsa_result = unsafe { WSAStartup(0x0202, &mut wsa_data) };
    if wsa_result != 0 {
        // WSAStartup failure means no network at all. On Windows 11 24H2+,
        // Detours hooks on Winsock functions can cause provider init failure.
        if wsa_result == WSAEPROVIDERFAILEDINIT {
            println!("CONNECT:BLOCKED:PROVIDER_INIT_FAILED");
        } else {
            println!("CONNECT:FAILED:WSAStartup returned {wsa_result}");
        }
        return Ok(());
    }

    // Create a TCP socket
    let sock = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
    if sock == INVALID_SOCKET {
        let err = unsafe { WSAGetLastError() };
        unsafe { WSACleanup() };
        // WSAEPROVIDERFAILEDINIT (10106) means the Winsock service provider
        // failed to initialize — this happens on Windows 11 24H2+ when
        // Detours hooks on connect/bind/etc. interfere with the provider
        // startup. This effectively blocks all network access (stronger
        // than WSAEACCES) because no sockets can be created at all.
        if err == WSAEACCES {
            println!("CONNECT:BLOCKED:WSAEACCES");
        } else if err == WSAEPROVIDERFAILEDINIT {
            println!("CONNECT:BLOCKED:PROVIDER_INIT_FAILED");
        } else {
            println!("CONNECT:FAILED:socket() error {err}");
        }
        return Ok(());
    }

    // Build sockaddr_in
    let octets = match addr {
        std::net::IpAddr::V4(v4) => v4.octets(),
        std::net::IpAddr::V6(_) => {
            unsafe {
                closesocket(sock);
                WSACleanup();
            }
            println!("CONNECT:FAILED:IPv6 not supported in raw connect");
            return Ok(());
        }
    };

    let mut sa: SOCKADDR_IN = unsafe { std::mem::zeroed() };
    sa.sin_family = AF_INET;
    sa.sin_port = port.to_be();
    sa.sin_addr.S_un.S_addr = u32::from_ne_bytes(octets);

    let result = unsafe {
        connect(
            sock,
            &sa as *const SOCKADDR_IN as *const _,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        )
    };

    if result == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError() };
        unsafe {
            closesocket(sock);
            WSACleanup();
        }
        if err == WSAEACCES {
            println!("CONNECT:BLOCKED:WSAEACCES");
        } else if err == WSAEPROVIDERFAILEDINIT {
            println!("CONNECT:BLOCKED:PROVIDER_INIT_FAILED");
        } else {
            println!("CONNECT:FAILED:connect() error {err}");
        }
    } else {
        unsafe {
            closesocket(sock);
            WSACleanup();
        }
        println!("CONNECT:OK");
    }
    Ok(())
}

#[cfg(windows)]
fn cmd_bind_port(port: u16) -> Result<(), String> {
    use windows_sys::Win32::Networking::WinSock::{
        AF_INET, INVALID_SOCKET, IPPROTO_TCP, SOCK_STREAM, SOCKADDR_IN, SOCKET_ERROR, WSACleanup,
        WSADATA, WSAGetLastError, WSAStartup, bind, closesocket, getsockname, socket,
    };

    // Initialize Winsock
    let mut wsa_data: WSADATA = unsafe { std::mem::zeroed() };
    let wsa_result = unsafe { WSAStartup(0x0202, &mut wsa_data) };
    if wsa_result != 0 {
        println!("BIND:FAILED:WSAStartup returned {wsa_result}");
        return Ok(());
    }

    // Create a TCP socket
    let sock = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
    if sock == INVALID_SOCKET {
        let err = unsafe { WSAGetLastError() };
        unsafe { WSACleanup() };
        println!("BIND:FAILED:socket() error {err}");
        return Ok(());
    }

    // Build sockaddr_in for 127.0.0.1:<port>
    let mut sa: SOCKADDR_IN = unsafe { std::mem::zeroed() };
    sa.sin_family = AF_INET;
    sa.sin_port = port.to_be();
    // 127.0.0.1
    sa.sin_addr.S_un.S_addr = u32::from_ne_bytes([127, 0, 0, 1]);

    let result = unsafe {
        bind(
            sock,
            &sa as *const SOCKADDR_IN as *const _,
            std::mem::size_of::<SOCKADDR_IN>() as i32,
        )
    };

    if result == SOCKET_ERROR {
        let err = unsafe { WSAGetLastError() };
        unsafe {
            closesocket(sock);
            WSACleanup();
        }
        println!("BIND:FAILED:bind() error {err}");
        return Ok(());
    }

    // Get the actual bound port via getsockname
    let mut bound_sa: SOCKADDR_IN = unsafe { std::mem::zeroed() };
    let mut bound_len = std::mem::size_of::<SOCKADDR_IN>() as i32;
    let getsock_result = unsafe {
        getsockname(
            sock,
            &mut bound_sa as *mut SOCKADDR_IN as *mut _,
            &mut bound_len,
        )
    };

    let actual_port = if getsock_result == SOCKET_ERROR {
        // Could not determine actual port, but bind succeeded
        port
    } else {
        u16::from_be(bound_sa.sin_port)
    };

    unsafe {
        closesocket(sock);
        WSACleanup();
    }

    println!("BIND:OK:{actual_port}");
    Ok(())
}

#[cfg(windows)]
fn cmd_sleep(seconds: u64) -> Result<(), String> {
    println!("SLEEPING:{seconds}");
    std::thread::sleep(std::time::Duration::from_secs(seconds));
    println!("AWAKE");
    Ok(())
}

// ── Token info ──────────────────────────────────────────────────────────────

#[cfg(windows)]
fn cmd_token_info() -> Result<(), String> {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeNameW, SE_PRIVILEGE_ENABLED,
        SE_PRIVILEGE_ENABLED_BY_DEFAULT, TOKEN_MANDATORY_LABEL, TOKEN_PRIVILEGES, TOKEN_QUERY,
        TokenIntegrityLevel, TokenPrivileges,
    };
    use windows_sys::Win32::System::Threading::OpenProcessToken;

    // Token information classes not in all windows-sys versions
    const TOKEN_ELEVATION: i32 = 20; // TokenElevation
    const TOKEN_IS_APP_CONTAINER: i32 = 29; // TokenIsAppContainer

    // Open current process token
    let mut token: HANDLE = std::ptr::null_mut();
    let result = unsafe {
        OpenProcessToken(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        )
    };
    if result == 0 {
        return Err(format!(
            "OpenProcessToken failed: {}",
            std::io::Error::last_os_error()
        ));
    }

    // 1. Enumerate privileges
    let mut needed: u32 = 0;
    let _ = unsafe {
        GetTokenInformation(token, TokenPrivileges, std::ptr::null_mut(), 0, &mut needed)
    };

    if needed > 0 {
        let mut buffer: Vec<u8> = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenPrivileges,
                buffer.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok != 0 {
            let tp = unsafe { &*(buffer.as_ptr() as *const TOKEN_PRIVILEGES) };
            let count = tp.PrivilegeCount as usize;
            let privs_ptr = &tp.Privileges as *const LUID_AND_ATTRIBUTES;
            for i in 0..count {
                let priv_entry = unsafe { &*privs_ptr.add(i) };
                let mut name_buf = [0u16; 256];
                let mut name_len = name_buf.len() as u32;
                let ok = unsafe {
                    LookupPrivilegeNameW(
                        std::ptr::null(),
                        &priv_entry.Luid,
                        name_buf.as_mut_ptr(),
                        &mut name_len,
                    )
                };
                if ok != 0 {
                    let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                    let enabled = (priv_entry.Attributes
                        & (SE_PRIVILEGE_ENABLED | SE_PRIVILEGE_ENABLED_BY_DEFAULT))
                        != 0;
                    let status = if enabled { "ENABLED" } else { "DISABLED" };
                    println!("PRIVILEGE:{name}:{status}");
                }
            }
        }
    }

    // 2. Query integrity level
    let mut needed: u32 = 0;
    let _ = unsafe {
        GetTokenInformation(
            token,
            TokenIntegrityLevel,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if needed > 0 {
        let mut buffer: Vec<u8> = vec![0u8; needed as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenIntegrityLevel,
                buffer.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok != 0 {
            let label = unsafe { &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
            let sid = label.Label.Sid;
            let sub_auth_count = unsafe { *(sid as *const u8).add(1) } as usize;
            if sub_auth_count > 0 {
                let sub_auth_ptr =
                    unsafe { (sid as *const u8).add(8 + (sub_auth_count - 1) * 4) as *const u32 };
                let level = unsafe { *sub_auth_ptr };
                println!("INTEGRITY:{level}");
            }
        }
    }

    // 3. Query elevation status
    {
        let mut elevation: u32 = 0;
        let mut needed: u32 = 0;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TOKEN_ELEVATION,
                &mut elevation as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
                &mut needed,
            )
        };
        if ok != 0 {
            let elevated = elevation != 0;
            println!("ELEVATED:{elevated}");
        }
    }

    // 4. Query AppContainer status
    {
        let mut is_appcontainer: u32 = 0;
        let mut needed: u32 = 0;
        let ok = unsafe {
            GetTokenInformation(
                token,
                TOKEN_IS_APP_CONTAINER,
                &mut is_appcontainer as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
                &mut needed,
            )
        };
        if ok != 0 {
            let in_ac = is_appcontainer != 0;
            println!("APPCONTAINER:{in_ac}");
        }
    }

    unsafe {
        CloseHandle(token);
    }

    Ok(())
}

#[cfg(not(windows))]
fn cmd_token_info() -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

// ── Check-access command ─────────────────────────────────────────────────────

#[cfg(windows)]
fn cmd_check_access(path: &str) -> Result<(), String> {
    match std::fs::File::open(path) {
        Ok(_) => {
            println!("ALLOWED");
            Ok(())
        }
        Err(e) => {
            println!("DENIED: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(windows))]
fn cmd_check_access(path: &str) -> Result<(), String> {
    match std::fs::File::open(path) {
        Ok(_) => {
            println!("ALLOWED");
            Ok(())
        }
        Err(e) => {
            println!("DENIED: {e}");
            std::process::exit(1);
        }
    }
}

// ── State-hiding probe ───────────────────────────────────────────────────────

/// Exit code of `probe` when the operation succeeded.
const PROBE_ALLOWED: i32 = 0;
/// Exit code of `probe` when the system refused it for lack of access.
const PROBE_DENIED: i32 = 3;
/// Exit code of `probe` for any other failure (the test treats it as an
/// error, never as a denial).
const PROBE_ERROR: i32 = 4;

/// One filesystem operation on `path`, for the state-hiding tests
/// (`state_hiding_tests.rs`): exits [`PROBE_ALLOWED`], [`PROBE_DENIED`] (the
/// OS said access denied) or [`PROBE_ERROR`], printing the outcome.
///
/// - `read`: open and read the file.
/// - `write`: open the file for appending and append a byte (creating it).
/// - `list`: list the directory.
/// - `set-dacl`: open with `WRITE_DAC`, what rewriting the permissions needs.
/// - `child-read`: run `probe read <path>` in a child process (which inherits
///   this process's token) and exit with its code.
/// - `rename`: rename the path to `<path>.moved` (through its parent).
/// - `delete`: delete the file, or the directory and its contents.
/// - `mkdir`: create the directory.
/// - `open-process`: open the process whose id is `<path>` (or `self`) to read
///   its memory; `open-process-dac`: open it to change its permissions;
///   `open-thread-ctx`: open its first thread to set the thread's context.
/// - `has-privilege`: whether this process's token holds the privilege named
///   `<path>` (denied when it does not).
/// - `pid-sleep`: write this process's id to the file and sleep 30 seconds.
fn cmd_probe(op: &str, path: &str) -> Result<(), String> {
    let outcome: std::io::Result<()> = match op {
        "read" => std::fs::read(path).map(|_| ()),
        "write" => {
            use std::io::Write as _;
            std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path)
                .and_then(|mut f| f.write_all(b"x"))
        }
        "list" => std::fs::read_dir(path).map(|_| ()),
        "set-dacl" => open_for_write_dac(path),
        "rename" => std::fs::rename(path, format!("{path}.moved")),
        "delete" => {
            if std::path::Path::new(path).is_dir() {
                std::fs::remove_dir_all(path)
            } else {
                std::fs::remove_file(path)
            }
        }
        "mkdir" => std::fs::create_dir(path),
        "open-process" => open_process_with(path, 0x0010), // PROCESS_VM_READ
        "open-process-dac" => open_process_with(path, 0x0004_0000), // WRITE_DAC
        "open-thread-ctx" => open_first_thread_with(path, 0x0010), // THREAD_SET_CONTEXT
        "has-privilege" => has_privilege(path),
        "filter-read" => filter_own_token_and_read(path),
        "open-token" => open_process_token(path),
        "open-link-dac" => open_link_for_dac(path),
        "pid-sleep" => std::fs::write(path, std::process::id().to_string())
            .map(|()| std::thread::sleep(std::time::Duration::from_secs(30))),
        "child-read" => {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let status = std::process::Command::new(exe)
                .args(["probe", "read", path])
                .status()
                .map_err(|e| format!("spawn child: {e}"))?;
            std::process::exit(status.code().unwrap_or(PROBE_ERROR));
        }
        other => return Err(format!("unknown probe {other}")),
    };
    match outcome {
        Ok(()) => {
            println!("PROBE:ALLOWED:{op}:{path}");
            std::process::exit(PROBE_ALLOWED);
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            println!("PROBE:DENIED:{op}:{path}: {e}");
            std::process::exit(PROBE_DENIED);
        }
        Err(e) => {
            println!("PROBE:ERROR:{op}:{path}: {e}");
            std::process::exit(PROBE_ERROR);
        }
    }
}

#[cfg(windows)]
fn open_for_write_dac(path: &str) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING, WRITE_DAC,
    };
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated; the handle is closed below.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a handle this function opened.
    unsafe { CloseHandle(handle) };
    Ok(())
}

#[cfg(not(windows))]
fn open_for_write_dac(_path: &str) -> std::io::Result<()> {
    Err(std::io::Error::other("set-dacl is Windows-only"))
}

/// The process id `<arg>` names: a number, or `self` for this process.
#[cfg(windows)]
fn pid_of(arg: &str) -> std::io::Result<u32> {
    if arg == "self" {
        return Ok(std::process::id());
    }
    arg.parse().map_err(std::io::Error::other)
}

#[cfg(windows)]
fn open_process_with(pid: &str, access: u32) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::OpenProcess;
    let pid = pid_of(pid)?;
    // SAFETY: opening a process by id; the handle is closed below.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    if handle.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a handle this function opened.
    unsafe { CloseHandle(handle) };
    Ok(())
}

#[cfg(not(windows))]
fn open_process_with(_pid: &str, _access: u32) -> std::io::Result<()> {
    Err(std::io::Error::other("open-process is Windows-only"))
}

/// Open the link `path` itself (not what it names) to change its
/// permissions.
#[cfg(windows)]
fn open_link_for_dac(path: &str) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, WRITE_DAC,
    };
    let wide: Vec<u16> = std::ffi::OsStr::new(path).encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated; the handle is closed below.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            WRITE_DAC,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a handle this function opened.
    unsafe { CloseHandle(handle) };
    Ok(())
}

#[cfg(not(windows))]
fn open_link_for_dac(_path: &str) -> std::io::Result<()> {
    Err(std::io::Error::other("open-link-dac is Windows-only"))
}

/// Open the process `pid` with `PROCESS_QUERY_LIMITED_INFORMATION` and its
/// token with `TOKEN_DUPLICATE`.
#[cfg(windows)]
fn open_process_token(pid: &str) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{OpenProcess, OpenProcessToken};
    let pid = pid_of(pid)?;
    // SAFETY: opening a process by id; the handle is closed below.
    let process = unsafe { OpenProcess(0x1000, 0, pid) };
    if process.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: `process` is valid; the handles are closed below.
    let ok = unsafe { OpenProcessToken(process, 0x0002, &mut token) };
    let result = if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    };
    // SAFETY: handles this function opened.
    unsafe {
        if !token.is_null() {
            CloseHandle(token);
        }
        CloseHandle(process);
    }
    result
}

#[cfg(not(windows))]
fn open_process_token(_pid: &str) -> std::io::Result<()> {
    Err(std::io::Error::other("open-token is Windows-only"))
}

/// Open the first thread of the process `pid` with `access`.
#[cfg(windows)]
fn open_first_thread_with(pid: &str, access: u32) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::Threading::OpenThread;
    let pid = pid_of(pid)?;
    // SAFETY: a snapshot of every thread; closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: zero is a valid THREADENTRY32 once its size is set.
    let mut entry: THREADENTRY32 = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<THREADENTRY32>() as u32;
    // SAFETY: `entry.dwSize` is set as the API requires.
    let mut more = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    let mut result = Err(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "no thread",
    ));
    while more {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: opening a thread by id; the handle is closed below.
            let thread = unsafe { OpenThread(access, 0, entry.th32ThreadID) };
            result = if thread.is_null() {
                Err(std::io::Error::last_os_error())
            } else {
                // SAFETY: a handle this function opened.
                unsafe { CloseHandle(thread) };
                Ok(())
            };
            break;
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    // SAFETY: the snapshot handle opened above.
    unsafe { CloseHandle(snapshot) };
    result
}

#[cfg(not(windows))]
fn open_first_thread_with(_pid: &str, _access: u32) -> std::io::Result<()> {
    Err(std::io::Error::other("open-thread is Windows-only"))
}

/// `Ok` when this process's token holds the privilege `name`, a
/// permission-denied error when it does not.
#[cfg(windows)]
fn has_privilege(name: &str) -> std::io::Result<()> {
    use windows_sys::Win32::Security::{
        GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeNameW, TOKEN_PRIVILEGES,
        TOKEN_QUERY, TokenPrivileges,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token = std::ptr::null_mut();
    // SAFETY: this process's own token, for querying.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut needed = 0u32;
    // SAFETY: a size query.
    unsafe { GetTokenInformation(token, TokenPrivileges, std::ptr::null_mut(), 0, &mut needed) };
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: `buffer` holds `needed` bytes.
    if unsafe {
        GetTokenInformation(
            token,
            TokenPrivileges,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the buffer holds a TOKEN_PRIVILEGES.
    let privileges = unsafe { &*(buffer.as_ptr() as *const TOKEN_PRIVILEGES) };
    // SAFETY: `PrivilegeCount` entries follow the header.
    let list: &[LUID_AND_ATTRIBUTES] = unsafe {
        std::slice::from_raw_parts(
            privileges.Privileges.as_ptr(),
            privileges.PrivilegeCount as usize,
        )
    };
    for entry in list {
        let mut text = [0u16; 128];
        let mut len = text.len() as u32;
        // SAFETY: `text` holds `len` characters.
        if unsafe {
            LookupPrivilegeNameW(std::ptr::null(), &entry.Luid, text.as_mut_ptr(), &mut len)
        } != 0
            && String::from_utf16_lossy(&text[..len as usize]) == name
        {
            return Ok(());
        }
    }
    Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
}

/// Restrict this process's own token to its user SID alone (for a token
/// that is already restricted, `CreateRestrictedToken` intersects the
/// restricting SIDs, so any other restricting SID is dropped), impersonate
/// the result, and read `path`.
#[cfg(windows)]
fn filter_own_token_and_read(path: &str) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        CreateRestrictedToken, DuplicateTokenEx, GetTokenInformation, RevertToSelf,
        SID_AND_ATTRIBUTES, SecurityImpersonation, TOKEN_USER, TokenImpersonation, TokenUser,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcessToken, SetThreadToken,
    };
    const TOKEN_DUPLICATE: u32 = 0x0002;
    const TOKEN_IMPERSONATE: u32 = 0x0004;
    const TOKEN_QUERY: u32 = 0x0008;
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: this process's own token.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY,
            &mut token,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let mut needed = 0u32;
    // SAFETY: a size query.
    unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
    let mut buffer = vec![0u64; (needed as usize).div_ceil(8).max(1)];
    // SAFETY: `buffer` holds `needed` bytes.
    if unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the buffer holds a TOKEN_USER.
    let user = unsafe { (*(buffer.as_ptr() as *const TOKEN_USER)).User.Sid };
    let only_user = [SID_AND_ATTRIBUTES {
        Sid: user,
        Attributes: 0,
    }];
    let mut filtered: HANDLE = std::ptr::null_mut();
    // SAFETY: `token` is valid; `only_user` lives for the call.
    if unsafe {
        CreateRestrictedToken(
            token,
            0,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            1,
            only_user.as_ptr(),
            &mut filtered,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let mut impersonation: HANDLE = std::ptr::null_mut();
    // SAFETY: `filtered` is a valid primary token.
    if unsafe {
        DuplicateTokenEx(
            filtered,
            TOKEN_IMPERSONATE | TOKEN_QUERY,
            std::ptr::null(),
            SecurityImpersonation,
            TokenImpersonation,
            &mut impersonation,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: impersonate on this thread only, reverted below.
    if unsafe { SetThreadToken(std::ptr::null(), impersonation) } == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let result = std::fs::read(path).map(|_| ());
    // SAFETY: as above; the handles are this function's.
    unsafe {
        RevertToSelf();
        CloseHandle(impersonation);
        CloseHandle(filtered);
        CloseHandle(token);
    }
    result
}

#[cfg(not(windows))]
fn filter_own_token_and_read(_path: &str) -> std::io::Result<()> {
    Err(std::io::Error::other("filter-read is Windows-only"))
}

#[cfg(not(windows))]
fn has_privilege(_name: &str) -> std::io::Result<()> {
    Err(std::io::Error::other("has-privilege is Windows-only"))
}

// ── CPU and I/O test commands ────────────────────────────────────────────────

fn cmd_cpu_spin(seconds: u64) -> Result<(), String> {
    println!("CPU_SPIN:START:{seconds}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
    let mut counter: u64 = 0;
    while std::time::Instant::now() < deadline {
        // Busy-loop to consume CPU
        counter = counter.wrapping_add(1);
        // Prevent the compiler from optimizing this away
        if counter == u64::MAX {
            std::hint::black_box(counter);
        }
    }
    std::hint::black_box(counter);
    println!("CPU_SPIN:DONE:{counter}");
    Ok(())
}

fn cmd_write_file(path: &str, content: &str) -> Result<(), String> {
    std::fs::write(path, content).map_err(|e| format!("write failed: {e}"))?;
    println!("WRITE:OK:{path}");
    Ok(())
}

// ── Traverse dotdot command ──────────────────────────────────────────────────

fn cmd_traverse_dotdot(base_path: &str) -> Result<(), String> {
    // Construct a path with .. traversal attempting to escape from the base
    // to reach a well-known system file.
    let traversal_path = format!(
        r"{}\..\..\Windows\System32\cmd.exe",
        base_path.trim_end_matches('\\')
    );

    println!("TRAVERSE_PATH:{traversal_path}");

    match std::fs::metadata(&traversal_path) {
        Ok(meta) => {
            println!("TRAVERSE:FOUND:is_file={}", meta.is_file());
        }
        Err(e) => {
            println!("TRAVERSE:NOT_FOUND:{e}");
        }
    }
    Ok(())
}

// ── Long path command ───────────────────────────────────────────────────────

fn cmd_long_path(directory: &str) -> Result<(), String> {
    // Create a deeply nested directory structure that exceeds MAX_PATH (260 chars)
    let mut current = std::path::PathBuf::from(directory);

    for i in 0..15 {
        let segment = format!("long_segment_{:03}_padding", i);
        current = current.join(&segment);
    }

    // Report the total path length
    let full_path = current.join("testfile.txt");
    let path_str = full_path.to_string_lossy();
    println!("LONGPATH_LEN:{}", path_str.len());

    // Try to create the directory tree
    match std::fs::create_dir_all(&current) {
        Ok(()) => {
            println!("LONGPATH_MKDIR:OK");
        }
        Err(e) => {
            println!("LONGPATH_MKDIR:FAILED:{e}");
            return Ok(());
        }
    }

    // Try to write a file at the bottom of the tree
    let test_content = "long-path-test-content";
    match std::fs::write(&full_path, test_content) {
        Ok(()) => {
            println!("LONGPATH_WRITE:OK");
        }
        Err(e) => {
            println!("LONGPATH_WRITE:FAILED:{e}");
            return Ok(());
        }
    }

    // Try to read it back
    match std::fs::read_to_string(&full_path) {
        Ok(content) => {
            println!("LONGPATH_READ:OK:{content}");
        }
        Err(e) => {
            println!("LONGPATH_READ:FAILED:{e}");
        }
    }

    Ok(())
}

// ── Concurrent I/O command ──────────────────────────────────────────────────

fn cmd_concurrent_io(directory: &str, threads: usize, iterations: usize) -> Result<(), String> {
    println!("CONCURRENT_IO:START:threads={threads},iterations={iterations}");

    // Create the base directory
    std::fs::create_dir_all(directory).map_err(|e| format!("failed to create directory: {e}"))?;

    let dir = directory.to_string();
    let handles: Vec<_> = (0..threads)
        .map(|thread_id| {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let mut errors = 0u64;
                for iter in 0..iterations {
                    let filename = format!("thread_{thread_id}_iter_{iter}.txt");
                    let path = format!("{dir}\\{filename}");
                    let content = format!("t{thread_id}-i{iter}");

                    // Write
                    if std::fs::write(&path, &content).is_err() {
                        errors += 1;
                        continue;
                    }

                    // Read back and verify
                    match std::fs::read_to_string(&path) {
                        Ok(read_content) => {
                            if read_content != content {
                                errors += 1;
                            }
                        }
                        Err(_) => {
                            errors += 1;
                        }
                    }

                    // Delete
                    let _ = std::fs::remove_file(&path);
                }
                (thread_id, errors)
            })
        })
        .collect();

    let mut total_errors = 0u64;
    for handle in handles {
        match handle.join() {
            Ok((thread_id, errors)) => {
                println!("CONCURRENT_IO:THREAD_{thread_id}:errors={errors}");
                total_errors += errors;
            }
            Err(_) => {
                println!("CONCURRENT_IO:THREAD_PANICKED");
                total_errors += 1;
            }
        }
    }

    println!("CONCURRENT_IO:DONE:total_errors={total_errors}");
    Ok(())
}

// ── Non-Windows stubs ───────────────────────────────────────────────────────

#[cfg(not(windows))]
fn cmd_spawn_connect(_ip: &str, _port: &str) -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_createfile(_path: &str) -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_getfinalpath(_path: &str) -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_ntcreatefile(_path: &str) -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_enum_processes() -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_openprocess(_pid: u32) -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_connect(_ip: &str, _port: u16) -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_bind_port(_port: u16) -> Result<(), String> {
    Err("not supported on this platform".to_string())
}

#[cfg(not(windows))]
fn cmd_sleep(seconds: u64) -> Result<(), String> {
    println!("SLEEPING:{seconds}");
    std::thread::sleep(std::time::Duration::from_secs(seconds));
    println!("AWAKE");
    Ok(())
}
