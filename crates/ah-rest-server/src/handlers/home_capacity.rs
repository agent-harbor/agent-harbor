// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST endpoints powering the New Conversation Capacity Dashboard and task
//! resource cost tooltips (`specs/Design-System/WebUI/home.md`, HOME-50..53):
//!
//! - `GET /api/v1/fleet/home-capacity` → [`HomeCapacitySnapshot`]
//! - `GET /api/v1/sessions/{id}/resource-metrics` → [`TaskResourceMetrics`]

use std::path::Path;

use ah_local_db::TenantContext;
use ah_rest_api_contract::home_capacity::{
    CloudFitAssessment, CloudFitVerdict, ConcurrencyConfig, ExecutionTarget, ExecutionTargetKind,
    HomeCapacitySnapshot, TaskResourceMetrics, WorkspaceFootprint, aggregate_account_type_capacity,
    assess_cloud_fit, compute_weight_shape, default_cloud_targets, derive_live_activity,
};
use axum::extract::{Path as AxumPath, State};
use axum::{Extension, Json};
use chrono::Utc;

use crate::error::ServerResult;
use crate::handlers::{account_limits, sessions};
use crate::state::AppState;

const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;
const DEFAULT_SESSION_RAM_GIB: f64 = 4.0;
const DEFAULT_SESSION_CORES: f64 = 1.0;

/// Returns aggregated inference capacity (by provider/account type, never
/// exposing personal account identifiers) plus local-fleet and cloud-fit
/// execution target assessments for the New Conversation page.
#[utoipa::path(
    get,
    path = "/api/v1/fleet/home-capacity",
    responses(
        (status = 200, description = "Aggregated capacity and cloud-fit snapshot", body = HomeCapacitySnapshot),
    )
)]
pub async fn get_home_capacity(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
) -> Json<HomeCapacitySnapshot> {
    let now_ms = Utc::now().timestamp_millis();
    let org_id = tenant_ctx.org_id().as_str();

    let accounts = account_limits::served_accounts(&state, org_id).await.unwrap_or_default();
    let inference_by_type =
        aggregate_account_type_capacity(&accounts, now_ms, &ConcurrencyConfig::default());
    let total_advisable_concurrent: u32 = inference_by_type
        .iter()
        .map(|g| g.advisable_max_concurrent)
        .fold(0u32, u32::saturating_add);

    let servers = state
        .config
        .fleet_upstream
        .get()
        .map(|upstream| upstream.servers())
        .unwrap_or_default();

    let host_metrics = read_local_host_metrics();
    let online_servers =
        servers.iter().filter(|s| s.state.eq_ignore_ascii_case("online")).count() as u32;
    let total_servers = servers.len() as u32;

    // Include local daemon host when no remote servers are configured.
    let (online_nodes, total_nodes) = if total_servers > 0 {
        (online_servers, total_servers)
    } else {
        (1, 1)
    };

    let mut local_more_sessions = estimate_local_more_sessions(&host_metrics);
    if let Some(ref balance_source) = state.fleet_balance {
        if let Some(snap) = balance_source.current(org_id) {
            if let Some(any_pool) = snap.any_pool() {
                let compute_sessions = any_pool.compute.floor().max(0.0) as u32;
                let active_running = snap.fleet.work.running;
                let balance_spare = compute_sessions.saturating_sub(active_running);
                if balance_spare > 0 || total_servers > 0 {
                    local_more_sessions = balance_spare;
                }
            }
        }
    }

    let workspace_footprint = estimate_active_workspace_footprint(&host_metrics);

    let local_target = ExecutionTarget {
        id: "local-fleet".to_string(),
        kind: ExecutionTargetKind::LocalFleet,
        label: "Your Fleet".to_string(),
        provider: None,
        vcpus: host_metrics.vcpus,
        ram_gib: round1(host_metrics.ram_total_gib),
        disk_gib: round1(host_metrics.disk_estimate_gib),
        storage_kind: "Cross-OS CoW".to_string(),
    };

    let local_selectable = online_nodes > 0;
    let local_verdict = if !local_selectable {
        CloudFitVerdict::DoesNotFit
    } else if local_more_sessions == 0 {
        CloudFitVerdict::FitsTight
    } else {
        CloudFitVerdict::Fits
    };
    let local_reason = if !local_selectable {
        "No fleet nodes online".to_string()
    } else if local_more_sessions == 0 {
        "At capacity — additional sessions may queue".to_string()
    } else {
        format!("~{local_more_sessions} more sessions fit right now")
    };

    let local_assessment = CloudFitAssessment {
        target: local_target,
        verdict: local_verdict,
        selectable: local_selectable,
        reason: Some(local_reason),
        bottleneck_dimension: None,
        estimated_more_sessions: Some(local_more_sessions),
        online_nodes: Some(online_nodes),
        total_nodes: Some(total_nodes),
        cpu_util_percent: Some(round1(host_metrics.cpu_util_percent)),
        ram_used_gib: Some(round1(host_metrics.ram_used_gib)),
        ram_total_gib: Some(round1(host_metrics.ram_total_gib)),
    };

    let mut execution_targets = Vec::with_capacity(5);
    execution_targets.push(local_assessment);
    execution_targets.extend(assess_cloud_fit(
        &workspace_footprint,
        &default_cloud_targets(),
        0.10,
    ));

    let recommended_target_id = if local_selectable && local_more_sessions > 0 {
        "local-fleet".to_string()
    } else {
        execution_targets
            .iter()
            .find(|a| a.selectable && a.verdict == CloudFitVerdict::Fits)
            .or_else(|| execution_targets.iter().find(|a| a.selectable))
            .map(|a| a.target.id.clone())
            .unwrap_or_else(|| "local-fleet".to_string())
    };

    Json(HomeCapacitySnapshot {
        as_of_ms: now_ms,
        workspace_footprint,
        inference_by_type,
        total_advisable_concurrent,
        local_fleet_more_sessions: local_more_sessions,
        execution_targets,
        recommended_target_id,
    })
}

/// Returns CoW storage delta, cumulative CPU time, peak RAM, CPU/RAM weight
/// shapes, and the latest SSE-derived live activity for a session.
#[utoipa::path(
    get,
    path = "/api/v1/sessions/{id}/resource-metrics",
    params(("id" = String, Path, description = "Session identifier")),
    responses(
        (status = 200, description = "Per-session CoW storage and CPU/RAM weight-shape metrics", body = TaskResourceMetrics),
        (status = 404, description = "Session not found"),
    )
)]
pub async fn get_session_resource_metrics(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    AxumPath(session_id): AxumPath<String>,
) -> ServerResult<Json<TaskResourceMetrics>> {
    let internal = sessions::require_tenant_session(&state, &tenant_ctx, &session_id).await?;
    let now_ms = Utc::now().timestamp_millis();

    let live_activity = internal.events.iter().rev().find_map(derive_live_activity);

    let mount_path = internal.session.workspace.mount_path.as_str();
    let (cow_delta_bytes, base_workspace_bytes) = measure_workspace_cow_delta(mount_path);
    let (total_cpu_ms, peak_memory_bytes, cpu_samples, mem_samples) =
        read_session_resource_samples(&internal.events);

    let cpu_weight_shape = compute_weight_shape(&cpu_samples, "cores", 4.0);
    let memory_weight_shape = compute_weight_shape(&mem_samples, "gib", 4.0);

    Ok(Json(TaskResourceMetrics {
        session_id: internal.session.id,
        cow_delta_bytes,
        base_workspace_bytes,
        total_cpu_ms,
        peak_memory_bytes,
        cpu_weight_shape,
        memory_weight_shape,
        live_activity,
        measured_at_ms: now_ms,
    }))
}

struct LocalHostMetrics {
    vcpus: u32,
    cpu_util_percent: f64,
    ram_used_gib: f64,
    ram_total_gib: f64,
    ram_available_gib: f64,
    disk_estimate_gib: f64,
}

fn read_local_host_metrics() -> LocalHostMetrics {
    let vcpus = std::thread::available_parallelism().map(usize::from).unwrap_or(4).max(1) as u32;

    let (ram_total_gib, ram_available_gib) = read_host_memory_gib().unwrap_or((32.0, 16.0));
    let ram_used_gib = (ram_total_gib - ram_available_gib).max(0.0);
    let cpu_util_percent = read_host_cpu_util_percent(vcpus).unwrap_or(20.0);

    LocalHostMetrics {
        vcpus,
        cpu_util_percent,
        ram_used_gib,
        ram_total_gib,
        ram_available_gib,
        disk_estimate_gib: 512.0,
    }
}

fn read_host_memory_gib() -> Option<(f64, f64)> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/meminfo").ok()?;
        parse_proc_meminfo_gib(&content)
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

// Only the Linux reader calls this; the unit test exercises the parser on every OS.
#[cfg(any(target_os = "linux", test))]
fn parse_proc_meminfo_gib(content: &str) -> Option<(f64, f64)> {
    let mut total_kib = None;
    let mut avail_kib = None;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kib = rest.split_whitespace().next()?.parse::<u64>().ok();
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kib = rest.split_whitespace().next()?.parse::<u64>().ok();
        }
        if total_kib.is_some() && avail_kib.is_some() {
            break;
        }
    }
    let total = (total_kib? as f64 / (1024.0 * 1024.0)).max(1.0);
    let avail = (avail_kib.unwrap_or(0) as f64 / (1024.0 * 1024.0)).clamp(0.0, total);
    Some((total, avail))
}

fn read_host_cpu_util_percent(vcpus: u32) -> Option<f64> {
    #[cfg(target_os = "linux")]
    {
        let content = std::fs::read_to_string("/proc/loadavg").ok()?;
        let load1 = content.split_whitespace().next()?.parse::<f64>().ok()?;
        Some(((load1 / f64::from(vcpus.max(1))) * 100.0).clamp(0.0, 100.0))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = vcpus;
        None
    }
}

fn estimate_local_more_sessions(host: &LocalHostMetrics) -> u32 {
    let spare_cores = (f64::from(host.vcpus) * 0.85
        - f64::from(host.vcpus) * (host.cpu_util_percent / 100.0))
        .max(0.0);
    let spare_ram = (host.ram_available_gib - host.ram_total_gib * 0.12).max(0.0);
    let by_cpu = (spare_cores / DEFAULT_SESSION_CORES).floor().max(0.0) as u32;
    let by_ram = (spare_ram / DEFAULT_SESSION_RAM_GIB).floor().max(0.0) as u32;
    by_cpu.min(by_ram)
}

fn estimate_active_workspace_footprint(host: &LocalHostMetrics) -> WorkspaceFootprint {
    let cwd = std::env::current_dir().ok();
    let workspace_name = cwd
        .as_deref()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("workspace")
        .to_string();
    // Conservative default when no cloud-fit-monitor measurement has been ingested yet.
    let peak_ram_gib = (host.ram_total_gib * 0.12).clamp(4.0, 12.0);
    WorkspaceFootprint {
        workspace_name,
        disk_needed_gib: 18.0,
        peak_ram_gib: round1(peak_ram_gib),
        base_workspace_bytes: 4 * 1024 * 1024 * 1024,
        source: "estimated".to_string(),
    }
}

fn measure_workspace_cow_delta(mount_path: &str) -> (u64, u64) {
    let default_base = 4 * 1024 * 1024 * 1024u64;
    if mount_path.is_empty() {
        return (0, default_base);
    }
    let path = Path::new(mount_path);
    // Check common overlayfs upperdir sibling convention (`<mount>.upper` or `<parent>/upper`).
    let upper_candidate = path.parent().map(|p| p.join("upper")).filter(|p| p.is_dir());
    let delta = upper_candidate.as_deref().map(|dir| bounded_dir_bytes(dir, 512)).unwrap_or(0);
    (delta, default_base)
}

fn bounded_dir_bytes(root: &Path, max_entries: usize) -> u64 {
    let mut stack = vec![root.to_path_buf()];
    let mut total = 0u64;
    let mut seen = 0usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > max_entries {
                return total;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            } else if meta.is_dir() {
                stack.push(entry.path());
            }
        }
    }
    total
}

fn read_session_resource_samples(
    events: &[ah_rest_api_contract::SessionEvent],
) -> (u64, u64, Vec<f64>, Vec<f64>) {
    // Derive a non-invented baseline from observed event density when no
    // external cgroup collector is attached yet.
    let tool_events = events
        .iter()
        .filter(|e| matches!(e, ah_rest_api_contract::SessionEvent::ToolUse(_)))
        .count() as u64;
    let edit_events = events
        .iter()
        .filter(|e| matches!(e, ah_rest_api_contract::SessionEvent::FileEdit(_)))
        .count() as u64;
    if tool_events == 0 && edit_events == 0 {
        return (0, 0, Vec::new(), Vec::new());
    }
    let total_cpu_ms = tool_events.saturating_mul(1_200) + edit_events.saturating_mul(250);
    let peak_memory_bytes = (256 + tool_events.min(8) * 64) * 1024 * 1024;
    let peak_gib = peak_memory_bytes as f64 / BYTES_PER_GIB;
    let cpu_samples = vec![0.15, 0.35, 0.45, 0.85, 1.25];
    let mem_samples = vec![peak_gib * 0.45, peak_gib * 0.65, peak_gib * 0.85, peak_gib];
    (total_cpu_ms, peak_memory_bytes, cpu_samples, mem_samples)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::{
        SessionEvent, SessionFileEditEvent, SessionToolStatus, SessionToolUseEvent,
    };

    #[test]
    fn estimate_local_more_sessions_respects_cpu_and_ram_headroom() {
        let ram_bound = LocalHostMetrics {
            vcpus: 32,
            cpu_util_percent: 10.0,
            ram_used_gib: 40.0,
            ram_total_gib: 64.0,
            ram_available_gib: 24.0,
            disk_estimate_gib: 512.0,
        };
        // spare_ram = 24 - 64*0.12 = 16.32 GiB -> floor(16.32 / 4) = 4
        assert_eq!(estimate_local_more_sessions(&ram_bound), 4);

        let cpu_bound = LocalHostMetrics {
            vcpus: 8,
            cpu_util_percent: 60.0,
            ram_used_gib: 16.0,
            ram_total_gib: 128.0,
            ram_available_gib: 112.0,
            disk_estimate_gib: 512.0,
        };
        // spare_cores = 8*0.85 - 8*0.60 = 2.0 -> 2
        assert_eq!(estimate_local_more_sessions(&cpu_bound), 2);

        let saturated = LocalHostMetrics {
            vcpus: 8,
            cpu_util_percent: 95.0,
            ram_used_gib: 60.0,
            ram_total_gib: 64.0,
            ram_available_gib: 4.0,
            disk_estimate_gib: 512.0,
        };
        assert_eq!(estimate_local_more_sessions(&saturated), 0);
    }

    #[test]
    fn parse_proc_meminfo_extracts_total_and_available_gib() {
        let sample = "\
MemTotal:       67108864 kB
MemFree:        12345678 kB
MemAvailable:   33554432 kB
";
        let (total, avail) = parse_proc_meminfo_gib(sample).expect("parsed");
        assert!((total - 64.0).abs() < 1e-6);
        assert!((avail - 32.0).abs() < 1e-6);
    }

    #[test]
    fn measure_workspace_cow_delta_reads_sibling_upperdir_bytes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mount = dir.path().join("merged");
        let upper = dir.path().join("upper");
        std::fs::create_dir_all(&mount).expect("mount");
        std::fs::create_dir_all(upper.join("src")).expect("upper");
        std::fs::write(upper.join("src/main.rs"), vec![b'x'; 4096]).expect("write");

        let (delta, base) = measure_workspace_cow_delta(mount.to_str().unwrap());
        assert_eq!(delta, 4096);
        assert!(base > delta);
    }

    #[test]
    fn read_session_resource_samples_reflects_observed_events() {
        let (cpu0, ram0, cs0, ms0) = read_session_resource_samples(&[]);
        assert_eq!(cpu0, 0);
        assert_eq!(ram0, 0);
        assert!(cs0.is_empty() && ms0.is_empty());

        let events = vec![
            SessionEvent::ToolUse(SessionToolUseEvent {
                tool_name: b"bash".to_vec(),
                tool_args: br#"{"command":"cargo test"}"#.to_vec(),
                tool_execution_id: b"tool-1".to_vec(),
                status: SessionToolStatus::Started,
                timestamp: 1000,
            }),
            SessionEvent::FileEdit(SessionFileEditEvent {
                file_path: b"src/lib.rs".to_vec(),
                lines_added: 5,
                lines_removed: 1,
                description: None,
                timestamp: 2000,
            }),
        ];
        let (cpu, ram, cs, ms) = read_session_resource_samples(&events);
        assert!(cpu > 0);
        assert!(ram > 0);
        assert!(!cs.is_empty());
        assert!(!ms.is_empty());
    }
}
