// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loopback static HTTP server (with HTTP `Range` support and native zstd
//! chunk decompression), headless Chromium/CDP frame-stepping driver, and
//! direct `ffmpeg` stdin raw-RGBA pipe for deterministic 4K60 video export
//! (`specs/Infinite-Canvas-Session-Replay.md` §2 `ICSR-AREQ11`, §7.3).

use std::fs::{self, File};
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_canvas_replay::{
    ChoreographyDocument, CompressionKind, decompress_bytes, serialize_choreography_json,
};
use ah_process_output::ReliableWaitWithOutput as _;
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// Maximum CDP WebSocket message/frame size (128 MiB, plenty for 4K lossless PNGs).
const CDP_MAX_WS_BYTES: usize = 128 * 1024 * 1024;

/// Timeout waiting for Chromium to print its DevTools WebSocket URL.
const CHROMIUM_STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout waiting for the viewer page to signal `window.__AH_REPLAY_READY__ = true`.
const VIEWER_READY_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout for any single CDP command / frame step.
const CDP_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Video output codec supported by `ah replay canvas export`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportCodec {
    H264,
    Hevc,
    Prores,
    Raw,
}

impl ExportCodec {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
            Self::Prores => "prores",
            Self::Raw => "raw",
        }
    }
}

/// Renderer backend override passed to the browser viewer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportRendererMode {
    Auto,
    Webgl2,
    Canvas2d,
}

impl ExportRendererMode {
    pub fn query_param(self) -> Option<&'static str> {
        match self {
            Self::Auto => None,
            Self::Webgl2 => Some("webgl2"),
            Self::Canvas2d => Some("canvas2d"),
        }
    }
}

/// Resolved static viewer source for `serve` and `export`.
#[derive(Debug, Clone)]
pub enum ViewerSource {
    /// Built `@agent-harbor/canvas-replay/dist` directory containing `export/index.js`.
    ModuleDist(PathBuf),
    /// Standalone static viewer directory containing `index.html`.
    StaticDir(PathBuf),
    /// Zero-config embedded viewer HTML/JS compiled directly into `ah`.
    EmbeddedFallback,
}

impl ViewerSource {
    pub fn label(&self) -> String {
        match self {
            Self::ModuleDist(p) => format!("module-dist ({})", p.display()),
            Self::StaticDir(p) => format!("static-dir ({})", p.display()),
            Self::EmbeddedFallback => "embedded-fallback".to_owned(),
        }
    }
}

/// Resolve the static viewer bundle for zero-config `serve` and `export`.
pub fn resolve_viewer_source(explicit: Option<&Path>) -> ViewerSource {
    if let Some(dir) = explicit {
        if let Some(src) = classify_viewer_dir(dir) {
            return src;
        }
    }

    if let Ok(env_dir) = std::env::var("AH_REPLAY_VIEWER_DIR") {
        if let Some(src) = classify_viewer_dir(Path::new(&env_dir)) {
            return src;
        }
    }

    let mut search_roots: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        for ancestor in cwd.ancestors().take(6) {
            search_roots.push(ancestor.to_path_buf());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors().take(7) {
            search_roots.push(ancestor.to_path_buf());
        }
    }
    if let Some(manifest_dir) = option_env!("CARGO_MANIFEST_DIR") {
        let p = PathBuf::from(manifest_dir);
        for ancestor in p.ancestors().take(4) {
            search_roots.push(ancestor.to_path_buf());
        }
    }

    for root in search_roots {
        let dist = root.join("webui/canvas-replay/dist");
        if let Some(src) = classify_viewer_dir(&dist) {
            return src;
        }
        let dist_static = root.join("webui/canvas-replay/dist-static");
        if let Some(src) = classify_viewer_dir(&dist_static) {
            return src;
        }
    }

    ViewerSource::EmbeddedFallback
}

fn classify_viewer_dir(dir: &Path) -> Option<ViewerSource> {
    if dir.join("export/index.js").is_file() {
        Some(ViewerSource::ModuleDist(dir.to_path_buf()))
    } else if dir.join("index.html").is_file() {
        Some(ViewerSource::StaticDir(dir.to_path_buf()))
    } else {
        None
    }
}

/// Shared state for the loopback HTTP server used by both `serve` and `export`.
#[derive(Debug, Clone)]
pub struct StaticServerConfig {
    pub bundle_path: PathBuf,
    pub is_ahrc_file: bool,
    pub choreography_json: Option<String>,
    pub viewer: ViewerSource,
}

/// Running loopback static HTTP server with `Range` support and native zstd
/// chunk decompression (`POST /__ah_decompress/zstd`).
pub struct CanvasStaticServer {
    addr: SocketAddr,
    is_ahrc_file: bool,
    has_choreography: bool,
    shutdown_tx: Option<oneshot::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl CanvasStaticServer {
    /// Bind and start the static server on `bind_addr` (use port `0` for ephemeral).
    pub async fn start(bind_addr: SocketAddr, config: StaticServerConfig) -> Result<Self> {
        let listener = TcpListener::bind(bind_addr)
            .await
            .with_context(|| format!("failed to bind static replay server on {bind_addr}"))?;
        let addr = listener.local_addr()?;
        let is_ahrc_file = config.is_ahrc_file;
        let has_choreography = config.choreography_json.is_some();
        let state = Arc::new(config);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let handle = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let st = Arc::clone(&state);
                                tokio::spawn(async move {
                                    let _ = handle_http_connection(stream, st).await;
                                });
                            }
                            Err(err) => {
                                tracing::debug!(error = %err, "canvas static server accept error");
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            addr,
            is_ahrc_file,
            has_choreography,
            shutdown_tx: Some(shutdown_tx),
            handle: Some(handle),
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Construct the viewer URL pointing at the served bundle and optional choreography.
    pub fn viewer_url(&self, export_mode: bool, renderer: ExportRendererMode) -> String {
        let mut params: Vec<String> = Vec::new();
        if self.is_ahrc_file {
            params.push("ahrc=/bundle.ahrc".to_owned());
        } else {
            params.push("manifest=/bundle/replay-manifest.json".to_owned());
        }
        if self.has_choreography {
            params.push("choreography=/choreography.json".to_owned());
        }
        if export_mode {
            params.push("exportMode=1".to_owned());
        }
        if let Some(r) = renderer.query_param() {
            params.push(format!("renderer={r}"));
        }
        format!("{}/?{}", self.base_url(), params.join("&"))
    }

    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for CanvasStaticServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

async fn handle_http_connection(
    mut stream: TcpStream,
    state: Arc<StaticServerConfig>,
) -> Result<()> {
    let mut header_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        header_buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = find_double_crlf(&header_buf) {
            break pos;
        }
        if header_buf.len() > 64 * 1024 {
            write_simple_response(
                &mut stream,
                431,
                "Request Header Fields Too Large",
                "text/plain",
                b"headers too large",
            )
            .await?;
            return Ok(());
        }
    };

    let head_str = String::from_utf8_lossy(&header_buf[..header_end]);
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("/");
    let path_only = raw_target.split('?').next().unwrap_or("/");

    let mut range_header: Option<String> = None;
    let mut content_length: usize = 0;
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            let k = name.trim().to_ascii_lowercase();
            let v = val.trim();
            if k == "range" {
                range_header = Some(v.to_owned());
            } else if k == "content-length" {
                content_length = v.parse::<usize>().unwrap_or(0);
            }
        }
    }

    let body_start = header_end + 4;
    let mut body = header_buf[body_start..].to_vec();
    if method == "POST" && content_length > body.len() {
        let remaining = content_length - body.len();
        if remaining > 64 * 1024 * 1024 {
            write_simple_response(
                &mut stream,
                413,
                "Payload Too Large",
                "text/plain",
                b"payload too large",
            )
            .await?;
            return Ok(());
        }
        let mut rest = vec![0u8; remaining];
        stream.read_exact(&mut rest).await?;
        body.extend_from_slice(&rest);
    }
    if body.len() > content_length && content_length > 0 {
        body.truncate(content_length);
    }

    if method == "OPTIONS" {
        let resp = "HTTP/1.1 204 No Content\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, HEAD, POST, OPTIONS\r\nAccess-Control-Allow-Headers: Range, Content-Type\r\nConnection: close\r\n\r\n";
        stream.write_all(resp.as_bytes()).await?;
        return Ok(());
    }

    if method == "POST" && path_only == "/__ah_decompress/zstd" {
        match decompress_bytes(&body, CompressionKind::Zstd) {
            Ok(raw) => {
                write_simple_response(&mut stream, 200, "OK", "application/octet-stream", &raw)
                    .await?;
            }
            Err(err) => {
                let msg = format!("zstd decompress error: {err}");
                write_simple_response(
                    &mut stream,
                    400,
                    "Bad Request",
                    "text/plain",
                    msg.as_bytes(),
                )
                .await?;
            }
        }
        return Ok(());
    }

    if method != "GET" && method != "HEAD" {
        write_simple_response(
            &mut stream,
            405,
            "Method Not Allowed",
            "text/plain",
            b"method not allowed",
        )
        .await?;
        return Ok(());
    }
    let head_only = method == "HEAD";

    match path_only {
        "/healthz" => {
            write_response_bytes(
                &mut stream,
                200,
                "OK",
                "text/plain; charset=utf-8",
                b"ok\n",
                head_only,
                false,
                None,
            )
            .await?;
        }
        "/" | "/index.html" => match &state.viewer {
            ViewerSource::ModuleDist(_) => {
                write_response_bytes(
                    &mut stream,
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    VIEWER_MODULE_SHELL_HTML.as_bytes(),
                    head_only,
                    false,
                    None,
                )
                .await?;
            }
            ViewerSource::StaticDir(dir) => {
                serve_file_with_range(
                    &mut stream,
                    &dir.join("index.html"),
                    range_header.as_deref(),
                    head_only,
                )
                .await?;
            }
            ViewerSource::EmbeddedFallback => {
                write_response_bytes(
                    &mut stream,
                    200,
                    "OK",
                    "text/html; charset=utf-8",
                    EMBEDDED_FALLBACK_VIEWER_HTML.as_bytes(),
                    head_only,
                    false,
                    None,
                )
                .await?;
            }
        },
        "/choreography.json" => {
            if let Some(json_str) = &state.choreography_json {
                write_response_bytes(
                    &mut stream,
                    200,
                    "OK",
                    "application/json; charset=utf-8",
                    json_str.as_bytes(),
                    head_only,
                    false,
                    None,
                )
                .await?;
            } else {
                write_simple_response(
                    &mut stream,
                    404,
                    "Not Found",
                    "text/plain",
                    b"no choreography configured",
                )
                .await?;
            }
        }
        "/bundle.ahrc" if state.is_ahrc_file => {
            serve_file_with_range(
                &mut stream,
                &state.bundle_path,
                range_header.as_deref(),
                head_only,
            )
            .await?;
        }
        _ if path_only.starts_with("/bundle/") && !state.is_ahrc_file => {
            let rel = &path_only["/bundle/".len()..];
            match resolve_safe_subpath(&state.bundle_path, rel) {
                Some(file_path) => {
                    serve_file_with_range(
                        &mut stream,
                        &file_path,
                        range_header.as_deref(),
                        head_only,
                    )
                    .await?;
                }
                None => {
                    write_simple_response(
                        &mut stream,
                        400,
                        "Bad Request",
                        "text/plain",
                        b"invalid bundle path",
                    )
                    .await?;
                }
            }
        }
        _ if path_only.starts_with("/viewer/") => {
            let rel = &path_only["/viewer/".len()..];
            let base = match &state.viewer {
                ViewerSource::ModuleDist(dir) | ViewerSource::StaticDir(dir) => Some(dir.as_path()),
                ViewerSource::EmbeddedFallback => None,
            };
            match base.and_then(|dir| resolve_safe_subpath(dir, rel)) {
                Some(file_path) => {
                    serve_file_with_range(
                        &mut stream,
                        &file_path,
                        range_header.as_deref(),
                        head_only,
                    )
                    .await?;
                }
                None => {
                    write_simple_response(
                        &mut stream,
                        404,
                        "Not Found",
                        "text/plain",
                        b"viewer asset not found",
                    )
                    .await?;
                }
            }
        }
        _ => {
            write_simple_response(&mut stream, 404, "Not Found", "text/plain", b"not found")
                .await?;
        }
    }

    Ok(())
}

fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn resolve_safe_subpath(root: &Path, raw_rel: &str) -> Option<PathBuf> {
    let decoded = urlencoding::decode(raw_rel).ok()?;
    let rel_path = Path::new(decoded.as_ref());
    let mut clean = PathBuf::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if clean.as_os_str().is_empty() {
        return None;
    }
    Some(root.join(clean))
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn parse_byte_range(header: &str, total_len: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return Some(Err(()));
    }
    let (start_s, end_s) = spec.split_once('-')?;
    if total_len == 0 {
        return Some(Err(()));
    }
    if start_s.is_empty() {
        // Suffix range: bytes=-N
        let suffix: u64 = end_s.trim().parse().ok()?;
        if suffix == 0 {
            return Some(Err(()));
        }
        let start = total_len.saturating_sub(suffix);
        return Some(Ok((start, total_len - 1)));
    }
    let start: u64 = start_s.trim().parse().ok()?;
    if start >= total_len {
        return Some(Err(()));
    }
    let end = if end_s.trim().is_empty() {
        total_len - 1
    } else {
        let parsed_end: u64 = end_s.trim().parse().ok()?;
        parsed_end.min(total_len - 1)
    };
    if end < start {
        return Some(Err(()));
    }
    Some(Ok((start, end)))
}

async fn serve_file_with_range(
    stream: &mut TcpStream,
    file_path: &Path,
    range_header: Option<&str>,
    head_only: bool,
) -> Result<()> {
    let meta = match fs::metadata(file_path) {
        Ok(m) if m.is_file() => m,
        _ => {
            write_simple_response(stream, 404, "Not Found", "text/plain", b"file not found")
                .await?;
            return Ok(());
        }
    };
    let total_len = meta.len();
    let content_type = mime_for_path(file_path);

    if let Some(rh) = range_header {
        match parse_byte_range(rh, total_len) {
            Some(Ok((start, end))) => {
                let slice_len = usize::try_from(end - start + 1)
                    .map_err(|_| anyhow!("range length overflow"))?;
                let path_owned = file_path.to_path_buf();
                let bytes = if head_only {
                    Vec::new()
                } else {
                    tokio::task::spawn_blocking(move || -> io::Result<Vec<u8>> {
                        let mut f = File::open(&path_owned)?;
                        f.seek(SeekFrom::Start(start))?;
                        let mut buf = vec![0u8; slice_len];
                        f.read_exact(&mut buf)?;
                        Ok(buf)
                    })
                    .await??
                };
                let content_range = format!("bytes {start}-{end}/{total_len}");
                let header = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Range: {content_range}\r\nContent-Length: {slice_len}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Range, Accept-Ranges, Content-Length\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(header.as_bytes()).await?;
                if !head_only {
                    stream.write_all(&bytes).await?;
                }
                return Ok(());
            }
            Some(Err(())) => {
                let header = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total_len}\r\nContent-Length: 0\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n"
                );
                stream.write_all(header.as_bytes()).await?;
                return Ok(());
            }
            None => {}
        }
    }

    let path_owned = file_path.to_path_buf();
    let bytes = if head_only {
        Vec::new()
    } else {
        tokio::task::spawn_blocking(move || fs::read(&path_owned)).await??
    };
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nAccept-Ranges: bytes\r\nContent-Length: {total_len}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Expose-Headers: Content-Range, Accept-Ranges, Content-Length\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).await?;
    if !head_only {
        stream.write_all(&bytes).await?;
    }
    Ok(())
}

async fn write_simple_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    write_response_bytes(
        stream,
        status,
        reason,
        content_type,
        body,
        false,
        false,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn write_response_bytes(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    content_type: &str,
    body: &[u8],
    head_only: bool,
    accept_ranges: bool,
    content_range: Option<&str>,
) -> Result<()> {
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\n",
        body.len()
    );
    if accept_ranges {
        header.push_str("Accept-Ranges: bytes\r\n");
    }
    if let Some(cr) = content_range {
        header.push_str(&format!("Content-Range: {cr}\r\n"));
    }
    header.push_str("Connection: close\r\n\r\n");
    stream.write_all(header.as_bytes()).await?;
    if !head_only {
        stream.write_all(body).await?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Headless Chromium Discovery & Deterministic CDP Frame-Stepping Exporter
// ---------------------------------------------------------------------------

/// Options driving [`run_deterministic_export`].
#[derive(Debug, Clone)]
pub struct ExportJobConfig {
    pub bundle_path: PathBuf,
    pub is_ahrc_file: bool,
    pub choreography: ChoreographyDocument,
    pub out_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub dpr: f64,
    pub codec: ExportCodec,
    pub crf: u8,
    pub preset: String,
    pub pix_fmt: String,
    pub start_s: Option<f64>,
    pub end_s: Option<f64>,
    pub verify_determinism: bool,
    pub frame_hashes_out: Option<PathBuf>,
    pub renderer: ExportRendererMode,
    pub browser_bin: Option<PathBuf>,
    pub ffmpeg_bin: Option<PathBuf>,
    pub viewer_dir: Option<PathBuf>,
}

/// Per-frame deterministic digest record emitted to `--frame-hashes-out`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameHashRecord {
    pub index: u32,
    pub video_time_s: f64,
    pub replay_ms: f64,
    pub active_panes: u32,
    pub visible_panes: u32,
    pub rgba_sha256: String,
    pub state_sha256: String,
}

/// Complete per-frame SHA-256 manifest written by `--frame-hashes-out`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameHashesManifest {
    pub schema_version: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub dpr: f64,
    pub codec: ExportCodec,
    pub total_frames: u32,
    pub start_frame: u32,
    pub end_frame_exclusive: u32,
    pub viewer_source: String,
    pub renderer_backend: String,
    pub verified_determinism: bool,
    pub frames: Vec<FrameHashRecord>,
}

/// Summary report returned by [`run_deterministic_export`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportReport {
    pub out_path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub total_frames: u32,
    pub codec: ExportCodec,
    pub viewer_source: String,
    pub renderer_backend: String,
    pub verified_determinism: bool,
    pub elapsed_secs: f64,
    pub frame_hashes_out: Option<PathBuf>,
    pub frames: Vec<FrameHashRecord>,
}

/// Discover a usable Chromium/Chrome executable for headless CDP export.
pub fn discover_chromium_binary(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        bail!("specified --browser-bin does not exist: {}", p.display());
    }

    if let Ok(env_bin) = std::env::var("AH_REPLAY_CHROMIUM_BIN") {
        let p = PathBuf::from(&env_bin);
        if p.is_file() {
            return Ok(p);
        }
    }

    for candidate in [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
        "chrome",
    ] {
        if let Ok(found) = which::which(candidate) {
            return Ok(found);
        }
    }

    // Check Playwright Chromium caches (PLAYWRIGHT_BROWSERS_PATH or ~/.cache/ms-playwright).
    let mut pw_roots: Vec<PathBuf> = Vec::new();
    if let Ok(pw_path) = std::env::var("PLAYWRIGHT_BROWSERS_PATH") {
        for entry in std::env::split_paths(&pw_path) {
            pw_roots.push(entry);
        }
    }
    if let Some(cache_dir) = dirs::cache_dir() {
        pw_roots.push(cache_dir.join("ms-playwright"));
    }
    if let Some(home_dir) = dirs::home_dir() {
        pw_roots.push(home_dir.join(".cache/ms-playwright"));
    }

    for root in pw_roots {
        if let Some(found) = find_playwright_chromium(&root) {
            return Ok(found);
        }
    }

    // Standard macOS locations
    for mac_path in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ] {
        let p = Path::new(mac_path);
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }

    bail!(
        "no Chromium or Google Chrome executable found; install chromium/google-chrome, enter `nix develop`, or pass --browser-bin <PATH>"
    )
}

fn find_playwright_chromium(root: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(root).ok()?;
    let mut dirs_found: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|de| de.path()))
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("chromium-"))
        })
        .collect();
    // Prefer newest revision lexicographically descending.
    dirs_found.sort();
    dirs_found.reverse();

    for dir in dirs_found {
        for rel in [
            "chrome-linux/chrome",
            "chrome-linux64/chrome",
            "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
            "chrome-mac-arm64/Chromium.app/Contents/MacOS/Chromium",
            "chrome-win/chrome.exe",
        ] {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn discover_ffmpeg_binary(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        bail!("specified --ffmpeg-bin does not exist: {}", p.display());
    }
    which::which("ffmpeg")
        .context("`ffmpeg` not found on PATH; install ffmpeg or pass --ffmpeg-bin")
}

/// Guard that terminates Chromium and deletes its isolated temp profile on drop.
struct ChromiumProcess {
    child: Child,
    ws_url: String,
    _profile_dir: tempfile::TempDir,
}

impl ChromiumProcess {
    async fn launch(browser_bin: &Path, width: u32, height: u32, dpr: f64) -> Result<Self> {
        let profile_dir = tempfile::Builder::new()
            .prefix("ah-canvas-export-chrome-")
            .tempdir()
            .context("failed to create temporary Chromium profile directory")?;

        let mut cmd = Command::new(browser_bin);
        cmd.args([
            "--headless=new",
            "--remote-debugging-port=0",
            "--remote-debugging-address=127.0.0.1",
            &format!("--user-data-dir={}", profile_dir.path().display()),
            &format!("--window-size={width},{height}"),
            &format!("--force-device-scale-factor={dpr}"),
            "--disable-gpu-vsync",
            "--run-all-compositor-stages-before-draw",
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--disable-lcd-text",
            "--font-render-hinting=none",
            "--disable-smooth-scrolling",
            "--lang=en-US",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-sync",
            "--mute-audio",
            "--disable-dev-shm-usage",
            "--use-gl=angle",
            "--use-angle=swiftshader-webgl",
            "--enable-unsafe-swiftshader",
            "--enable-webgl",
            "--no-sandbox",
            "about:blank",
        ]);
        cmd.env("TZ", "UTC");
        cmd.env("LC_ALL", "C.UTF-8");
        cmd.stdin(Stdio::null());
        cmd.stdout(Stdio::null());
        cmd.stderr(Stdio::piped());

        let mut child = cmd.spawn().with_context(|| {
            format!(
                "failed to spawn headless Chromium `{}`",
                browser_bin.display()
            )
        })?;

        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("failed to capture Chromium stderr"))?;

        let (ws_tx, ws_rx) = oneshot::channel::<Result<String>>();
        std::thread::spawn(move || {
            use std::io::BufRead as _;
            let reader = io::BufReader::new(stderr);
            let mut collected = String::new();
            let mut sent = false;
            let mut tx_opt = Some(ws_tx);
            for line_res in reader.lines() {
                match line_res {
                    Ok(line) => {
                        if let Some(pos) = line.find("ws://") {
                            let ws = line[pos..].trim().to_owned();
                            if let Some(tx) = tx_opt.take() {
                                let _ = tx.send(Ok(ws));
                                sent = true;
                            }
                        }
                        if !sent && collected.len() < 8192 {
                            collected.push_str(&line);
                            collected.push('\n');
                        }
                    }
                    Err(_) => break,
                }
            }
            if let Some(tx) = tx_opt.take() {
                let _ = tx.send(Err(anyhow!(
                    "Chromium exited before publishing DevTools WebSocket URL; stderr:\n{collected}"
                )));
            }
        });

        let ws_url = tokio::time::timeout(CHROMIUM_STARTUP_TIMEOUT, ws_rx)
            .await
            .map_err(|_| {
                let _ = child.kill();
                let _ = child.wait();
                anyhow!(
                    "timed out after {}s waiting for headless Chromium DevTools endpoint",
                    CHROMIUM_STARTUP_TIMEOUT.as_secs()
                )
            })?
            .map_err(|_| anyhow!("Chromium stderr reader dropped unexpectedly"))??;

        Ok(Self {
            child,
            ws_url,
            _profile_dir: profile_dir,
        })
    }

    fn ws_url(&self) -> &str {
        &self.ws_url
    }
}

impl Drop for ChromiumProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Minimal async Chrome DevTools Protocol client over WebSocket (`tokio-tungstenite`).
struct CdpClient {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
    console_errors: Vec<String>,
}

impl CdpClient {
    async fn connect(ws_url: &str) -> Result<Self> {
        let config = WebSocketConfig {
            max_message_size: Some(CDP_MAX_WS_BYTES),
            max_frame_size: Some(CDP_MAX_WS_BYTES),
            ..Default::default()
        };

        let (ws, _) = tokio_tungstenite::connect_async_with_config(ws_url, Some(config), false)
            .await
            .with_context(|| format!("failed to connect CDP WebSocket `{ws_url}`"))?;

        Ok(Self {
            ws,
            next_id: 1,
            console_errors: Vec::new(),
        })
    }

    async fn call(
        &mut self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let mut req = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            req["sessionId"] = Value::String(sid.to_owned());
        }

        self.ws
            .send(WsMessage::Text(req.to_string()))
            .await
            .with_context(|| format!("CDP send failed for `{method}`"))?;

        let deadline = tokio::time::Instant::now() + CDP_COMMAND_TIMEOUT;
        loop {
            let msg = tokio::time::timeout_at(deadline, self.ws.next())
                .await
                .map_err(|_| anyhow!("CDP timeout waiting for `{method}` (id={id})"))?
                .ok_or_else(|| anyhow!("CDP WebSocket closed while waiting for `{method}`"))?
                .with_context(|| format!("CDP WebSocket read error during `{method}`"))?;

            let text = match msg {
                WsMessage::Text(t) => t,
                WsMessage::Binary(b) => String::from_utf8_lossy(&b).into_owned(),
                WsMessage::Ping(p) => {
                    let _ = self.ws.send(WsMessage::Pong(p)).await;
                    continue;
                }
                WsMessage::Close(_) => {
                    bail!("CDP WebSocket closed by Chromium during `{method}`");
                }
                _ => continue,
            };

            let parsed: Value = serde_json::from_str(&text)
                .with_context(|| format!("invalid JSON from CDP during `{method}`"))?;

            if let Some(resp_id) = parsed.get("id").and_then(Value::as_u64) {
                if resp_id == id {
                    if let Some(err) = parsed.get("error") {
                        bail!("CDP error for `{method}`: {err}");
                    }
                    return Ok(parsed.get("result").cloned().unwrap_or(Value::Null));
                }
            } else if let Some(ev_method) = parsed.get("method").and_then(Value::as_str) {
                if ev_method == "Runtime.exceptionThrown" {
                    let details = parsed
                        .pointer("/params/exceptionDetails/exception/description")
                        .or_else(|| parsed.pointer("/params/exceptionDetails/text"))
                        .and_then(Value::as_str)
                        .unwrap_or("uncaught JS exception");
                    self.console_errors.push(details.to_owned());
                } else if ev_method == "Log.entryAdded"
                    && parsed.pointer("/params/entry/level").and_then(Value::as_str)
                        == Some("error")
                {
                    if let Some(txt) = parsed.pointer("/params/entry/text").and_then(Value::as_str)
                    {
                        self.console_errors.push(txt.to_owned());
                    }
                }
            }
        }
    }

    async fn eval_value(
        &mut self,
        session_id: &str,
        expression: &str,
        await_promise: bool,
    ) -> Result<Value> {
        let res = self
            .call(
                Some(session_id),
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "awaitPromise": await_promise,
                    "returnByValue": true,
                }),
            )
            .await?;

        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc
                .pointer("/exception/description")
                .or_else(|| exc.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("JS evaluation exception");
            bail!("JS error evaluating `{expression}`: {msg}");
        }

        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsStepResult {
    frame_idx: u32,
    replay_ms: f64,
    video_time_s: f64,
    active_panes: u32,
    visible_panes: u32,
    frame_sha256: String,
    #[serde(default)]
    state_sha256: Option<String>,
}

struct FfmpegPipe {
    child: Child,
    stdin: Option<std::process::ChildStdin>,
}

struct FfmpegPipeConfig<'a> {
    ffmpeg_bin: &'a Path,
    out_path: &'a Path,
    width: u32,
    height: u32,
    fps: u32,
    codec: ExportCodec,
    crf: u8,
    preset: &'a str,
    pix_fmt: &'a str,
}

impl FfmpegPipe {
    fn spawn(cfg: &FfmpegPipeConfig<'_>) -> Result<Self> {
        let FfmpegPipeConfig {
            ffmpeg_bin,
            out_path,
            width,
            height,
            fps,
            codec,
            crf,
            preset,
            pix_fmt,
        } = *cfg;
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create output directory `{}`", parent.display())
                })?;
            }
        }

        let mut args: Vec<String> = vec![
            "-y".to_owned(),
            "-loglevel".to_owned(),
            "error".to_owned(),
            "-f".to_owned(),
            "rawvideo".to_owned(),
            "-pix_fmt".to_owned(),
            "rgba".to_owned(),
            "-s".to_owned(),
            format!("{width}x{height}"),
            "-r".to_owned(),
            fps.to_string(),
            "-i".to_owned(),
            "pipe:0".to_owned(),
            "-an".to_owned(),
        ];

        match codec {
            ExportCodec::H264 => {
                args.extend([
                    "-c:v".to_owned(),
                    "libx264".to_owned(),
                    "-crf".to_owned(),
                    crf.to_string(),
                    "-preset".to_owned(),
                    preset.to_owned(),
                    "-pix_fmt".to_owned(),
                    pix_fmt.to_owned(),
                    "-movflags".to_owned(),
                    "+faststart".to_owned(),
                ]);
            }
            ExportCodec::Hevc => {
                args.extend([
                    "-c:v".to_owned(),
                    "libx265".to_owned(),
                    "-crf".to_owned(),
                    crf.to_string(),
                    "-preset".to_owned(),
                    preset.to_owned(),
                    "-pix_fmt".to_owned(),
                    pix_fmt.to_owned(),
                    "-movflags".to_owned(),
                    "+faststart".to_owned(),
                ]);
            }
            ExportCodec::Prores => {
                args.extend([
                    "-c:v".to_owned(),
                    "prores_ks".to_owned(),
                    "-profile:v".to_owned(),
                    "3".to_owned(),
                    "-pix_fmt".to_owned(),
                    "yuva444p10le".to_owned(),
                ]);
            }
            ExportCodec::Raw => {
                args.extend([
                    "-c:v".to_owned(),
                    "rawvideo".to_owned(),
                    "-pix_fmt".to_owned(),
                    "rgba".to_owned(),
                ]);
            }
        }

        args.push(out_path.to_string_lossy().into_owned());

        let mut child = Command::new(ffmpeg_bin)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("failed to spawn ffmpeg `{}`", ffmpeg_bin.display()))?;

        let stdin =
            child.stdin.take().ok_or_else(|| anyhow!("failed to open ffmpeg stdin pipe"))?;

        Ok(Self {
            child,
            stdin: Some(stdin),
        })
    }

    fn write_frame(&mut self, rgba: &[u8]) -> Result<()> {
        let stdin = self.stdin.as_mut().ok_or_else(|| anyhow!("ffmpeg stdin already closed"))?;
        stdin
            .write_all(rgba)
            .context("failed writing raw RGBA frame to ffmpeg stdin pipe")?;
        Ok(())
    }

    fn finish(mut self) -> Result<()> {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.flush();
            drop(stdin);
        }
        let output = self
            .child
            .reliable_wait_with_output()
            .context("failed waiting for ffmpeg to finalize video")?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "ffmpeg exited with status {}: {}",
                output.status,
                stderr.trim()
            );
        }
        Ok(())
    }
}

fn decode_png_to_rgba(png_bytes: &[u8], expected_w: u32, expected_h: u32) -> Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().context("failed decoding screenshot PNG header")?;
    let mut buf =
        vec![0u8; reader.output_buffer_size().ok_or_else(|| anyhow!("PNG buffer size overflow"))?];
    let info = reader.next_frame(&mut buf).context("failed decoding screenshot PNG frame")?;
    buf.truncate(info.buffer_size());

    if info.width != expected_w || info.height != expected_h {
        bail!(
            "screenshot dimensions {}x{} do not match requested output {}x{}",
            info.width,
            info.height,
            expected_w,
            expected_h
        );
    }

    match info.color_type {
        png::ColorType::Rgba => Ok(buf),
        png::ColorType::Rgb => {
            let pixel_count = (expected_w as usize) * (expected_h as usize);
            let mut rgba = Vec::with_capacity(pixel_count * 4);
            for chunk in buf.chunks_exact(3) {
                rgba.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            Ok(rgba)
        }
        other => bail!("unexpected decoded screenshot PNG color type: {other:?}"),
    }
}

/// Compute the inclusive-start, exclusive-end frame index range for export.
pub fn compute_frame_range(
    duration_s: f64,
    fps: u32,
    start_s: Option<f64>,
    end_s: Option<f64>,
) -> Result<(u32, u32)> {
    if !duration_s.is_finite() || duration_s <= 0.0 {
        bail!("choreography duration_s must be > 0");
    }
    if fps == 0 {
        bail!("fps must be > 0");
    }
    let start_sec = start_s.unwrap_or(0.0);
    let end_sec = end_s.unwrap_or(duration_s).min(duration_s);
    if !start_sec.is_finite() || !end_sec.is_finite() || start_sec < 0.0 || end_sec <= start_sec {
        bail!(
            "invalid render window [{start_sec}, {end_sec}] for choreography duration {duration_s}s"
        );
    }
    let start_frame = (start_sec * f64::from(fps)).round().max(0.0) as u32;
    let end_frame = (end_sec * f64::from(fps)).round().max(1.0) as u32;
    if end_frame <= start_frame {
        bail!("render window [{start_sec}s, {end_sec}s] at {fps} fps yields 0 frames");
    }
    Ok((start_frame, end_frame))
}

struct RenderPassResult {
    renderer_backend: String,
    frames: Vec<FrameHashRecord>,
}

struct CdpPassSpec<'a> {
    browser_bin: &'a Path,
    viewer_url: &'a str,
    width: u32,
    height: u32,
    dpr: f64,
    fps: u32,
    start_frame: u32,
    end_frame: u32,
    pass_label: &'a str,
}

async fn run_single_cdp_pass(
    spec: &CdpPassSpec<'_>,
    mut ffmpeg: Option<FfmpegPipe>,
) -> Result<RenderPassResult> {
    let CdpPassSpec {
        browser_bin,
        viewer_url,
        width,
        height,
        dpr,
        fps,
        start_frame,
        end_frame,
        pass_label,
    } = *spec;
    let pixel_w = (f64::from(width) * dpr).round() as u32;
    let pixel_h = (f64::from(height) * dpr).round() as u32;
    let total_frames = end_frame - start_frame;

    let chrome = ChromiumProcess::launch(browser_bin, width, height, dpr).await?;
    let mut cdp = CdpClient::connect(chrome.ws_url()).await?;

    let created = cdp
        .call(
            None,
            "Target.createTarget",
            json!({
                "url": "about:blank",
            }),
        )
        .await?;
    let target_id = created
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("CDP Target.createTarget did not return targetId"))?
        .to_owned();

    let attached = cdp
        .call(
            None,
            "Target.attachToTarget",
            json!({
                "targetId": target_id,
                "flatten": true,
            }),
        )
        .await?;
    let session_id = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("CDP Target.attachToTarget did not return sessionId"))?
        .to_owned();

    cdp.call(Some(&session_id), "Page.enable", json!({})).await?;
    cdp.call(Some(&session_id), "Runtime.enable", json!({})).await?;
    cdp.call(Some(&session_id), "Log.enable", json!({})).await?;
    cdp.call(
        Some(&session_id),
        "Emulation.setDeviceMetricsOverride",
        json!({
            "width": width,
            "height": height,
            "deviceScaleFactor": dpr,
            "mobile": false,
        }),
    )
    .await?;
    let _ = cdp
        .call(
            Some(&session_id),
            "Emulation.setTimezoneOverride",
            json!({ "timezoneId": "UTC" }),
        )
        .await;
    let _ = cdp
        .call(
            Some(&session_id),
            "Emulation.setLocaleOverride",
            json!({ "locale": "en-US" }),
        )
        .await;

    cdp.call(
        Some(&session_id),
        "Page.navigate",
        json!({ "url": viewer_url }),
    )
    .await?;

    // Wait for `window.__AH_REPLAY_READY__ === true` (fail fast on `__AH_REPLAY_ERROR__`).
    let ready_deadline = Instant::now() + VIEWER_READY_TIMEOUT;
    loop {
        let state = cdp
            .eval_value(
                &session_id,
                "({ ready: Boolean(window.__AH_REPLAY_READY__), err: window.__AH_REPLAY_ERROR__ || null })",
                false,
            )
            .await?;
        if let Some(err) = state.get("err").and_then(Value::as_str) {
            bail!("canvas replay viewer failed to boot: {err}");
        }
        if state.get("ready").and_then(Value::as_bool) == Some(true) {
            break;
        }
        if !cdp.console_errors.is_empty() && Instant::now() > ready_deadline {
            bail!(
                "viewer did not become ready; console errors: {}",
                cdp.console_errors.join(" | ")
            );
        }
        if Instant::now() > ready_deadline {
            bail!(
                "timed out after {}s waiting for window.__AH_REPLAY_READY__ (console errors: {:?})",
                VIEWER_READY_TIMEOUT.as_secs(),
                cdp.console_errors
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let renderer_backend = cdp
        .eval_value(
            &session_id,
            "(window.__AH_REPLAY_INFO__ && window.__AH_REPLAY_INFO__.backend) || 'unknown'",
            false,
        )
        .await?
        .as_str()
        .unwrap_or("unknown")
        .to_owned();

    let mut frames: Vec<FrameHashRecord> = Vec::with_capacity(total_frames as usize);
    let pass_started = Instant::now();
    let mut last_progress = Instant::now();

    for offset in 0..total_frames {
        let idx = start_frame + offset;
        let video_t_s = f64::from(idx) / f64::from(fps);
        let step_val = cdp
            .eval_value(
                &session_id,
                &format!("window.__AH_REPLAY_STEP__({idx}, {video_t_s:.17})"),
                true,
            )
            .await
            .with_context(|| format!("__AH_REPLAY_STEP__({idx}, {video_t_s:.6}) failed"))?;

        let step: JsStepResult = serde_json::from_value(step_val)
            .with_context(|| format!("invalid __AH_REPLAY_STEP__ return payload at frame {idx}"))?;

        let shot = cdp
            .call(
                Some(&session_id),
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                }),
            )
            .await
            .with_context(|| format!("Page.captureScreenshot failed at frame {idx}"))?;
        let b64 = shot
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("Page.captureScreenshot missing base64 data at frame {idx}"))?;
        let png_bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .with_context(|| format!("invalid base64 screenshot data at frame {idx}"))?;
        let rgba = decode_png_to_rgba(&png_bytes, pixel_w, pixel_h)?;
        let rgba_sha256 = hex::encode(Sha256::digest(&rgba));

        if let Some(ref mut pipe) = ffmpeg {
            pipe.write_frame(&rgba)?;
        }

        frames.push(FrameHashRecord {
            index: step.frame_idx,
            video_time_s: step.video_time_s,
            replay_ms: step.replay_ms,
            active_panes: step.active_panes,
            visible_panes: step.visible_panes,
            rgba_sha256,
            state_sha256: step.state_sha256.unwrap_or(step.frame_sha256),
        });

        let done = offset + 1;
        if done == total_frames || last_progress.elapsed() >= Duration::from_secs(2) {
            let elapsed = pass_started.elapsed().as_secs_f64().max(0.001);
            let rate = f64::from(done) / elapsed;
            let eta = f64::from(total_frames - done) / rate.max(0.001);
            let _ = writeln!(
                io::stderr().lock(),
                "[{pass_label}] frame {done}/{total_frames} ({:.1}%) | {rate:.2} fps | eta {eta:.1}s | backend={renderer_backend}",
                (f64::from(done) * 100.0) / f64::from(total_frames)
            );
            last_progress = Instant::now();
        }
    }

    if let Some(pipe) = ffmpeg {
        pipe.finish()?;
    }

    let _ = cdp.call(None, "Target.closeTarget", json!({ "targetId": target_id })).await;

    Ok(RenderPassResult {
        renderer_backend,
        frames,
    })
}

/// Execute the full deterministic headless export pipeline (`ICSR-AREQ11`):
/// loopback static server → headless Chromium CDP frame stepping → direct
/// `ffmpeg` raw RGBA stdin pipe → optional `--verify-determinism` second pass
/// → optional `--frame-hashes-out` manifest.
pub async fn run_deterministic_export(cfg: ExportJobConfig) -> Result<ExportReport> {
    if cfg.width == 0 || cfg.height == 0 {
        bail!("output width and height must be > 0");
    }
    if !cfg.dpr.is_finite() || cfg.dpr <= 0.0 {
        bail!("--dpr must be finite and > 0");
    }

    let (start_frame, end_frame) =
        compute_frame_range(cfg.choreography.duration_s, cfg.fps, cfg.start_s, cfg.end_s)?;
    let total_frames = end_frame - start_frame;

    let pixel_w = (f64::from(cfg.width) * cfg.dpr).round() as u32;
    let pixel_h = (f64::from(cfg.height) * cfg.dpr).round() as u32;
    if cfg.codec != ExportCodec::Raw
        && cfg.pix_fmt.contains("420")
        && (!pixel_w.is_multiple_of(2) || !pixel_h.is_multiple_of(2))
    {
        bail!(
            "output pixel dimensions {pixel_w}x{pixel_h} must be even for pixel format `{}`",
            cfg.pix_fmt
        );
    }

    let browser_bin = discover_chromium_binary(cfg.browser_bin.as_deref())?;
    let ffmpeg_bin = discover_ffmpeg_binary(cfg.ffmpeg_bin.as_deref())?;
    let viewer = resolve_viewer_source(cfg.viewer_dir.as_deref());
    let viewer_label = viewer.label();
    let choreography_json = serialize_choreography_json(&cfg.choreography)?;

    let server = CanvasStaticServer::start(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        StaticServerConfig {
            bundle_path: cfg.bundle_path.clone(),
            is_ahrc_file: cfg.is_ahrc_file,
            choreography_json: Some(choreography_json),
            viewer,
        },
    )
    .await?;

    let viewer_url = server.viewer_url(true, cfg.renderer);
    let started = Instant::now();

    let ffmpeg = FfmpegPipe::spawn(&FfmpegPipeConfig {
        ffmpeg_bin: &ffmpeg_bin,
        out_path: &cfg.out_path,
        width: pixel_w,
        height: pixel_h,
        fps: cfg.fps,
        codec: cfg.codec,
        crf: cfg.crf,
        preset: &cfg.preset,
        pix_fmt: &cfg.pix_fmt,
    })?;

    let pass1 = run_single_cdp_pass(
        &CdpPassSpec {
            browser_bin: &browser_bin,
            viewer_url: &viewer_url,
            width: cfg.width,
            height: cfg.height,
            dpr: cfg.dpr,
            fps: cfg.fps,
            start_frame,
            end_frame,
            pass_label: "export",
        },
        Some(ffmpeg),
    )
    .await?;

    if cfg.verify_determinism {
        let pass2 = run_single_cdp_pass(
            &CdpPassSpec {
                browser_bin: &browser_bin,
                viewer_url: &viewer_url,
                width: cfg.width,
                height: cfg.height,
                dpr: cfg.dpr,
                fps: cfg.fps,
                start_frame,
                end_frame,
                pass_label: "verify",
            },
            None,
        )
        .await?;

        if pass1.frames.len() != pass2.frames.len() {
            server.shutdown().await;
            bail!(
                "determinism verification failed: pass 1 produced {} frames, pass 2 produced {}",
                pass1.frames.len(),
                pass2.frames.len()
            );
        }
        for (a, b) in pass1.frames.iter().zip(pass2.frames.iter()) {
            if a.rgba_sha256 != b.rgba_sha256 || a.state_sha256 != b.state_sha256 {
                server.shutdown().await;
                bail!(
                    "determinism verification failed at frame {} (t={:.6}s): pass1(rgba={}, state={}) != pass2(rgba={}, state={})",
                    a.index,
                    a.video_time_s,
                    a.rgba_sha256,
                    a.state_sha256,
                    b.rgba_sha256,
                    b.state_sha256
                );
            }
        }
    }

    server.shutdown().await;

    if let Some(ref hashes_path) = cfg.frame_hashes_out {
        if let Some(parent) = hashes_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let manifest = FrameHashesManifest {
            schema_version: 1,
            width: pixel_w,
            height: pixel_h,
            fps: cfg.fps,
            dpr: cfg.dpr,
            codec: cfg.codec,
            total_frames,
            start_frame,
            end_frame_exclusive: end_frame,
            viewer_source: viewer_label.clone(),
            renderer_backend: pass1.renderer_backend.clone(),
            verified_determinism: cfg.verify_determinism,
            frames: pass1.frames.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&manifest)?;
        fs::write(hashes_path, bytes).with_context(|| {
            format!(
                "failed to write frame hashes manifest `{}`",
                hashes_path.display()
            )
        })?;
    }

    Ok(ExportReport {
        out_path: cfg.out_path,
        width: pixel_w,
        height: pixel_h,
        fps: cfg.fps,
        total_frames,
        codec: cfg.codec,
        viewer_source: viewer_label,
        renderer_backend: pass1.renderer_backend,
        verified_determinism: cfg.verify_determinism,
        elapsed_secs: started.elapsed().as_secs_f64(),
        frame_hashes_out: cfg.frame_hashes_out,
        frames: pass1.frames,
    })
}

// ---------------------------------------------------------------------------
// Viewer HTML Shells (Resolved Module Dist + Zero-Config Embedded Fallback)
// ---------------------------------------------------------------------------

const VIEWER_MODULE_SHELL_HTML: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Agent Harbor — Infinite-Canvas Session Replay</title>
    <style>
      html, body {
        margin: 0;
        padding: 0;
        width: 100%;
        height: 100%;
        overflow: hidden;
        background: #090d16;
        color: #e2e8f0;
        font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      }
      #canvas {
        display: block;
        width: 100vw;
        height: 100vh;
        cursor: grab;
      }
      #canvas.dragging { cursor: grabbing; }
      #cinematic-hud {
        position: fixed;
        top: 20px;
        right: 24px;
        display: none;
        align-items: center;
        gap: 12px;
        padding: 8px 14px;
        background: rgba(9, 13, 22, 0.84);
        border: 1px solid rgba(148, 163, 184, 0.28);
        border-radius: 8px;
        font-size: 13px;
        font-weight: 600;
        color: #e2e8f0;
        letter-spacing: 0.04em;
        pointer-events: none;
      }
      #captions {
        position: fixed;
        left: 36px;
        bottom: 36px;
        display: none;
        flex-direction: column;
        gap: 10px;
        pointer-events: none;
      }
      #hud {
        position: fixed;
        bottom: 16px;
        left: 16px;
        right: 16px;
        display: flex;
        align-items: center;
        gap: 12px;
        padding: 10px 14px;
        background: rgba(15, 23, 42, 0.88);
        border: 1px solid rgba(148, 163, 184, 0.25);
        border-radius: 10px;
        font-size: 12px;
      }
      #hud button {
        background: #1e293b;
        color: #f8fafc;
        border: 1px solid #475569;
        border-radius: 6px;
        padding: 5px 10px;
        cursor: pointer;
        font: inherit;
      }
      #scrubber { flex: 1; }
      #stats { color: #94a3b8; white-space: nowrap; }
    </style>
  </head>
  <body>
    <canvas id="canvas"></canvas>
    <div id="cinematic-hud"></div>
    <div id="captions"></div>
    <div id="hud">
      <button id="play-btn" type="button">Pause</button>
      <button id="fit-btn" type="button">Fit All</button>
      <button id="layout-btn" type="button">Layout: milestone_cluster</button>
      <button id="mode-btn" type="button">Ended: Tombstone</button>
      <input id="scrubber" type="range" min="0" max="60000" value="0" step="16" />
      <span id="stats">loading...</span>
    </div>
    <script type="module">
      import { bootCanvasReplayViewerOrReportError } from '/viewer/export/index.js';
      bootCanvasReplayViewerOrReportError();
    </script>
  </body>
</html>
"#;

/// Zero-config standalone fallback viewer used when `webui/canvas-replay/dist`
/// is not present alongside the `ah` binary. Supports both unpacked directories
/// and `.ahrc` (`AHCR` v1) HTTP `Range` containers, choreography evaluation,
/// and the exact `?exportMode=1` `window.__AH_REPLAY_READY__` / `__AH_REPLAY_STEP__`
/// contract.
const EMBEDDED_FALLBACK_VIEWER_HTML: &str = r#"<!doctype html>
<html lang="en">
  <head>
    <meta charset="UTF-8" />
    <meta name="viewport" content="width=device-width, initial-scale=1.0" />
    <title>Agent Harbor — Infinite-Canvas Session Replay (Embedded Viewer)</title>
    <style>
      html, body {
        margin: 0; padding: 0; width: 100%; height: 100%; overflow: hidden;
        background: #090d16; color: #e2e8f0;
        font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
      }
      #canvas { display: block; width: 100vw; height: 100vh; }
    </style>
  </head>
  <body>
    <canvas id="canvas"></canvas>
    <script type="module">
      async function sha256Hex(bytes) {
        const digest = await crypto.subtle.digest('SHA-256', bytes);
        return Array.from(new Uint8Array(digest)).map(b => b.toString(16).padStart(2, '0')).join('');
      }
      async function fetchRange(url, offset, length) {
        const res = await fetch(url, { headers: { Range: `bytes=${offset}-${offset + length - 1}` } });
        if (!res.ok) throw new Error(`HTTP ${res.status} fetching range ${offset}+${length}`);
        return new Uint8Array(await res.arrayBuffer());
      }
      async function loadManifest(params) {
        const ahrc = params.get('ahrc');
        if (ahrc) {
          const hdr = await fetchRange(ahrc, 0, 24);
          const dv = new DataView(hdr.buffer, hdr.byteOffset, hdr.byteLength);
          const tocOff = Number(dv.getBigUint64(8, true));
          const tocLen = Number(dv.getBigUint64(16, true));
          const tocBytes = await fetchRange(ahrc, tocOff, tocLen);
          const toc = JSON.parse(new TextDecoder().decode(tocBytes));
          const manBytes = await fetchRange(ahrc, toc.manifest_offset, toc.manifest_length);
          return JSON.parse(new TextDecoder().decode(manBytes));
        }
        const manifestUrl = params.get('manifest') || '/bundle/replay-manifest.json';
        const res = await fetch(manifestUrl);
        if (!res.ok) throw new Error(`HTTP ${res.status} loading manifest`);
        return await res.json();
      }
      async function main() {
        const params = new URLSearchParams(window.location.search);
        const exportMode = params.get('exportMode') === '1';
        const manifest = await loadManifest(params);
        let choreography = null;
        if (params.get('choreography')) {
          const r = await fetch(params.get('choreography'));
          if (!r.ok) throw new Error(`HTTP ${r.status} loading choreography`);
          choreography = await r.json();
        }
        const canvas = document.getElementById('canvas');
        const ctx = canvas.getContext('2d');
        const w = window.innerWidth || 1920;
        const h = window.innerHeight || 1080;
        const dpr = window.devicePixelRatio || 1;
        canvas.width = Math.floor(w * dpr);
        canvas.height = Math.floor(h * dpr);
        const sessions = manifest.sessions || [];
        const cols = Math.max(1, Math.ceil(Math.sqrt(sessions.length)));
        const rows = Math.max(1, Math.ceil(sessions.length / cols));
        const startMs = manifest.time_range.start_ms;
        const durMs = Math.max(1, manifest.time_range.duration_ms);
        const step = async (frameIdx, videoTimeS) => {
          const durS = choreography ? choreography.duration_s : (durMs / 1000);
          const frac = Math.min(1, Math.max(0, videoTimeS / Math.max(0.001, durS)));
          const replayMs = startMs + frac * durMs;
          ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
          ctx.fillStyle = '#090d16';
          ctx.fillRect(0, 0, w, h);
          const pad = 24;
          const cellW = (w - pad * (cols + 1)) / cols;
          const cellH = (h - 60 - pad * (rows + 1)) / rows;
          let activePanes = 0;
          let visiblePanes = 0;
          for (let i = 0; i < sessions.length; i++) {
            const s = sessions[i];
            if (replayMs < s.started_at_ms) continue;
            visiblePanes++;
            const isActive = replayMs <= s.ended_at_ms;
            if (isActive) activePanes++;
            const c = i % cols;
            const r = Math.floor(i / cols);
            const x = pad + c * (cellW + pad);
            const y = pad + r * (cellH + pad);
            ctx.fillStyle = '#0f172a';
            ctx.fillRect(x, y, cellW, cellH);
            ctx.strokeStyle = isActive ? '#3b82f6' : '#64748b';
            ctx.lineWidth = 2;
            ctx.strokeRect(x, y, cellW, cellH);
            ctx.fillStyle = '#e2e8f0';
            ctx.font = '600 13px monospace';
            ctx.fillText(`${s.session_id} (${s.role})`, x + 10, y + 20);
          }
          ctx.fillStyle = '#94a3b8';
          ctx.font = '600 14px monospace';
          ctx.fillText(`${manifest.title} | t=${videoTimeS.toFixed(3)}s | active=${activePanes}/${sessions.length}`, 24, h - 20);
          const stateHash = await sha256Hex(new TextEncoder().encode(JSON.stringify({ frameIdx, replayMs: Math.round(replayMs), activePanes, visiblePanes })));
          return { frameIdx, replayMs, videoTimeS, activePanes, visiblePanes, frameSha256: stateHash, stateSha256: stateHash };
        };
        window.__AH_REPLAY_STEP__ = step;
        window.__AH_REPLAY_INFO__ = {
          ready: true, exportMode, backend: 'canvas2d', width: w, height: h, dpr,
          sessionCount: sessions.length, durationS: choreography ? choreography.duration_s : durMs / 1000,
          fps: choreography ? choreography.fps : 60, hasChoreography: Boolean(choreography)
        };
        if (document.fonts && document.fonts.ready) await document.fonts.ready;
        await step(0, 0);
        window.__AH_REPLAY_READY__ = true;
        if (!exportMode) {
          let f = 0;
          const t0 = performance.now();
          const loop = (now) => {
            void step(f++, ((now - t0) / 1000) % Math.max(1, durMs / 1000));
            requestAnimationFrame(loop);
          };
          requestAnimationFrame(loop);
        }
      }
      main().catch(err => {
        window.__AH_REPLAY_ERROR__ = err instanceof Error ? err.message : String(err);
        window.__AH_REPLAY_READY__ = false;
      });
    </script>
  </body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_byte_range_handles_standard_suffix_and_invalid_ranges() {
        assert_eq!(parse_byte_range("bytes=0-23", 100), Some(Ok((0, 23))));
        assert_eq!(parse_byte_range("bytes=90-999", 100), Some(Ok((90, 99))));
        assert_eq!(parse_byte_range("bytes=50-", 100), Some(Ok((50, 99))));
        assert_eq!(parse_byte_range("bytes=-10", 100), Some(Ok((90, 99))));
        assert_eq!(parse_byte_range("bytes=100-110", 100), Some(Err(())));
        assert_eq!(parse_byte_range("bytes=50-40", 100), Some(Err(())));
        assert_eq!(parse_byte_range("bytes=0-1,2-3", 100), Some(Err(())));
        assert_eq!(parse_byte_range("items=0-5", 100), None);
    }

    #[test]
    fn resolve_safe_subpath_rejects_traversal() {
        let root = Path::new("/tmp/bundle");
        assert_eq!(
            resolve_safe_subpath(root, "chunks/frames/s1_0000.ahcf"),
            Some(PathBuf::from("/tmp/bundle/chunks/frames/s1_0000.ahcf"))
        );
        assert_eq!(resolve_safe_subpath(root, "../etc/passwd"), None);
        assert_eq!(resolve_safe_subpath(root, "chunks/../../etc/passwd"), None);
        assert_eq!(resolve_safe_subpath(root, "/etc/passwd"), None);
        assert_eq!(resolve_safe_subpath(root, "%2e%2e/secret"), None);
    }

    #[test]
    fn compute_frame_range_exact_rational_frames() {
        assert_eq!(compute_frame_range(2.0, 60, None, None).unwrap(), (0, 120));
        assert_eq!(
            compute_frame_range(10.0, 60, Some(1.0), Some(3.0)).unwrap(),
            (60, 180)
        );
        assert!(compute_frame_range(2.0, 60, Some(2.0), Some(1.0)).is_err());
    }
}
