// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LLM API Proxy - Library usage and test server

use axum::extract::Path;
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{
    Router,
    routing::{get, post},
};
use clap::{CommandFactory, Parser, Subcommand};
use futures::stream;
use llm_api_proxy::notification_socket::NotificationSocketServer;
use llm_api_proxy::proxy::ProxyResponse;
use llm_api_proxy::proxy::{ModelMapping, ProviderDefinition};
use llm_api_proxy::{ExpectedEventData, LlmApiProxy, ProxyConfig};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;
use tower_http::cors::CorsLayer;

/// Type alias for the optional expected event notification sender.
/// When present, handlers will extract tool_use from LLM responses and
/// broadcast them to connected listeners (e.g., the snapshot daemon).
type EventSender = Option<Arc<broadcast::Sender<ExpectedEventData>>>;

#[derive(Parser)]
#[command(name = "llm-api-proxy")]
#[command(about = "LLM API Proxy for testing and development")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Query or change logging settings on a running proxy instance
    Logging {
        /// Base URL of the running proxy (default: http://127.0.0.1:18081)
        #[arg(long, default_value = "http://127.0.0.1:18081")]
        proxy_url: String,

        #[command(subcommand)]
        action: LoggingAction,
    },
    /// Generate shell completions and print to stdout
    Completions {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Run a proxy server that forwards requests to real LLM APIs
    Proxy {
        /// Port to bind the proxy server to
        #[arg(long, default_value = "18081")]
        port: u16,

        /// Target provider to proxy to (auto-detected from agent-type if not specified)
        #[arg(long)]
        provider: Option<String>,

        /// API key for the target provider
        #[arg(long)]
        api_key: Option<String>,

        /// Path to log request details
        #[arg(long)]
        request_log: Option<PathBuf>,

        /// Include request headers in logs
        #[arg(long)]
        log_headers: bool,

        /// Include request body in logs
        #[arg(long)]
        log_body: bool,

        /// Include responses in logs
        #[arg(long)]
        log_responses: bool,

        /// Minimize JSON logs (default: false, pretty-print by default)
        #[arg(long)]
        minimize_logs: bool,

        /// Unix socket path for sending expected event notifications.
        /// When set, the proxy extracts tool_use blocks from LLM responses
        /// and broadcasts them to connected clients.
        #[arg(long = "notification-socket")]
        notification_socket: Option<PathBuf>,

        /// Comma-separated list of local inference backend URLs.
        /// Enables health checking, model discovery, and session-affinity routing.
        /// Example: --backends http://gpu-001:8000,http://gpu-002:8000
        #[arg(long, value_delimiter = ',')]
        backends: Option<Vec<String>>,

        /// Disable session affinity (consistent hashing) for backend routing.
        #[arg(long)]
        no_session_affinity: bool,
    },
    /// Run a test server for integration testing
    TestServer {
        /// Port to bind the test server to
        #[arg(long, default_value = "18081")]
        port: u16,

        /// Scenario file to use for mock responses
        #[arg(long)]
        scenario_file: PathBuf,

        /// Agent type (affects API format expectations)
        #[arg(long, default_value = "codex")]
        agent_type: String,

        /// Agent version string
        #[arg(long, default_value = "unknown")]
        agent_version: String,

        /// Enable strict tools validation
        #[arg(long)]
        strict_tools_validation: bool,

        /// Backend API style for cross-style translation testing
        /// Valid values: "openai", "anthropic"
        /// If specified, the mock backend will respond in this format
        #[arg(long)]
        backend_style: Option<String>,

        /// Path to log request details
        #[arg(long)]
        request_log: Option<PathBuf>,

        /// Include request headers in logs
        #[arg(long)]
        log_headers: bool,

        /// Include request body in logs
        #[arg(long)]
        log_body: bool,

        /// Include responses in logs
        #[arg(long)]
        log_responses: bool,

        /// Minimize JSON logs (default: false, pretty-print by default)
        #[arg(long)]
        minimize_logs: bool,

        /// Symbols for scenario rule evaluation (KEY=VAL). Repeatable.
        #[arg(long = "scenario-define", value_name = "KEY=VAL", action = clap::ArgAction::Append)]
        scenario_defines: Vec<String>,
    },
}

#[derive(Subcommand)]
enum LoggingAction {
    /// Show current logging configuration
    Status,
    /// Enable request/response logging
    Enable {
        /// Path template for log output (use "stdout" for console)
        #[arg(long)]
        path: Option<String>,
    },
    /// Disable logging
    Disable,
    /// Update individual logging settings
    Set {
        /// Enable or disable header logging
        #[arg(long)]
        headers: Option<bool>,
        /// Enable or disable body logging
        #[arg(long)]
        body: Option<bool>,
        /// Enable or disable response logging
        #[arg(long)]
        responses: Option<bool>,
        /// Enable or disable compact JSON output
        #[arg(long)]
        minimize: Option<bool>,
        /// Set log output path (use "stdout" for console)
        #[arg(long)]
        path: Option<String>,
        /// Filter to specific models (comma-separated, supports trailing *)
        #[arg(long, value_delimiter = ',')]
        model_filter: Option<Vec<String>>,
    },
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Logging { proxy_url, action } => {
            run_logging_command(&proxy_url, action).await?;
        }
        Commands::Completions { shell } => {
            clap_complete::generate(
                shell,
                &mut Cli::command(),
                "llm-api-proxy",
                &mut std::io::stdout(),
            );
        }
        Commands::Proxy {
            port,
            provider,
            api_key,
            request_log,
            log_headers,
            log_body,
            log_responses,
            minimize_logs,
            notification_socket,
            backends,
            no_session_affinity,
        } => {
            run_proxy_server(
                port,
                provider,
                api_key,
                request_log,
                log_headers,
                log_body,
                log_responses,
                minimize_logs,
                notification_socket,
                backends,
                no_session_affinity,
            )
            .await?;
        }
        Commands::TestServer {
            port,
            scenario_file,
            agent_type,
            agent_version,
            strict_tools_validation,
            backend_style,
            request_log,
            log_headers,
            log_body,
            log_responses,
            minimize_logs,
            scenario_defines,
        } => {
            run_test_server(
                port,
                scenario_file,
                agent_type,
                agent_version,
                strict_tools_validation,
                backend_style,
                request_log,
                log_headers,
                log_body,
                log_responses,
                minimize_logs,
                scenario_defines,
            )
            .await?;
        }
    }

    Ok(())
}

/// Run as a proxy server for forwarding to real LLM APIs
#[allow(clippy::too_many_arguments)] // Function mirrors CLI shape for clarity
async fn run_proxy_server(
    port: u16,
    provider: Option<String>,
    api_key: Option<String>,
    request_log_path: Option<PathBuf>,
    log_headers: bool,
    log_body: bool,
    log_responses: bool,
    minimize_logs: bool,
    notification_socket: Option<PathBuf>,
    backends: Option<Vec<String>>,
    no_session_affinity: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!("Starting LLM API Proxy server on port {}", port);
    tracing::info!("Mode: Live proxy to real LLM APIs");
    tracing::info!("Target provider: {:?}", provider);

    // Check if API key is configured (either from command line or environment)
    let provider_name = provider.as_deref().unwrap_or("openai");
    let api_key_configured = api_key.is_some()
        || match provider_name {
            "anthropic" => std::env::var("ANTHROPIC_API_KEY").is_ok(),
            "openai" => std::env::var("OPENAI_API_KEY").is_ok(),
            "openrouter" => std::env::var("OPENROUTER_API_KEY").is_ok(),
            _ => false,
        };
    tracing::info!("API key configured: {}", api_key_configured);

    tracing::info!("Request log path: {:?}", request_log_path);
    tracing::info!("Log headers: {}", log_headers);
    tracing::info!("Log body: {}", log_body);
    tracing::info!("Log responses: {}", log_responses);

    // Build structured logging config from CLI flags.
    let logging_config = llm_api_proxy::logging::config_from_cli(
        request_log_path.map(|p| p.to_string_lossy().into_owned()),
        log_headers,
        log_body,
        log_responses,
        minimize_logs,
    );

    // Keep env vars for backward compat with ScenarioPlayer's logging.
    if let Some(ref path) = logging_config.log_path {
        std::env::set_var("REQUEST_LOG_TEMPLATE", path);
    }
    std::env::set_var(
        "LLM_API_PROXY_LOG_HEADERS",
        if log_headers { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_BODY",
        if log_body { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_RESPONSES",
        if log_responses { "true" } else { "false" },
    );

    // Create proxy configuration for live proxying
    let mut config = ProxyConfig::default();
    config.server.port = port;
    config.scenario.enabled = false; // Disable scenario mode
    config.routing.default_provider = provider.unwrap_or_else(|| "openai".to_string());
    config.scenario.minimize_logs = minimize_logs;

    // Override API key if provided via command line
    if let Some(api_key) = api_key {
        if let Some(provider_config) = config.providers.get_mut(&config.routing.default_provider) {
            provider_config.api_key = Some(api_key);
        }
    }

    // Configure local inference backends
    if let Some(backend_urls) = backends {
        if !backend_urls.is_empty() {
            tracing::info!(
                "Configuring {} local inference backends",
                backend_urls.len()
            );
            let backend_configs: Vec<llm_api_proxy::config::BackendConfig> = backend_urls
                .iter()
                .enumerate()
                .map(|(i, url)| llm_api_proxy::config::BackendConfig {
                    name: format!("backend-{}", i),
                    url: url.clone(),
                    health_endpoint: None,
                })
                .collect();
            config.backends = Some(llm_api_proxy::config::BackendsConfig {
                backends: backend_configs,
                health_check_interval_secs: 10,
                session_affinity: !no_session_affinity,
            });
        }
    }

    // Create the proxy with logging
    tracing::info!("Creating proxy in live mode");
    let proxy = match LlmApiProxy::with_logging(config, logging_config).await {
        Ok(p) => {
            tracing::info!("Proxy created successfully");
            p
        }
        Err(e) => {
            tracing::error!("Failed to create proxy: {}", e);
            return Err(e.into());
        }
    };

    // Build control API state from the logger's config handle.
    let control_state = llm_api_proxy::control::ControlState {
        logging_config: proxy.logger().config_handle(),
    };

    let proxy = std::sync::Arc::new(tokio::sync::RwLock::new(proxy));

    // Start notification socket server if configured.
    // The event sender is wrapped in Arc for sharing across request handlers.
    // Handlers extract tool_use blocks from LLM responses and broadcast them.
    let notification_event_tx: EventSender = if let Some(socket_path) = notification_socket {
        tracing::info!("Starting notification socket server at {:?}", socket_path);
        match NotificationSocketServer::bind(&socket_path).await {
            Ok(server) => {
                let event_tx = Arc::new(server.event_sender());
                // Spawn server task in background
                tokio::spawn(async move {
                    if let Err(e) = server.run().await {
                        tracing::error!("Notification socket server error: {}", e);
                    }
                });
                Some(event_tx)
            }
            Err(e) => {
                tracing::error!("Failed to bind notification socket: {}", e);
                return Err(e.into());
            }
        }
    } else {
        None
    };

    // Create Axum router for HTTP endpoints (same as test server)
    let proxy_for_chat = proxy.clone();
    let proxy_for_responses = proxy.clone();
    let proxy_for_responses_stream = proxy.clone();
    let proxy_for_messages = proxy.clone();
    let proxy_for_models = proxy.clone();
    let proxy_for_prepare_session = proxy.clone();
    let proxy_for_end_session = proxy.clone();
    let event_tx_chat = notification_event_tx.clone();
    let event_tx_responses = notification_event_tx.clone();
    let event_tx_messages = notification_event_tx.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, body| {
                handle_chat_completion(proxy_for_chat.clone(), headers, body, event_tx_chat.clone())
            }),
        )
        .route(
            "/v1/responses",
            post(move |headers: HeaderMap, body| {
                handle_openai_responses(
                    proxy_for_responses.clone(),
                    headers,
                    body,
                    event_tx_responses.clone(),
                )
            }),
        )
        .route(
            "/v1/responses/{id}/events",
            get(move |path| {
                handle_openai_responses_stream(proxy_for_responses_stream.clone(), path)
            }),
        )
        .route(
            "/v1/messages",
            post(move |headers: HeaderMap, body| {
                handle_anthropic_messages(
                    proxy_for_messages.clone(),
                    headers,
                    body,
                    event_tx_messages.clone(),
                )
            }),
        )
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| handle_list_models(proxy_for_models.clone(), headers)),
        )
        .route(
            "/prepare-session",
            post(move |body| handle_prepare_session(proxy_for_prepare_session.clone(), body)),
        )
        .route(
            "/end-session",
            post(move |body| handle_end_session(proxy_for_end_session.clone(), body)),
        )
        .route("/health", axum::routing::get(|| async { "OK" }))
        .merge(llm_api_proxy::control::control_router(control_state))
        .fallback(|req: axum::http::Request<axum::body::Body>| async move {
            tracing::warn!("Unhandled request path: {}", req.uri());
            (axum::http::StatusCode::NOT_FOUND, "Not Found")
        })
        .layer(CorsLayer::permissive());

    // Bind to address. Port 0 requests dynamic allocation from the OS.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let actual_port = listener.local_addr()?.port();

    tracing::info!("Server listening on 127.0.0.1:{}", actual_port);

    // Print port announcement to stdout for programmatic discovery by test harnesses.
    // This is not a log message - it's a machine-readable interface for discovering the
    // dynamically assigned port when --port 0 is used. Using println! (not tracing)
    // ensures it goes to stdout regardless of log configuration.
    #[allow(clippy::disallowed_methods)] // Legitimate CLI output, not logging
    {
        println!("[llm-api-proxy] Server listening on port {}", actual_port);
    }

    // Run the server
    axum::serve(listener, app).await?;

    Ok(())
}

/// Run a logging CLI command against a running proxy instance.
async fn run_logging_command(
    proxy_url: &str,
    action: LoggingAction,
) -> Result<(), Box<dyn std::error::Error>> {
    let client = reqwest::Client::new();
    let url = format!("{}/_admin/logging", proxy_url.trim_end_matches('/'));

    match action {
        LoggingAction::Status => {
            let resp = client.get(&url).send().await?;
            let cfg: llm_api_proxy::logging::LoggingConfig = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
        LoggingAction::Enable { path } => {
            let mut patch = serde_json::Map::new();
            patch.insert("enabled".into(), serde_json::json!(true));
            if let Some(p) = path {
                patch.insert("log_path".into(), serde_json::json!(p));
            }
            let resp = client.patch(&url).json(&serde_json::Value::Object(patch)).send().await?;
            let cfg: llm_api_proxy::logging::LoggingConfig = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
        LoggingAction::Disable => {
            let mut patch = serde_json::Map::new();
            patch.insert("enabled".into(), serde_json::json!(false));
            let resp = client.patch(&url).json(&serde_json::Value::Object(patch)).send().await?;
            let cfg: llm_api_proxy::logging::LoggingConfig = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
        LoggingAction::Set {
            headers,
            body,
            responses,
            minimize,
            path,
            model_filter,
        } => {
            let mut patch = serde_json::Map::new();
            if let Some(v) = headers {
                patch.insert("log_headers".into(), serde_json::json!(v));
            }
            if let Some(v) = body {
                patch.insert("log_body".into(), serde_json::json!(v));
            }
            if let Some(v) = responses {
                patch.insert("log_responses".into(), serde_json::json!(v));
            }
            if let Some(v) = minimize {
                patch.insert("minimize".into(), serde_json::json!(v));
            }
            if let Some(v) = path {
                patch.insert("log_path".into(), serde_json::json!(v));
            }
            if let Some(v) = model_filter {
                patch.insert("model_filter".into(), serde_json::json!(v));
            }
            let resp = client.patch(&url).json(&serde_json::Value::Object(patch)).send().await?;
            let cfg: llm_api_proxy::logging::LoggingConfig = resp.json().await?;
            println!("{}", serde_json::to_string_pretty(&cfg)?);
        }
    }

    Ok(())
}

/// Run as a test server for integration testing
#[allow(clippy::too_many_arguments)] // Function mirrors CLI shape for clarity
async fn run_test_server(
    port: u16,
    scenario_file: PathBuf,
    agent_type: String,
    agent_version: String,
    strict_tools_validation: bool,
    backend_style: Option<String>,
    request_log_path: Option<PathBuf>,
    log_headers: bool,
    log_body: bool,
    log_responses: bool,
    minimize_logs: bool,
    scenario_defines: Vec<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    tracing::info!("Starting LLM API Proxy test server on port {}", port);
    tracing::info!("Scenario file: {}", scenario_file.display());
    tracing::info!("Scenario file exists: {}", scenario_file.exists());
    tracing::info!("Agent type: {}", agent_type);
    tracing::info!("Agent version: {}", agent_version);
    tracing::info!("Strict tools validation: {}", strict_tools_validation);
    tracing::info!("Backend style: {:?}", backend_style);
    tracing::info!("Request log path: {:?}", request_log_path);
    tracing::info!("Log headers: {}", log_headers);
    tracing::info!("Log body: {}", log_body);
    tracing::info!("Log responses: {}", log_responses);

    // Set logging environment variables
    if let Some(log_path) = &request_log_path {
        std::env::set_var("REQUEST_LOG_TEMPLATE", log_path);
        tracing::info!("Set REQUEST_LOG_TEMPLATE={}", log_path.display());
    }

    // Set logging policy flags
    std::env::set_var(
        "LLM_API_PROXY_LOG_HEADERS",
        if log_headers { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_BODY",
        if log_body { "true" } else { "false" },
    );
    std::env::set_var(
        "LLM_API_PROXY_LOG_RESPONSES",
        if log_responses { "true" } else { "false" },
    );

    // Create proxy configuration for scenario playback
    let mut config = ProxyConfig::default();
    config.server.port = port;
    config.scenario.enabled = true;
    config.scenario.scenario_file = Some(scenario_file.to_string_lossy().to_string());
    config.scenario.agent_type = Some(agent_type.to_string());
    config.scenario.agent_version = Some(agent_version.to_string());
    config.scenario.strict_tools_validation = strict_tools_validation;
    config.scenario.minimize_logs = minimize_logs;
    config.scenario.backend_style = backend_style;
    if !scenario_defines.is_empty() {
        config.scenario.scenario_defines = Some(scenario_defines);
    }

    // Create the proxy
    tracing::info!(
        "Creating proxy with config: agent_type={:?}, agent_version={:?}, scenario_file={:?}",
        config.scenario.agent_type,
        config.scenario.agent_version,
        config.scenario.scenario_file
    );
    let proxy = match LlmApiProxy::new(config).await {
        Ok(p) => {
            tracing::info!("Proxy created successfully");
            p
        }
        Err(e) => {
            tracing::error!("Failed to create proxy: {}", e);
            return Err(e.into());
        }
    };
    let proxy = std::sync::Arc::new(tokio::sync::RwLock::new(proxy));

    // Create Axum router for HTTP endpoints
    // Test server does not use notification socket, so pass None for event sender
    let proxy_for_chat = proxy.clone();
    let proxy_for_responses = proxy.clone();
    let proxy_for_responses_stream = proxy.clone();
    let proxy_for_messages = proxy.clone();
    let proxy_for_models = proxy.clone();
    let app = Router::new()
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, body| {
                handle_chat_completion(proxy_for_chat.clone(), headers, body, None)
            }),
        )
        .route(
            "/v1/responses",
            post(move |headers: HeaderMap, body| {
                handle_openai_responses(proxy_for_responses.clone(), headers, body, None)
            }),
        )
        .route(
            "/v1/responses/{id}/events",
            get(move |path| {
                handle_openai_responses_stream(proxy_for_responses_stream.clone(), path)
            }),
        )
        .route(
            "/v1/messages",
            post(move |headers: HeaderMap, body| {
                handle_anthropic_messages(proxy_for_messages.clone(), headers, body, None)
            }),
        )
        .route(
            "/v1/models",
            get(move |headers: HeaderMap| handle_list_models(proxy_for_models.clone(), headers)),
        )
        .route("/health", axum::routing::get(|| async { "OK" }))
        .fallback(|req: axum::http::Request<axum::body::Body>| async move {
            tracing::warn!("Unhandled request path: {}", req.uri());
            (axum::http::StatusCode::NOT_FOUND, "Not Found")
        })
        .layer(CorsLayer::permissive());

    // Bind to address. Port 0 requests dynamic allocation from the OS.
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let actual_port = listener.local_addr()?.port();

    tracing::info!("Server listening on 127.0.0.1:{}", actual_port);

    // Print port announcement to stdout for programmatic discovery by test harnesses.
    // This is not a log message - it's a machine-readable interface for discovering the
    // dynamically assigned port when --port 0 is used. Using println! (not tracing)
    // ensures it goes to stdout regardless of log configuration.
    #[allow(clippy::disallowed_methods)] // Legitimate CLI output, not logging
    {
        println!("[llm-api-proxy] Server listening on port {}", actual_port);
    }

    // Run the server
    axum::serve(listener, app).await?;

    Ok(())
}

/// Convert ProxyResponse to appropriate Axum response type
fn proxy_response_to_axum_response(response: ProxyResponse) -> Response {
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::IntoResponse;

    // Check if this is an SSE response
    if let Some(sse_data) = response.sse_data {
        use axum::body::Body;
        use axum::http::header;

        let mut headers = HeaderMap::new();
        for (key, value) in &response.headers {
            if let Ok(header_name) = header::HeaderName::from_bytes(key.as_bytes()) {
                if let Ok(header_value) = header::HeaderValue::from_str(value) {
                    headers.insert(header_name, header_value);
                }
            }
        }

        return Response::builder()
            .status(StatusCode::from_u16(response.status).unwrap_or(StatusCode::OK))
            .header(header::CONTENT_TYPE, "text/event-stream")
            .header(header::CACHE_CONTROL, "no-cache")
            .body(Body::from(sse_data))
            .unwrap();
    }

    // Regular JSON response
    axum::response::Json(response.payload).into_response()
}

/// Convert Axum HeaderMap to HashMap for use in ProxyRequest.
///
/// Extracts relevant headers for API key lookup and authentication.
/// Header names are converted to lowercase for case-insensitive matching.
fn extract_headers_for_proxy(headers: &HeaderMap) -> std::collections::HashMap<String, String> {
    let mut result = std::collections::HashMap::new();

    // Extract headers that are relevant for session lookup and authentication
    let relevant_headers = ["authorization", "api-key", "x-api-key", "anthropic-version"];

    for header_name in relevant_headers {
        if let Some(value) = headers.get(header_name) {
            if let Ok(value_str) = value.to_str() {
                result.insert(header_name.to_string(), value_str.to_string());
            }
        }
    }

    result
}

/// Handle OpenAI chat completion requests.
///
/// When `event_tx` is provided, this handler extracts tool_use blocks from the
/// LLM response and broadcasts them as expected events before returning the
/// response to the client. This enables the snapshot daemon to prepare for
/// anticipated filesystem modifications.
async fn handle_chat_completion(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
) -> Response {
    tracing::info!("Received OpenAI chat completion request");
    let proxy_guard = proxy.read().await;

    // Determine mode based on proxy configuration
    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };

    // Extract relevant headers for session lookup
    let request_headers = extract_headers_for_proxy(&headers);

    // Create a proxy request from the incoming body
    let streaming = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let request_id = format!("req-{}", uuid::Uuid::new_v4());
    let proxy_request = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAI,
        mode,
        payload: body,
        headers: request_headers,
        request_id: request_id.clone(),
        streaming,
    };

    // Process the request through the proxy
    match proxy_guard.proxy_request(proxy_request).await {
        Ok(response) => {
            // Extract and broadcast expected events from the response
            if let Some(tx) = &event_tx {
                extract_and_broadcast_openai_events(&response.payload, &request_id, tx);
            }
            proxy_response_to_axum_response(response)
        }
        Err(e) => {
            tracing::error!("Proxy error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Proxy error: {}", e),
                    "type": "internal_error"
                }
            }))
            .into_response()
        }
    }
}

/// Handle session preparation requests
async fn handle_prepare_session(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
) -> axum::response::Json<serde_json::Value> {
    tracing::info!("Received prepare-session request");

    // Extract required fields
    let api_key = match body.get("api_key").and_then(|v| v.as_str()) {
        Some(key) => key.to_string(),
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: api_key",
                    "type": "validation_error"
                }
            }));
        }
    };

    // Parse providers
    let providers: Vec<ProviderDefinition> = match body.get("providers") {
        Some(providers_value) => match serde_json::from_value(providers_value.clone()) {
            Ok(providers) => providers,
            Err(e) => {
                return axum::response::Json(serde_json::json!({
                    "error": {
                        "message": format!("Invalid providers: {}", e),
                        "type": "validation_error"
                    }
                }));
            }
        },
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: providers",
                    "type": "validation_error"
                }
            }));
        }
    };

    // Parse model mappings
    let model_mappings: Vec<ModelMapping> = match body.get("model_mappings") {
        Some(mappings_value) => match serde_json::from_value(mappings_value.clone()) {
            Ok(mappings) => mappings,
            Err(e) => {
                return axum::response::Json(serde_json::json!({
                    "error": {
                        "message": format!("Invalid model_mappings: {}", e),
                        "type": "validation_error"
                    }
                }));
            }
        },
        None => Vec::new(), // Optional field, defaults to empty
    };

    // Parse default provider
    let default_provider = match body.get("default_provider").and_then(|v| v.as_str()) {
        Some(provider) => provider.to_string(),
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: default_provider",
                    "type": "validation_error"
                }
            }));
        }
    };

    // Validate that all model mappings reference valid providers
    let provider_names: std::collections::HashSet<String> =
        providers.iter().map(|p| p.name.clone()).collect();
    for mapping in &model_mappings {
        if !provider_names.contains(&mapping.provider) {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Model mapping references unknown provider '{}'", mapping.provider),
                    "type": "validation_error"
                }
            }));
        }
    }

    // Validate that default provider exists
    if !provider_names.contains(&default_provider) {
        return axum::response::Json(serde_json::json!({
            "error": {
                "message": format!("Default provider '{}' is not in the providers list", default_provider),
                "type": "validation_error"
            }
        }));
    }

    let proxy_guard = proxy.read().await;

    // Prepare the session
    match proxy_guard
        .prepare_session(api_key, providers, model_mappings, default_provider)
        .await
    {
        Ok(session_id) => {
            let expires_at = chrono::Utc::now() + chrono::Duration::days(3);
            axum::response::Json(serde_json::json!({
                "status": "success",
                "session_id": session_id,
                "expires_at": expires_at.to_rfc3339()
            }))
        }
        Err(e) => {
            tracing::error!("Session preparation error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Session preparation failed: {}", e),
                    "type": "internal_error"
                }
            }))
        }
    }
}

/// Handle session end requests
async fn handle_end_session(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
) -> axum::response::Json<serde_json::Value> {
    tracing::info!("Received end-session request");

    // Extract required fields
    let api_key = match body.get("api_key").and_then(|v| v.as_str()) {
        Some(key) => key.to_string(),
        None => {
            return axum::response::Json(serde_json::json!({
                "error": {
                    "message": "Missing required field: api_key",
                    "type": "validation_error"
                }
            }));
        }
    };

    let proxy_guard = proxy.read().await;

    // End the session
    match proxy_guard.end_session(&api_key).await {
        Ok(()) => axum::response::Json(serde_json::json!({
            "status": "success",
            "message": "Session ended"
        })),
        Err(e) => {
            tracing::error!("Session end error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Session end failed: {}", e),
                    "type": "internal_error"
                }
            }))
        }
    }
}

/// Handle GET /v1/models requests.
///
/// Returns a list of available models. In scenario mode, returns a synthetic
/// list from config. In live mode, forwards to the upstream provider.
async fn handle_list_models(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
) -> Response {
    tracing::info!("Received GET /v1/models request");
    let proxy_guard = proxy.read().await;
    let request_headers = extract_headers_for_proxy(&headers);

    match proxy_guard.list_models(&request_headers).await {
        Ok(response) => proxy_response_to_axum_response(response),
        Err(e) => {
            tracing::error!("Models endpoint error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Models endpoint error: {}", e),
                    "type": "internal_error"
                }
            }))
            .into_response()
        }
    }
}

/// Handle OpenAI Responses API requests.
///
/// The OpenAI Responses API uses SSE streaming with typed events like:
/// - response.created
/// - response.output_text.delta
/// - response.output_item.done
/// - response.completed
///
/// When `event_tx` is provided, this handler extracts function_call items from
/// the response and broadcasts them as expected events.
///
/// See: https://platform.openai.com/docs/api-reference/responses-streaming
async fn handle_openai_responses(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
) -> Response {
    tracing::info!("Received OpenAI Responses API request");
    let proxy_guard = proxy.read().await;

    // Determine mode based on proxy configuration
    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };

    // Extract relevant headers for session lookup
    let request_headers = extract_headers_for_proxy(&headers);

    // OpenAI Responses API always uses streaming
    let streaming = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(true);
    let request_id = format!("req-{}", uuid::Uuid::new_v4());
    let proxy_request = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::OpenAIResponses,
        mode,
        payload: body,
        headers: request_headers,
        request_id: request_id.clone(),
        streaming,
    };

    // Process through the proxy and return the response (including SSE data)
    match proxy_guard.proxy_request(proxy_request).await {
        Ok(response) => {
            // Extract and broadcast expected events from SSE data or JSON payload.
            // For Responses API, we need to handle both streaming SSE and non-streaming JSON.
            if let Some(tx) = &event_tx {
                if let Some(sse_data) = &response.sse_data {
                    extract_and_broadcast_openai_responses_sse_events(sse_data, &request_id, tx);
                } else {
                    extract_and_broadcast_openai_responses_events(
                        &response.payload,
                        &request_id,
                        tx,
                    );
                }
            }
            proxy_response_to_axum_response(response)
        }
        Err(e) => {
            tracing::error!("Proxy error: {}", e);
            // Return error in OpenAI Responses API format
            let error_event = serde_json::json!({
                "type": "response.failed",
                "response": {
                    "status": "failed",
                    "error": {
                        "message": format!("Proxy error: {}", e),
                        "type": "internal_error"
                    }
                }
            });
            // Return as SSE event stream
            use axum::http::header;
            Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .header(header::CACHE_CONTROL, "no-cache")
                .body(axum::body::Body::from(format!(
                    "event: response.failed\ndata: {}\n\n",
                    error_event
                )))
                .unwrap()
        }
    }
}

/// Handle OpenAI responses streaming endpoint with deterministic events
async fn handle_openai_responses_stream(
    _proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    Path(response_id): Path<String>,
) -> Sse<impl futures::Stream<Item = Result<Event, Infallible>>> {
    tracing::info!("Streaming responses requested for id={}", response_id);
    let created_event = serde_json::json!({
        "response": {
            "id": response_id,
            "status": "in_progress"
        }
    });

    let completed_event = serde_json::json!({
        "response": {
            "id": response_id,
            "status": "completed"
        }
    });

    let events = stream::iter(vec![
        Ok(Event::default().event("response.created").data(created_event.to_string())),
        Ok(Event::default().event("response.completed").data(completed_event.to_string())),
    ]);

    Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(5)))
}

/// Handle Anthropic messages requests.
///
/// When `event_tx` is provided, this handler extracts tool_use blocks from the
/// LLM response and broadcasts them as expected events before returning the
/// response to the client.
async fn handle_anthropic_messages(
    proxy: std::sync::Arc<tokio::sync::RwLock<LlmApiProxy>>,
    headers: HeaderMap,
    axum::extract::Json(body): axum::extract::Json<serde_json::Value>,
    event_tx: EventSender,
) -> Response {
    tracing::info!("Received Anthropic messages request");
    let proxy_guard = proxy.read().await;

    // Determine mode based on proxy configuration
    let mode = if proxy_guard.is_scenario_mode() {
        llm_api_proxy::proxy::ProxyMode::Scenario
    } else {
        llm_api_proxy::proxy::ProxyMode::Live
    };

    // Extract relevant headers for session lookup
    let request_headers = extract_headers_for_proxy(&headers);

    // Create a proxy request from the incoming body
    let streaming = body.get("stream").and_then(|s| s.as_bool()).unwrap_or(false);
    let request_id = format!("req-{}", uuid::Uuid::new_v4());
    let proxy_request = llm_api_proxy::proxy::ProxyRequest {
        client_format: llm_api_proxy::converters::ApiFormat::Anthropic,
        mode,
        payload: body,
        headers: request_headers,
        request_id: request_id.clone(),
        streaming,
    };

    // Process the request through the proxy
    match proxy_guard.proxy_request(proxy_request).await {
        Ok(response) => {
            // Extract and broadcast expected events from the response.
            // For streaming responses, SSE data contains the events; for non-streaming,
            // the payload contains the complete message with tool_use blocks.
            if let Some(tx) = &event_tx {
                if let Some(sse_data) = &response.sse_data {
                    extract_and_broadcast_anthropic_sse_events(sse_data, &request_id, tx);
                } else {
                    extract_and_broadcast_anthropic_events(&response.payload, &request_id, tx);
                }
            }
            proxy_response_to_axum_response(response)
        }
        Err(e) => {
            tracing::error!("Proxy error: {}", e);
            axum::response::Json(serde_json::json!({
                "error": {
                    "message": format!("Proxy error: {}", e),
                    "type": "internal_error"
                }
            }))
            .into_response()
        }
    }
}

// ============================================================================
// Expected Event Extraction and Broadcasting
// ============================================================================
//
// These functions extract tool_use/function_call blocks from LLM responses
// and broadcast them through the notification socket for the snapshot daemon.

/// Extract tool calls from OpenAI Chat Completions response and broadcast as expected events.
///
/// OpenAI Chat Completions format has tool_calls in:
/// `response.choices[].message.tool_calls[]`
///
/// Each tool_call has: `{id, type: "function", function: {name, arguments}}`
fn extract_and_broadcast_openai_events(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventData>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(choices) = payload.get("choices").and_then(|c| c.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for choice in choices {
        let Some(message) = choice.get("message") else {
            continue;
        };
        let Some(tool_calls) = message.get("tool_calls").and_then(|t| t.as_array()) else {
            continue;
        };

        for tool_call in tool_calls {
            let id = tool_call.get("id").and_then(|i| i.as_str()).unwrap_or("unknown").to_string();
            let function = tool_call.get("function");
            let name = function
                .and_then(|f| f.get("name"))
                .and_then(|n| n.as_str())
                .unwrap_or("unknown")
                .to_string();
            let args_str = function
                .and_then(|f| f.get("arguments"))
                .and_then(|a| a.as_str())
                .unwrap_or("{}");
            let args: serde_json::Value =
                serde_json::from_str(args_str).unwrap_or(serde_json::json!({}));

            // Create ExpectedEvent using the existing infrastructure
            let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::OpenAi);

            // Convert to SSZ notification format
            let event_data = ExpectedEventData::from_expected_event(&event, session_id);

            // Broadcast to listeners (ignore send errors - no subscribers is OK)
            if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data)
            {
                tracing::warn!("Failed to broadcast expected event: {:?}", e);
            } else {
                tracing::debug!(
                    "Broadcasted expected event: tool={}, id={}, session={}",
                    event.tool_name,
                    event.id,
                    session_id
                );
            }

            event_index += 1;
        }
    }
}

/// Extract function_call items from OpenAI Responses API SSE data.
///
/// In the Responses API streaming format, function calls appear as
/// `response.output_item.done` events with item type `function_call`.
fn extract_and_broadcast_openai_responses_sse_events(
    sse_data: &str,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventData>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let mut event_index = 0u32;

    // Parse SSE events looking for response.output_item.done with function_call
    for line in sse_data.lines() {
        if !line.starts_with("data: ") {
            continue;
        }
        let data = &line[6..]; // Skip "data: " prefix
        if data == "[DONE]" {
            continue;
        }

        let Ok(event_json) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };

        // Check if this is a response.output_item.done event
        let event_type = event_json.get("type").and_then(|t| t.as_str());
        if event_type != Some("response.output_item.done") {
            continue;
        }

        let Some(item) = event_json.get("item") else {
            continue;
        };
        let item_type = item.get("type").and_then(|t| t.as_str());
        if item_type != Some("function_call") {
            continue;
        }

        // Extract function call details
        let id = item
            .get("call_id")
            .or_else(|| item.get("id"))
            .and_then(|i| i.as_str())
            .unwrap_or("unknown")
            .to_string();
        let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
        let args_str = item.get("arguments").and_then(|a| a.as_str()).unwrap_or("{}");
        let args: serde_json::Value =
            serde_json::from_str(args_str).unwrap_or(serde_json::json!({}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::OpenAi);
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!("Failed to broadcast expected event: {:?}", e);
        } else {
            tracing::debug!(
                "Broadcasted expected event from SSE: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }

        event_index += 1;
    }
}

/// Extract function_call items from non-streaming OpenAI Responses API payload.
fn extract_and_broadcast_openai_responses_events(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventData>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(output) = payload.get("output").and_then(|o| o.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for item in output {
        let item_type = item.get("type").and_then(|t| t.as_str());

        // Handle function_call items directly in output array
        if item_type == Some("function_call") {
            let id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(|i| i.as_str())
                .unwrap_or("unknown")
                .to_string();
            let name = item.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
            let args_str = item.get("arguments").and_then(|a| a.as_str()).unwrap_or("{}");
            let args: serde_json::Value =
                serde_json::from_str(args_str).unwrap_or(serde_json::json!({}));

            let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::OpenAi);
            let event_data = ExpectedEventData::from_expected_event(&event, session_id);

            if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data)
            {
                tracing::warn!("Failed to broadcast expected event: {:?}", e);
            }
            event_index += 1;
        }

        // Handle tool_use inside message content array
        if item_type == Some("message") {
            if let Some(content) = item.get("content").and_then(|c| c.as_array()) {
                for block in content {
                    let block_type = block.get("type").and_then(|t| t.as_str());
                    if block_type == Some("tool_use") {
                        let id = block
                            .get("id")
                            .and_then(|i| i.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let name = block
                            .get("name")
                            .and_then(|n| n.as_str())
                            .unwrap_or("unknown")
                            .to_string();
                        let args = block.get("input").cloned().unwrap_or(serde_json::json!({}));

                        let event = ExpectedEvent::new(
                            id,
                            event_index as usize,
                            name,
                            args,
                            ApiFormat::OpenAi,
                        );
                        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

                        if let Err(e) =
                            llm_api_proxy::notification_socket::send_expected_event(tx, event_data)
                        {
                            tracing::warn!("Failed to broadcast expected event: {:?}", e);
                        }
                        event_index += 1;
                    }
                }
            }
        }
    }
}

/// Extract tool_use blocks from Anthropic Messages API response.
///
/// Anthropic format has content blocks in:
/// `response.content[]` where each block has `{type: "tool_use", id, name, input}`
fn extract_and_broadcast_anthropic_events(
    payload: &serde_json::Value,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventData>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let Some(content) = payload.get("content").and_then(|c| c.as_array()) else {
        return;
    };

    let mut event_index = 0u32;
    for block in content {
        let block_type = block.get("type").and_then(|t| t.as_str());
        if block_type != Some("tool_use") {
            continue;
        }

        let id = block.get("id").and_then(|i| i.as_str()).unwrap_or("unknown").to_string();
        let name = block.get("name").and_then(|n| n.as_str()).unwrap_or("unknown").to_string();
        let args = block.get("input").cloned().unwrap_or(serde_json::json!({}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::Anthropic);
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!("Failed to broadcast expected event: {:?}", e);
        } else {
            tracing::debug!(
                "Broadcasted expected event: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }

        event_index += 1;
    }
}

/// Extract tool_use blocks from Anthropic streaming SSE data.
///
/// In Anthropic streaming, tool_use blocks appear in content_block_start events
/// with the full tool_use data (id, name, input).
fn extract_and_broadcast_anthropic_sse_events(
    sse_data: &str,
    session_id: &str,
    tx: &Arc<broadcast::Sender<ExpectedEventData>>,
) {
    use ah_core::expected_events::{ApiFormat, ExpectedEvent};

    let mut event_index = 0u32;

    // Parse SSE events looking for content_block_start with tool_use
    for line in sse_data.lines() {
        if !line.starts_with("data: ") {
            continue;
        }
        let data = &line[6..]; // Skip "data: " prefix

        let Ok(event_json) = serde_json::from_str::<serde_json::Value>(data) else {
            continue;
        };

        // Check if this is a content_block_start event
        let event_type = event_json.get("type").and_then(|t| t.as_str());
        if event_type != Some("content_block_start") {
            continue;
        }

        let Some(content_block) = event_json.get("content_block") else {
            continue;
        };
        let block_type = content_block.get("type").and_then(|t| t.as_str());
        if block_type != Some("tool_use") {
            continue;
        }

        // Extract tool_use details
        let id = content_block
            .get("id")
            .and_then(|i| i.as_str())
            .unwrap_or("unknown")
            .to_string();
        let name = content_block
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("unknown")
            .to_string();
        let args = content_block.get("input").cloned().unwrap_or(serde_json::json!({}));

        let event = ExpectedEvent::new(id, event_index as usize, name, args, ApiFormat::Anthropic);
        let event_data = ExpectedEventData::from_expected_event(&event, session_id);

        if let Err(e) = llm_api_proxy::notification_socket::send_expected_event(tx, event_data) {
            tracing::warn!("Failed to broadcast expected event from SSE: {:?}", e);
        } else {
            tracing::debug!(
                "Broadcasted expected event from SSE: tool={}, id={}, session={}",
                event.tool_name,
                event.id,
                session_id
            );
        }

        event_index += 1;
    }
}
