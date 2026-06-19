// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared lifecycle integration for `ah desktop session`.

#![allow(clippy::disallowed_methods)] // CLI commands intentionally print user-facing output.

use std::process::{Command, Stdio};
use std::time::Duration;

use ah_automation_sessions::{
    Entity, EntityKind, NewEntity, ProcessRef, Registry, read_process_info,
};
use anyhow::{Context, Result, anyhow, bail};
use chrono::Utc;
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use tokio::time::sleep;

pub(crate) const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 30 * 60;
const MAX_IDLE_TIMEOUT_SECS: u64 = 24 * 60 * 60;
pub(crate) const DEFAULT_APPIUM_ENDPOINT: &str = "http://127.0.0.1:4723";
const EXIT_UNAVAILABLE: i32 = 69;

#[derive(Debug, Clone, Args)]
pub struct SessionArgs {
    #[command(subcommand)]
    pub command: SessionCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum SessionCommands {
    /// Create a desktop session
    New(NewSessionArgs),
    /// List alive desktop sessions
    List(ListSessionsArgs),
    /// Show one desktop session
    Info(InfoSessionArgs),
    /// Attach the current shell to a session for implicit targeting
    Attach(AttachSessionArgs),
    /// Start a subshell with AH_DESKTOP_SESSION exported
    Shell(ShellSessionArgs),
    /// Kill desktop sessions
    Kill(KillSessionArgs),
}

impl SessionArgs {
    pub async fn run(self) -> Result<()> {
        match self.command {
            SessionCommands::New(args) => args.run().await,
            SessionCommands::List(args) => args.run(),
            SessionCommands::Info(args) => args.run(),
            SessionCommands::Attach(args) => args.run(),
            SessionCommands::Shell(args) => args.run(),
            SessionCommands::Kill(args) => args.run(),
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct NewSessionArgs {
    /// Friendly name for later lookup
    #[arg(long)]
    pub name: Option<String>,

    /// Idle timeout in seconds; 0 disables host-side idle reaping
    #[arg(long, default_value_t = DEFAULT_IDLE_TIMEOUT_SECS)]
    pub idle_timeout: u64,

    /// Start an interactive shell with AH_DESKTOP_SESSION exported
    #[arg(long)]
    pub start_shell: bool,

    /// Emit JSON instead of the bare session ID
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct ListSessionsArgs {
    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct InfoSessionArgs {
    /// Session ID or friendly name
    pub id_or_name: String,

    /// Emit JSON
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct AttachSessionArgs {
    /// Session ID or friendly name
    pub id_or_name: String,
}

#[derive(Debug, Clone, Args)]
pub struct ShellSessionArgs {
    /// Session ID or friendly name
    pub id_or_name: String,
}

#[derive(Debug, Clone, Args)]
pub struct KillSessionArgs {
    /// Session IDs or friendly names
    pub targets: Vec<String>,

    /// Kill all alive desktop sessions
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Clone, Args)]
pub struct InternalSessionHostArgs {
    #[arg(long)]
    pub id: String,

    #[arg(long)]
    pub profile: String,

    #[arg(long)]
    pub idle_timeout: u64,

    #[arg(long)]
    pub owner_pid: u32,

    #[arg(long)]
    pub owner_pid_start_time: u64,

    #[arg(long)]
    pub endpoint: String,

    #[arg(long)]
    pub name: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct DesktopTargetSession {
    pub entity: Entity,
    pub created: bool,
    pub backend: DesktopSessionBackend,
    endpoint: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopSessionBackend {
    Real,
    Mock,
}

impl DesktopSessionBackend {
    pub(crate) fn from_env() -> Self {
        if std::env::var("AH_DESKTOP_SESSION_BACKEND").as_deref() == Ok("mock") {
            Self::Mock
        } else {
            Self::Real
        }
    }
}

impl DesktopTargetSession {
    pub(crate) fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub(crate) fn is_mock(&self) -> bool {
        self.backend == DesktopSessionBackend::Mock
    }
}

impl NewSessionArgs {
    async fn run(self) -> Result<()> {
        let created = create_desktop_session(CreateDesktopSessionOptions {
            name: self.name,
            idle_timeout: Duration::from_secs(resolve_requested_idle_timeout(self.idle_timeout)?),
            endpoint: DEFAULT_APPIUM_ENDPOINT.to_string(),
        })
        .await?;

        if self.start_shell {
            print_shell_banner(&created);
            std::process::exit(spawn_session_shell(&created)?);
        }

        if self.json {
            println!("{}", serde_json::to_string_pretty(&entity_json(&created))?);
        } else {
            println!("{}", created.id);
        }
        Ok(())
    }
}

impl ListSessionsArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let mut entities = registry.list()?;
        entities.sort_by(|a, b| a.id.cmp(&b.id));

        if self.json {
            let rows: Vec<Value> = entities.iter().map(entity_json).collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "sessions": rows }))?
            );
            return Ok(());
        }

        if entities.is_empty() {
            println!("No desktop sessions found.");
            return Ok(());
        }

        println!("{:<18} {:<18} {:<14} PID", "ID", "NAME", "BACKEND");
        for entity in entities {
            println!(
                "{:<18} {:<18} {:<14} {}",
                entity.id,
                entity.name.as_deref().unwrap_or("-"),
                backend_from_entity(&entity),
                entity.pid
            );
        }
        Ok(())
    }
}

impl InfoSessionArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let entity = match registry.get(&self.id_or_name)? {
            Some(entity) => entity,
            None => exit_session_not_found(&self.id_or_name),
        };

        if self.json {
            println!("{}", serde_json::to_string_pretty(&entity_json(&entity))?);
        } else {
            println!("ID:        {}", entity.id);
            println!("Name:      {}", entity.name.as_deref().unwrap_or("-"));
            println!("Backend:   {}", backend_from_entity(&entity));
            println!("PID:       {}", entity.pid);
            println!("Idle:      {}s", entity.idle_timeout_seconds);
            println!(
                "Endpoint:  {}",
                endpoint_from_entity(&entity, DEFAULT_APPIUM_ENDPOINT)
            );
            println!("State:     lifecycle-ready");
        }
        Ok(())
    }
}

impl AttachSessionArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let owner = owner_process_ref()?;
        let entity = match registry.attach(&self.id_or_name, owner) {
            Ok(entity) => entity,
            Err(ah_automation_sessions::Error::NotFound(_)) => {
                exit_session_not_found(&self.id_or_name)
            }
            Err(err) => return Err(err.into()),
        };
        println!(
            "Attached ah desktop session: {}",
            display_entity_name(&entity)
        );
        Ok(())
    }
}

impl ShellSessionArgs {
    fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let entity = match registry.get(&self.id_or_name)? {
            Some(entity) => entity,
            None => exit_session_not_found(&self.id_or_name),
        };
        print_shell_banner(&entity);
        std::process::exit(spawn_session_shell(&entity)?);
    }
}

impl KillSessionArgs {
    fn run(self) -> Result<()> {
        if (self.all && !self.targets.is_empty()) || (!self.all && self.targets.is_empty()) {
            bail!("pass at least one session ID/name, or use --all");
        }

        let registry = Registry::open(EntityKind::Desktop)?;
        let targets = if self.all {
            registry.list()?.into_iter().map(|entity| entity.id).collect()
        } else {
            self.targets
        };

        for target in targets {
            kill_one(&registry, &target)?;
        }
        Ok(())
    }
}

impl InternalSessionHostArgs {
    pub async fn run(self) -> Result<()> {
        let registry = Registry::open(EntityKind::Desktop)?;
        let backend = DesktopSessionBackend::from_env();

        #[cfg(target_os = "linux")]
        let mut _substrate = None;
        #[cfg(target_os = "linux")]
        if backend == DesktopSessionBackend::Real {
            _substrate = Some(super::linux_substrate::LinuxSubstrate::bootstrap()?);
        }
        #[cfg(not(target_os = "linux"))]
        if backend == DesktopSessionBackend::Real {
            bail!("desktop session hosts are only implemented on Linux outside mock mode");
        }

        let self_ref = self_process_ref()?;
        let entity = registry.register(NewEntity {
            id: self.id.clone(),
            name: self.name,
            profile: self.profile,
            pid: self_ref.pid,
            pid_start_time: self_ref.start_time,
            owner_pid: self.owner_pid,
            owner_pid_start_time: self.owner_pid_start_time,
            rpc_endpoint: Some(rpc_endpoint_for_backend(backend, &self.endpoint)),
            idle_timeout: Duration::from_secs(self.idle_timeout),
        })?;

        loop {
            sleep(Duration::from_millis(250)).await;
            let entity = match registry.get(&entity.id)? {
                Some(entity) => entity,
                None => break,
            };
            if should_reap(&entity) {
                let _ = registry.remove(&entity.id);
                break;
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CreateDesktopSessionOptions {
    pub name: Option<String>,
    pub idle_timeout: Duration,
    pub endpoint: String,
}

pub(crate) async fn create_desktop_session(options: CreateDesktopSessionOptions) -> Result<Entity> {
    ensure_unique_name(options.name.as_deref())?;
    let registry = Registry::open(EntityKind::Desktop)?;
    let uuid = uuid::Uuid::now_v7().simple().to_string();
    let id = format!("d-{}", &uuid[..12]);
    let owner = owner_process_ref()?;

    let mut host = spawn_lifecycle_host(&id, &options, owner)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(entity) = registry.get(&id)? {
            std::mem::forget(host);
            return Ok(entity);
        }
        if let Some(status) = host.try_wait()? {
            bail!("desktop lifecycle host exited before registration: {status}");
        }
        if std::time::Instant::now() >= deadline {
            let _ = host.kill();
            let _ = host.wait();
            bail!("timed out waiting for desktop session registration {id}");
        }
        sleep(Duration::from_millis(50)).await;
    }
}

pub(crate) fn register_current_process_session(
    name: Option<String>,
    idle_timeout: Duration,
    endpoint: String,
) -> Result<Entity> {
    ensure_unique_name(name.as_deref())?;
    let registry = Registry::open(EntityKind::Desktop)?;
    let uuid = uuid::Uuid::now_v7().simple().to_string();
    let id = format!("d-{}", &uuid[..12]);
    let self_ref = self_process_ref()?;
    let owner = owner_process_ref().unwrap_or(self_ref);
    registry
        .register(NewEntity {
            id,
            name,
            profile: "local".to_string(),
            pid: self_ref.pid,
            pid_start_time: self_ref.start_time,
            owner_pid: owner.pid,
            owner_pid_start_time: owner.start_time,
            rpc_endpoint: Some(rpc_endpoint_for_backend(
                DesktopSessionBackend::from_env(),
                &endpoint,
            )),
            idle_timeout,
        })
        .map_err(Into::into)
}

pub(crate) fn unregister_session(id: &str) {
    if let Ok(registry) = Registry::open(EntityKind::Desktop) {
        let _ = registry.remove(id);
    }
}

pub(crate) async fn resolve_or_create_target_session(
    explicit: Option<&str>,
    force_new: bool,
    endpoint: &str,
) -> Result<DesktopTargetSession> {
    let registry = Registry::open(EntityKind::Desktop)?;
    let (entity, created) = if force_new {
        let entity = create_desktop_session(CreateDesktopSessionOptions {
            name: None,
            idle_timeout: Duration::from_secs(default_idle_timeout_secs()?),
            endpoint: endpoint.to_string(),
        })
        .await?;
        eprintln!("Created desktop session: {}", entity.id);
        (entity, true)
    } else {
        match resolve_target_session(&registry, explicit)? {
            Some(entity) => (entity, false),
            None => {
                let entity = create_desktop_session(CreateDesktopSessionOptions {
                    name: None,
                    idle_timeout: Duration::from_secs(default_idle_timeout_secs()?),
                    endpoint: endpoint.to_string(),
                })
                .await?;
                (entity, true)
            }
        }
    };
    let entity = registry.touch(&entity.id)?;
    let backend = backend_from_entity_kind(&entity);
    let endpoint = endpoint_from_entity(&entity, endpoint);
    Ok(DesktopTargetSession {
        entity,
        created,
        backend,
        endpoint,
    })
}

pub(crate) fn resolve_existing_target_session(
    explicit: Option<&str>,
    endpoint: &str,
) -> Result<DesktopTargetSession> {
    let registry = Registry::open(EntityKind::Desktop)?;
    let entity = match resolve_target_session(&registry, explicit)? {
        Some(entity) => entity,
        None => {
            eprintln!("No desktop session resolved");
            std::process::exit(EXIT_UNAVAILABLE);
        }
    };
    let entity = registry.touch(&entity.id)?;
    let backend = backend_from_entity_kind(&entity);
    let endpoint = endpoint_from_entity(&entity, endpoint);
    Ok(DesktopTargetSession {
        entity,
        created: false,
        backend,
        endpoint,
    })
}

pub(crate) fn mock_tree(
    session: &DesktopTargetSession,
) -> ah_domain_types::desktop_protocol::AccessibilityNode {
    ah_domain_types::desktop_protocol::AccessibilityNode {
        path: "/desktop".to_string(),
        role: "desktop".to_string(),
        name: format!("Mock Desktop Session {}", session.entity.id),
        value: None,
        text: None,
        bounds: Some([0.0, 0.0, 1280.0, 900.0]),
        states: vec!["enabled".to_string()],
        actions: Vec::new(),
        children: Vec::new(),
    }
}

fn resolve_target_session(registry: &Registry, explicit: Option<&str>) -> Result<Option<Entity>> {
    if let Some(id_or_name) = explicit {
        return match registry.get(id_or_name)? {
            Some(entity) => Ok(Some(entity)),
            None => {
                eprintln!("Desktop session not found: {id_or_name}");
                std::process::exit(EXIT_UNAVAILABLE);
            }
        };
    }

    if let Ok(value) = std::env::var(EntityKind::Desktop.env_var()) {
        if !value.trim().is_empty() {
            return match registry.get(value.trim())? {
                Some(entity) => Ok(Some(entity)),
                None => {
                    eprintln!(
                        "{} points to a missing desktop session: {}",
                        EntityKind::Desktop.env_var(),
                        value.trim()
                    );
                    std::process::exit(EXIT_UNAVAILABLE);
                }
            };
        }
    }

    Ok(registry.resolve_default(std::process::id(), None)?)
}

fn spawn_lifecycle_host(
    id: &str,
    options: &CreateDesktopSessionOptions,
    owner: ProcessRef,
) -> Result<std::process::Child> {
    let exe = std::env::current_exe().context("resolving current ah executable")?;
    let mut cmd = Command::new(exe);
    cmd.arg("desktop")
        .arg("internal-session-host")
        .arg("--id")
        .arg(id)
        .arg("--profile")
        .arg("local")
        .arg("--idle-timeout")
        .arg(options.idle_timeout.as_secs().to_string())
        .arg("--owner-pid")
        .arg(owner.pid.to_string())
        .arg("--owner-pid-start-time")
        .arg(owner.start_time.to_string())
        .arg("--endpoint")
        .arg(&options.endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(name) = options.name.as_deref() {
        cmd.arg("--name").arg(name);
    }
    cmd.spawn().context("spawning desktop lifecycle host")
}

fn validate_idle_timeout(value: u64) -> Result<u64> {
    if value > MAX_IDLE_TIMEOUT_SECS {
        bail!("--idle-timeout must be <= {MAX_IDLE_TIMEOUT_SECS} seconds");
    }
    Ok(value)
}

fn resolve_requested_idle_timeout(value: u64) -> Result<u64> {
    if value == DEFAULT_IDLE_TIMEOUT_SECS {
        default_idle_timeout_secs()
    } else {
        validate_idle_timeout(value)
    }
}

fn default_idle_timeout_secs() -> Result<u64> {
    let value = std::env::var("AH_DESKTOP_TEST_DEFAULT_IDLE_TIMEOUT_SECS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(DEFAULT_IDLE_TIMEOUT_SECS);
    validate_idle_timeout(value)
}

fn ensure_unique_name(name: Option<&str>) -> Result<()> {
    let Some(name) = name else {
        return Ok(());
    };
    let registry = Registry::open(EntityKind::Desktop)?;
    if registry
        .list()?
        .iter()
        .any(|entity| entity.name.as_deref().is_some_and(|entity_name| entity_name == name))
    {
        bail!("desktop session name is already in use: {name}");
    }
    Ok(())
}

fn entity_json(entity: &Entity) -> Value {
    let mut value = serde_json::to_value(entity).expect("entity serializes");
    if let Value::Object(ref mut map) = value {
        map.insert(
            "state".to_string(),
            Value::String("lifecycle-ready".to_string()),
        );
        map.insert(
            "backend".to_string(),
            Value::String(backend_from_entity(entity).to_string()),
        );
        map.insert(
            "endpoint".to_string(),
            Value::String(endpoint_from_entity(entity, DEFAULT_APPIUM_ENDPOINT)),
        );
        map.insert(
            "idle_seconds_remaining".to_string(),
            match seconds_until_reap(entity) {
                Some(seconds) => Value::Number(seconds.into()),
                None => Value::Null,
            },
        );
    }
    value
}

fn should_reap(entity: &Entity) -> bool {
    if entity.idle_timeout_seconds == 0 {
        return false;
    }
    let idle_for = Utc::now()
        .signed_duration_since(entity.last_active_at)
        .to_std()
        .unwrap_or_default();
    idle_for >= Duration::from_secs(entity.idle_timeout_seconds.into())
}

fn seconds_until_reap(entity: &Entity) -> Option<u64> {
    if entity.idle_timeout_seconds == 0 {
        return None;
    }
    let idle_for = Utc::now()
        .signed_duration_since(entity.last_active_at)
        .to_std()
        .unwrap_or_default();
    Some(
        Duration::from_secs(entity.idle_timeout_seconds.into())
            .saturating_sub(idle_for)
            .as_secs(),
    )
}

fn owner_process_ref() -> Result<ProcessRef> {
    let self_pid = std::process::id();
    let self_info = read_process_info(self_pid)?
        .ok_or_else(|| anyhow!("current process {self_pid} is not visible"))?;
    let parent_info = read_process_info(self_info.ppid)?
        .ok_or_else(|| anyhow!("parent process {} is not visible", self_info.ppid))?;
    Ok(ProcessRef {
        pid: parent_info.pid,
        start_time: parent_info.start_time,
    })
}

fn self_process_ref() -> Result<ProcessRef> {
    let pid = std::process::id();
    let info = read_process_info(pid)?.ok_or_else(|| anyhow!("current process is not visible"))?;
    Ok(ProcessRef {
        pid: info.pid,
        start_time: info.start_time,
    })
}

fn rpc_endpoint_for_backend(backend: DesktopSessionBackend, endpoint: &str) -> String {
    match backend {
        DesktopSessionBackend::Real => format!("appium:{endpoint}"),
        DesktopSessionBackend::Mock => format!("mock:{endpoint}"),
    }
}

fn backend_from_entity(entity: &Entity) -> &'static str {
    match backend_from_entity_kind(entity) {
        DesktopSessionBackend::Real => "real",
        DesktopSessionBackend::Mock => "mock",
    }
}

fn backend_from_entity_kind(entity: &Entity) -> DesktopSessionBackend {
    match entity.rpc_endpoint.as_deref() {
        Some(endpoint) if endpoint.starts_with("mock:") => DesktopSessionBackend::Mock,
        _ => DesktopSessionBackend::Real,
    }
}

fn endpoint_from_entity(entity: &Entity, fallback: &str) -> String {
    entity
        .rpc_endpoint
        .as_deref()
        .and_then(|endpoint| {
            endpoint.strip_prefix("appium:").or_else(|| endpoint.strip_prefix("mock:"))
        })
        .filter(|endpoint| !endpoint.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn display_entity_name(entity: &Entity) -> &str {
    entity.name.as_deref().unwrap_or(&entity.id)
}

fn print_shell_banner(entity: &Entity) {
    let idle = if entity.idle_timeout_seconds == 0 {
        "disabled".to_string()
    } else {
        format!("{}s", entity.idle_timeout_seconds)
    };
    println!(
        "Active ah desktop session: {} (idle: {})",
        display_entity_name(entity),
        idle
    );
}

fn spawn_session_shell(entity: &Entity) -> Result<i32> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());
    let status = Command::new(&shell)
        .arg("-i")
        .env(EntityKind::Desktop.env_var(), &entity.id)
        .status()
        .with_context(|| format!("spawning interactive shell {shell}"))?;
    Ok(status.code().unwrap_or(1))
}

fn kill_one(registry: &Registry, target: &str) -> Result<()> {
    let entity = match registry.get(target)? {
        Some(entity) => entity,
        None => {
            eprintln!("Warning: desktop session not found or already reaped: {target}");
            return Ok(());
        }
    };
    let _ = registry.remove(&entity.id)?;
    terminate_process(entity.pid);
    Ok(())
}

fn terminate_process(pid: u32) {
    #[cfg(unix)]
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }

    #[cfg(windows)]
    {
        let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).status();
    }
}

fn exit_session_not_found(target: &str) -> ! {
    eprintln!("Desktop session not found: {target}");
    std::process::exit(EXIT_UNAVAILABLE);
}
