// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Network isolation hooks for the sandbox interpose shim.
//!
//! Restricts network access based on the configured policy:
//! - `block_all`: All network calls fail
//! - `loopback_only` (default): Only 127.0.0.1/::1 connections allowed
//! - `allow_list`: Custom allow list (future)
#![allow(non_snake_case)]

#[cfg(windows)]
mod windows_hooks {
    use crate::NET_POLICY;
    use crate::config::NetPolicy;
    use std::ffi::c_void;

    // Winsock error codes
    const WSAEACCES: i32 = 10013;
    const SOCKET_ERROR: i32 = -1;

    // Address families
    const AF_INET: i32 = 2;
    const AF_INET6: i32 = 23;

    fn get_policy() -> NetPolicy {
        NET_POLICY.get().copied().unwrap_or(NetPolicy::LoopbackOnly)
    }

    /// Set the last Winsock error code.
    ///
    /// # Safety
    ///
    /// Calls WSASetLastError which is always safe to call.
    unsafe fn set_wsa_error(err: i32) {
        // WSASetLastError is in ws2_32.dll
        extern "system" {
            fn WSASetLastError(iError: i32);
        }
        WSASetLastError(err);
    }

    /// Check if a sockaddr points to a loopback address.
    ///
    /// # Safety
    ///
    /// `addr` must point to a valid sockaddr structure of at least `addrlen` bytes.
    unsafe fn is_loopback(addr: *const c_void, addrlen: i32) -> bool {
        if addr.is_null() || addrlen < 2 {
            return false;
        }

        let family = *(addr as *const u16);

        if family as i32 == AF_INET && addrlen >= 8 {
            // sockaddr_in: family(2) + port(2) + addr(4)
            let addr_bytes = std::slice::from_raw_parts((addr as *const u8).add(4), 4);
            return addr_bytes[0] == 127; // 127.x.x.x
        }

        if family as i32 == AF_INET6 && addrlen >= 28 {
            // sockaddr_in6: family(2) + port(2) + flowinfo(4) + addr(16) + scope(4)
            let addr_bytes = std::slice::from_raw_parts((addr as *const u8).add(8), 16);
            // ::1
            let is_ipv6_loopback = addr_bytes[..15].iter().all(|&b| b == 0) && addr_bytes[15] == 1;
            // ::ffff:127.x.x.x (IPv4-mapped)
            let is_v4_mapped = addr_bytes[..10].iter().all(|&b| b == 0)
                && addr_bytes[10] == 0xff
                && addr_bytes[11] == 0xff
                && addr_bytes[12] == 127;
            return is_ipv6_loopback || is_v4_mapped;
        }

        false
    }

    /// Extract the port number (in host byte order) from a sockaddr.
    ///
    /// # Safety
    ///
    /// `addr` must point to a valid sockaddr structure of at least `addrlen` bytes.
    unsafe fn extract_port(addr: *const c_void, addrlen: i32) -> Option<u16> {
        if addr.is_null() || addrlen < 4 {
            return None;
        }

        let family = *(addr as *const u16);

        if family as i32 == AF_INET && addrlen >= 8 {
            // sockaddr_in: family(2) + port(2, network byte order) + addr(4)
            let port_be = *((addr as *const u8).add(2) as *const u16);
            return Some(u16::from_be(port_be));
        }

        if family as i32 == AF_INET6 && addrlen >= 28 {
            // sockaddr_in6: family(2) + port(2, network byte order) + flowinfo(4) + addr(16) + scope(4)
            let port_be = *((addr as *const u8).add(2) as *const u16);
            return Some(u16::from_be(port_be));
        }

        None
    }

    /// Create a copy of a sockaddr with the port replaced.
    ///
    /// Returns a Vec<u8> containing the modified sockaddr, or None if the
    /// address family is not recognized.
    ///
    /// # Safety
    ///
    /// `addr` must point to a valid sockaddr structure of at least `addrlen` bytes.
    unsafe fn copy_sockaddr_with_port(
        addr: *const c_void,
        addrlen: i32,
        new_port: u16,
    ) -> Option<Vec<u8>> {
        if addr.is_null() || addrlen < 4 {
            return None;
        }

        let family = *(addr as *const u16);

        if (family as i32 == AF_INET && addrlen >= 8)
            || (family as i32 == AF_INET6 && addrlen >= 28)
        {
            let mut buf = vec![0u8; addrlen as usize];
            std::ptr::copy_nonoverlapping(addr as *const u8, buf.as_mut_ptr(), addrlen as usize);
            // Port is at offset 2 in both sockaddr_in and sockaddr_in6, in network byte order
            let port_be = new_port.to_be();
            let port_bytes = port_be.to_ne_bytes();
            buf[2] = port_bytes[0];
            buf[3] = port_bytes[1];
            return Some(buf);
        }

        None
    }

    /// Check if a connection should be allowed based on the current policy.
    ///
    /// # Safety
    ///
    /// `addr` must point to a valid sockaddr.
    unsafe fn should_allow_connection(addr: *const c_void, addrlen: i32) -> bool {
        match get_policy() {
            NetPolicy::BlockAll => false,
            NetPolicy::LoopbackOnly => is_loopback(addr, addrlen),
            NetPolicy::AllowList => {
                // Future: check allow list
                // For now, treat as loopback-only
                is_loopback(addr, addrlen)
            }
            // `--allow-network true`: outbound is permitted (spec §7.1).
            NetPolicy::AllowAll => true,
        }
    }

    // ── connect ──────────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn connect(
            s: usize,
            name: *const c_void,
            namelen: i32
        ) -> i32 => sandbox_connect {
            if !should_allow_connection(name, namelen) {
                set_wsa_error(WSAEACCES);
                return SOCKET_ERROR;
            }

            // Port window rewriting for loopback connections
            if let Some(pw) = crate::get_port_window() {
                if is_loopback(name, namelen) {
                    if let Some(port) = extract_port(name, namelen) {
                        // Only rewrite non-zero ports that are outside the window
                        if port != 0
                            && !(port >= pw.base
                                && port < pw.base.saturating_add(pw.count))
                        {
                            let new_port = crate::rewrite_port(port);
                            if let Some(modified) =
                                copy_sockaddr_with_port(name, namelen, new_port)
                            {
                                crate::debug(&format!(
                                    "connect: port rewrite {} -> {} (window {}..{})",
                                    port,
                                    new_port,
                                    pw.base,
                                    pw.base.saturating_add(pw.count)
                                ));
                                return stackable_hooks::call_next!(
                                    s,
                                    modified.as_ptr() as *const c_void,
                                    namelen
                                );
                            }
                        }
                    }
                }
            }

            stackable_hooks::call_next!(s, name, namelen)
        }
    }

    // ── WSAConnect ───────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn WSAConnect(
            s: usize,
            name: *const c_void,
            namelen: i32,
            lpCallerData: *const c_void,
            lpCalleeData: *mut c_void,
            lpSQOS: *const c_void,
            lpGQOS: *const c_void
        ) -> i32 => sandbox_WSAConnect {
            if !should_allow_connection(name, namelen) {
                set_wsa_error(WSAEACCES);
                return SOCKET_ERROR;
            }

            // Port window rewriting for loopback connections
            if let Some(pw) = crate::get_port_window() {
                if is_loopback(name, namelen) {
                    if let Some(port) = extract_port(name, namelen) {
                        if port != 0
                            && !(port >= pw.base
                                && port < pw.base.saturating_add(pw.count))
                        {
                            let new_port = crate::rewrite_port(port);
                            if let Some(modified) =
                                copy_sockaddr_with_port(name, namelen, new_port)
                            {
                                crate::debug(&format!(
                                    "WSAConnect: port rewrite {} -> {} (window {}..{})",
                                    port,
                                    new_port,
                                    pw.base,
                                    pw.base.saturating_add(pw.count)
                                ));
                                return stackable_hooks::call_next!(
                                    s,
                                    modified.as_ptr() as *const c_void,
                                    namelen,
                                    lpCallerData,
                                    lpCalleeData,
                                    lpSQOS,
                                    lpGQOS
                                );
                            }
                        }
                    }
                }
            }

            stackable_hooks::call_next!(
                s, name, namelen, lpCallerData, lpCalleeData, lpSQOS, lpGQOS
            )
        }
    }

    // ── bind ─────────────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn bind(
            s: usize,
            name: *const c_void,
            namelen: i32
        ) -> i32 => sandbox_bind {
            let policy = get_policy();
            if matches!(policy, NetPolicy::BlockAll) {
                set_wsa_error(WSAEACCES);
                return SOCKET_ERROR;
            }

            // For loopback_only, restrict bind to loopback addresses
            if matches!(policy, NetPolicy::LoopbackOnly) && !is_loopback(name, namelen) {
                // Allow binding to INADDR_ANY (0.0.0.0) or in6addr_any (::)
                // since the connect hook will block outgoing connections anyway
                let allow_any = if !name.is_null() && namelen >= 2 {
                    let family = *(name as *const u16);
                    if family as i32 == AF_INET && namelen >= 8 {
                        let addr_bytes = std::slice::from_raw_parts(
                            (name as *const u8).add(4), 4
                        );
                        addr_bytes.iter().all(|&b| b == 0) // 0.0.0.0
                    } else if family as i32 == AF_INET6 && namelen >= 28 {
                        let addr_bytes = std::slice::from_raw_parts(
                            (name as *const u8).add(8), 16
                        );
                        addr_bytes.iter().all(|&b| b == 0) // ::
                    } else {
                        false
                    }
                } else {
                    false
                };

                if !allow_any {
                    set_wsa_error(WSAEACCES);
                    return SOCKET_ERROR;
                }
            }

            // Port window enforcement and rewriting for bind
            if let Some(pw) = crate::get_port_window() {
                if let Some(port) = extract_port(name, namelen) {
                    // Port 0 means "let the OS pick" — no restriction
                    if port != 0 {
                        // If port is already within the window, allow as-is
                        if port >= pw.base && port < pw.base.saturating_add(pw.count) {
                            return stackable_hooks::call_next!(s, name, namelen);
                        }
                        // Port is outside the window — rewrite it
                        let new_port = crate::rewrite_port(port);
                        if let Some(modified) =
                            copy_sockaddr_with_port(name, namelen, new_port)
                        {
                            crate::debug(&format!(
                                "bind: port rewrite {} -> {} (window {}..{})",
                                port,
                                new_port,
                                pw.base,
                                pw.base.saturating_add(pw.count)
                            ));
                            return stackable_hooks::call_next!(
                                s,
                                modified.as_ptr() as *const c_void,
                                namelen
                            );
                        }
                    }
                }
            }

            stackable_hooks::call_next!(s, name, namelen)
        }
    }

    // ── sendto ───────────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn sendto(
            s: usize,
            buf: *const u8,
            len: i32,
            flags: i32,
            to: *const c_void,
            tolen: i32
        ) -> i32 => sandbox_sendto {
            // If a destination address is specified, check it
            if !to.is_null() && tolen > 0 && !should_allow_connection(to, tolen) {
                set_wsa_error(WSAEACCES);
                return SOCKET_ERROR;
            }

            stackable_hooks::call_next!(s, buf, len, flags, to, tolen)
        }
    }

    // ── getaddrinfo ──────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn getaddrinfo(
            pNodeName: *const u8,
            pServiceName: *const u8,
            pHints: *const c_void,
            ppResult: *mut *mut c_void
        ) -> i32 => sandbox_getaddrinfo {
            let policy = get_policy();
            if matches!(policy, NetPolicy::BlockAll) {
                // EAI_FAIL = 11003 on Windows (WSANO_RECOVERY)
                return 11003;
            }

            // Allow DNS resolution but the connect hook will block non-loopback
            stackable_hooks::call_next!(pNodeName, pServiceName, pHints, ppResult)
        }
    }

    // ── GetAddrInfoW ─────────────────────────────────────────────────────

    stackable_hooks::hook! {
        unsafe fn GetAddrInfoW(
            pNodeName: *const u16,
            pServiceName: *const u16,
            pHints: *const c_void,
            ppResult: *mut *mut c_void
        ) -> i32 => sandbox_GetAddrInfoW {
            let policy = get_policy();
            if matches!(policy, NetPolicy::BlockAll) {
                return 11003;
            }

            stackable_hooks::call_next!(pNodeName, pServiceName, pHints, ppResult)
        }
    }
}
