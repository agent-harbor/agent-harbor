// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HTTP GET through WinHTTP (bpp-windows-updater-question.md §3.3, §3.8):
//!
//! - the system proxy (`WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`), with the
//!   user's default credentials for an authenticating proxy (as install.ps1
//!   does on Windows PowerShell 5.1);
//! - HTTPS only, TLS 1.2 or later, except a loopback `http` feed;
//! - automatic redirects off: a redirect is followed only to the same
//!   scheme, host and port (`feed::resolve_redirect`), at most five times;
//! - nothing about the proxy, its credentials or the headers is logged.
//!
//! <https://learn.microsoft.com/windows/win32/winhttp/winhttp-sessions-overview>
//! <https://learn.microsoft.com/windows/win32/winhttp/authentication-in-winhttp>

use super::util::{from_wide, last_error, wide};
use crate::feed::{Url, parse_url, resolve_redirect};
use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_AUTH_SCHEME_NEGOTIATE, WINHTTP_AUTH_SCHEME_NTLM,
    WINHTTP_AUTH_TARGET_PROXY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_LOW, WINHTTP_DISABLE_COOKIES,
    WINHTTP_FLAG_SECURE, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2, WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
    WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_OPTION_DISABLE_FEATURE,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
    WINHTTP_OPTION_SECURE_PROTOCOLS, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryAuthSchemes,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetCredentials, WinHttpSetOption,
};

/// A failed request: the HTTP status when the server answered, else none.
#[derive(Debug, Clone)]
pub struct HttpError {
    pub status: Option<u32>,
    pub message: String,
}

impl HttpError {
    fn net(what: &str) -> HttpError {
        HttpError {
            status: None,
            message: last_error(what),
        }
    }
}

/// A WinHTTP handle, closed when dropped.
struct H(*mut core::ffi::c_void);

impl Drop for H {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a handle this value owns.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

fn set_u32(h: &H, option: u32, value: u32) -> bool {
    // SAFETY: a valid handle and a 4-byte option value.
    unsafe {
        WinHttpSetOption(
            h.0,
            option,
            (&value as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        ) != 0
    }
}

fn query_number(req: &H, info: u32) -> Option<u32> {
    let mut v = 0u32;
    let mut len = 4u32;
    // SAFETY: a 4-byte buffer for a numeric header.
    let ok = unsafe {
        WinHttpQueryHeaders(
            req.0,
            info | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut v as *mut u32).cast(),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(v)
}

fn query_number64(req: &H, info: u32) -> Option<u64> {
    let mut v = 0u64;
    let mut len = 8u32;
    // SAFETY: an 8-byte buffer for a 64-bit numeric header.
    let ok = unsafe {
        WinHttpQueryHeaders(
            req.0,
            info | WINHTTP_QUERY_FLAG_NUMBER64,
            std::ptr::null(),
            (&mut v as *mut u64).cast(),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(v)
}

fn query_string(req: &H, info: u32) -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: the buffer holds `len` bytes.
    let ok = unsafe {
        WinHttpQueryHeaders(
            req.0,
            info,
            std::ptr::null(),
            buf.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then(|| from_wide(&buf[..(len as usize / 2).min(buf.len())]))
}

/// An open HTTP session.
pub struct Client {
    session: H,
}

/// A response whose body is being read.
pub struct Response {
    _connect: H,
    request: H,
    /// The length the server announced, if any.
    pub content_length: Option<u64>,
}

impl Response {
    /// Reads the next part of the body; 0 at the end.
    pub fn read(&mut self, buf: &mut [u8]) -> Result<usize, HttpError> {
        let mut n = 0u32;
        // SAFETY: the buffer holds `buf.len()` bytes.
        let ok = unsafe {
            WinHttpReadData(
                self.request.0,
                buf.as_mut_ptr().cast(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut n,
            )
        };
        if ok == 0 {
            return Err(HttpError::net("the download was interrupted"));
        }
        Ok(n as usize)
    }
}

impl Client {
    /// Opens a session that uses the system proxy.
    pub fn new() -> Result<Client, HttpError> {
        let agent = wide(&format!("AgentHarborUpdater/{}", env!("CARGO_PKG_VERSION")));
        // SAFETY: a valid agent string; no explicit proxy.
        let session = H(unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        });
        if session.0.is_null() {
            return Err(HttpError::net("WinHTTP cannot be opened"));
        }
        // TLS 1.2 and 1.3; Windows versions without 1.3 refuse the pair, so
        // fall back to 1.2 alone.
        if !set_u32(
            &session,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2 | WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_3,
        ) && !set_u32(
            &session,
            WINHTTP_OPTION_SECURE_PROTOCOLS,
            WINHTTP_FLAG_SECURE_PROTOCOL_TLS1_2,
        ) {
            return Err(HttpError::net("TLS 1.2 cannot be required"));
        }
        Ok(Client { session })
    }

    fn send(&self, url: &Url) -> Result<(H, H), HttpError> {
        if !url.secure && !url.is_loopback() {
            return Err(HttpError {
                status: None,
                message: format!("{} is not HTTPS", url.render()),
            });
        }
        let host = wide(&url.host);
        // SAFETY: an open session and a valid host string.
        let connect = H(unsafe { WinHttpConnect(self.session.0, host.as_ptr(), url.port, 0) });
        if connect.0.is_null() {
            return Err(HttpError::net(&format!("{} cannot be reached", url.host)));
        }
        let verb = wide("GET");
        let path = wide(&url.path);
        let flags = if url.secure { WINHTTP_FLAG_SECURE } else { 0 };
        // SAFETY: an open connection and valid strings; default accept types.
        let request = H(unsafe {
            WinHttpOpenRequest(
                connect.0,
                verb.as_ptr(),
                path.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                flags,
            )
        });
        if request.0.is_null() {
            return Err(HttpError::net("the request cannot be created"));
        }
        set_u32(
            &request,
            WINHTTP_OPTION_REDIRECT_POLICY,
            WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        );
        set_u32(
            &request,
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_COOKIES,
        );
        // Integrated authentication with the logged-on user's credentials,
        // for the proxy (a proxy is always "low" security level's target).
        set_u32(
            &request,
            WINHTTP_OPTION_AUTOLOGON_POLICY,
            WINHTTP_AUTOLOGON_SECURITY_LEVEL_LOW,
        );
        let mut proxy_auth_tried = false;
        loop {
            // SAFETY: an open request without extra headers or body.
            let sent = unsafe {
                WinHttpSendRequest(request.0, std::ptr::null(), 0, std::ptr::null(), 0, 0, 0)
            };
            if sent == 0 {
                return Err(HttpError::net(&format!(
                    "{} cannot be reached",
                    url.render()
                )));
            }
            // SAFETY: a sent request.
            if unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) } == 0 {
                return Err(HttpError::net(&format!("{} did not answer", url.render())));
            }
            let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
            if status == 407 && !proxy_auth_tried {
                proxy_auth_tried = true;
                let (mut supported, mut first, mut target) = (0u32, 0u32, 0u32);
                // SAFETY: a request that answered 407.
                let ok = unsafe {
                    WinHttpQueryAuthSchemes(request.0, &mut supported, &mut first, &mut target)
                };
                let scheme = if supported & WINHTTP_AUTH_SCHEME_NEGOTIATE != 0 {
                    WINHTTP_AUTH_SCHEME_NEGOTIATE
                } else {
                    WINHTTP_AUTH_SCHEME_NTLM
                };
                if ok != 0
                    && supported & (WINHTTP_AUTH_SCHEME_NEGOTIATE | WINHTTP_AUTH_SCHEME_NTLM) != 0
                {
                    // Null name and password: the default credentials.
                    // SAFETY: a request that answered 407.
                    unsafe {
                        WinHttpSetCredentials(
                            request.0,
                            WINHTTP_AUTH_TARGET_PROXY,
                            scheme,
                            std::ptr::null(),
                            std::ptr::null(),
                            std::ptr::null_mut(),
                        )
                    };
                    continue;
                }
            }
            return Ok((connect, request));
        }
    }

    /// Sends a GET, following same-origin redirects, and returns the
    /// response once its status is 200.
    pub fn get(&self, url_text: &str) -> Result<Response, HttpError> {
        let mut url = parse_url(url_text).map_err(|m| HttpError {
            status: None,
            message: m,
        })?;
        for _ in 0..=5 {
            let (connect, request) = self.send(&url)?;
            let status = query_number(&request, WINHTTP_QUERY_STATUS_CODE).unwrap_or(0);
            match status {
                200 => {
                    return Ok(Response {
                        content_length: query_number64(&request, WINHTTP_QUERY_CONTENT_LENGTH),
                        _connect: connect,
                        request,
                    });
                }
                301 | 302 | 303 | 307 | 308 => {
                    let location =
                        query_string(&request, WINHTTP_QUERY_LOCATION).unwrap_or_default();
                    url = resolve_redirect(&url, &location).map_err(|m| HttpError {
                        status: Some(status),
                        message: m,
                    })?;
                }
                _ => {
                    return Err(HttpError {
                        status: Some(status),
                        message: format!("{} answered HTTP {status}", url.render()),
                    });
                }
            }
        }
        Err(HttpError {
            status: None,
            message: format!("{url_text} redirects too many times"),
        })
    }

    /// GETs a small text (at most `limit` bytes).
    pub fn get_text(&self, url: &str, limit: usize) -> Result<String, HttpError> {
        let mut r = self.get(url)?;
        let mut body = Vec::new();
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let n = r.read(&mut buf)?;
            if n == 0 {
                break;
            }
            body.extend_from_slice(&buf[..n]);
            if body.len() > limit {
                return Err(HttpError {
                    status: None,
                    message: format!("{url} is larger than {limit} bytes"),
                });
            }
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    }
}
