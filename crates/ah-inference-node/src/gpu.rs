// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The GPU inventory and the start-time GPU check (Inference-Node.md
//! IN-AREQ7).
//!
//! The node reads the GPUs through `nvidia-smi` queries in CSV form
//! (<https://docs.nvidia.com/deploy/nvidia-smi/index.html>, "--query-gpu" and
//! "--query-compute-apps"). Every query is restricted to the cards an engine
//! may use (`-i <index,...>`): `nvidia-smi` ignores `CUDA_VISIBLE_DEVICES`, so
//! an unrestricted query would size or block an engine by cards it never
//! touches. That was the fleet's llm-serve defect (infra issue
//! `2026-11-27-llm-serve-counts-and-preflights-every-gpu-…`).
//!
//! Parsing is separated from running the tool, so the parsers are tested on
//! recorded output and the runner can be pointed at a fixture executable.

use std::path::PathBuf;
use std::process::Stdio;

use serde::Serialize;

/// One GPU as `nvidia-smi --query-gpu` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Gpu {
    pub index: u32,
    pub uuid: String,
    pub name: String,
    pub memory_used_mib: u64,
    pub memory_total_mib: u64,
    pub utilization_percent: u32,
}

/// One process holding GPU memory, from `--query-compute-apps`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GpuProcess {
    pub gpu_uuid: String,
    pub pid: u32,
    pub name: String,
    pub used_memory_mib: u64,
}

/// Why the GPU tool could not be read.
#[derive(Debug, thiserror::Error)]
pub enum GpuError {
    #[error("cannot run {tool}: {source}")]
    Spawn {
        tool: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{tool} failed ({status}): {stderr}")]
    Failed {
        tool: String,
        status: String,
        stderr: String,
    },
    #[error("cannot parse {tool} output line {line:?}: {reason}")]
    Parse {
        tool: String,
        line: String,
        reason: String,
    },
}

/// Runs `nvidia-smi` (or the executable `AH_INFERENCE_NVIDIA_SMI` names, for
/// tests and for hosts that install it elsewhere).
#[derive(Debug, Clone)]
pub struct GpuTool {
    program: PathBuf,
}

impl Default for GpuTool {
    fn default() -> Self {
        let program = std::env::var_os("AH_INFERENCE_NVIDIA_SMI")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("nvidia-smi"));
        Self { program }
    }
}

const GPU_FIELDS: &str = "index,uuid,name,memory.used,memory.total,utilization.gpu";
const APP_FIELDS: &str = "gpu_uuid,pid,process_name,used_memory";

impl GpuTool {
    /// A tool that runs `program`.
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    async fn query(&self, args: &[String]) -> Result<String, GpuError> {
        let tool = self.program.display().to_string();
        let output = tokio::process::Command::new(&self.program)
            .args(args)
            .stdin(Stdio::null())
            .output()
            .await
            .map_err(|source| GpuError::Spawn {
                tool: tool.clone(),
                source,
            })?;
        if !output.status.success() {
            return Err(GpuError::Failed {
                tool,
                status: output.status.to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn select(indices: &[u32]) -> Vec<String> {
        if indices.is_empty() {
            Vec::new()
        } else {
            let list: Vec<String> = indices.iter().map(u32::to_string).collect();
            vec!["-i".into(), list.join(",")]
        }
    }

    /// The GPUs with these indices (every GPU when `indices` is empty).
    pub async fn gpus(&self, indices: &[u32]) -> Result<Vec<Gpu>, GpuError> {
        let mut args = Self::select(indices);
        args.push(format!("--query-gpu={GPU_FIELDS}"));
        args.push("--format=csv,noheader,nounits".into());
        parse_gpus(
            &self.query(&args).await?,
            &self.program.display().to_string(),
        )
    }

    /// The processes holding memory on these GPUs.
    pub async fn processes(&self, indices: &[u32]) -> Result<Vec<GpuProcess>, GpuError> {
        let mut args = Self::select(indices);
        args.push(format!("--query-compute-apps={APP_FIELDS}"));
        args.push("--format=csv,noheader,nounits".into());
        parse_processes(
            &self.query(&args).await?,
            &self.program.display().to_string(),
        )
    }
}

fn fields(line: &str) -> Vec<&str> {
    line.split(',').map(str::trim).collect()
}

fn parse_err(tool: &str, line: &str, reason: impl Into<String>) -> GpuError {
    GpuError::Parse {
        tool: tool.to_string(),
        line: line.to_string(),
        reason: reason.into(),
    }
}

/// `nvidia-smi` prints `[N/A]` or `[Not Supported]` for a value it cannot
/// read; those count as zero.
fn number(value: &str) -> Option<u64> {
    if value.starts_with('[') {
        Some(0)
    } else {
        value.parse().ok()
    }
}

/// Parses `--query-gpu=index,uuid,name,memory.used,memory.total,utilization.gpu`.
pub fn parse_gpus(text: &str, tool: &str) -> Result<Vec<Gpu>, GpuError> {
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|line| {
            let f = fields(line);
            if f.len() != 6 {
                return Err(parse_err(
                    tool,
                    line,
                    format!("expected 6 fields, got {}", f.len()),
                ));
            }
            let num = |i: usize| {
                number(f[i])
                    .ok_or_else(|| parse_err(tool, line, format!("field {i} is not a number")))
            };
            Ok(Gpu {
                index: num(0)? as u32,
                uuid: f[1].to_string(),
                name: f[2].to_string(),
                memory_used_mib: num(3)?,
                memory_total_mib: num(4)?,
                utilization_percent: num(5)? as u32,
            })
        })
        .collect()
}

/// Parses `--query-compute-apps=gpu_uuid,pid,process_name,used_memory`.
/// A process name may contain commas, so the name is everything between the
/// second and the last field.
pub fn parse_processes(text: &str, tool: &str) -> Result<Vec<GpuProcess>, GpuError> {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.contains("No running processes found"))
        .map(|line| {
            let f = fields(line);
            if f.len() < 4 {
                return Err(parse_err(
                    tool,
                    line,
                    format!("expected 4 fields, got {}", f.len()),
                ));
            }
            let pid = f[1].parse().map_err(|_| parse_err(tool, line, "the pid is not a number"))?;
            let used = number(f[f.len() - 1])
                .ok_or_else(|| parse_err(tool, line, "used_memory is not a number"))?;
            Ok(GpuProcess {
                gpu_uuid: f[0].to_string(),
                pid,
                name: f[2..f.len() - 1].join(","),
                used_memory_mib: used,
            })
        })
        .collect()
}

/// Why an engine may not start on its GPUs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GpuCheckError {
    #[error("GPU {index} does not exist on this host (it has {available:?})")]
    Missing { index: u32, available: Vec<u32> },
    #[error(
        "GPU {index} holds {foreign_mib} MiB of other processes' memory, more than the engine's budget of {budget_mib} MiB; holders: {holders}"
    )]
    OverBudget {
        index: u32,
        foreign_mib: u64,
        budget_mib: u64,
        holders: String,
    },
}

/// Checks that an engine confined to `wanted` GPUs may start (IN-AREQ7):
/// every wanted GPU exists, and none holds more foreign memory than
/// `budget_mib`. Memory held by `own_pids` (the engine's own earlier
/// instance, being replaced) is not foreign. `gpus` and `processes` must
/// come from queries restricted to `wanted`.
pub fn check_engine_gpus(
    wanted: &[u32],
    budget_mib: u64,
    gpus: &[Gpu],
    processes: &[GpuProcess],
    own_pids: &[u32],
) -> Result<(), GpuCheckError> {
    for &index in wanted {
        let Some(gpu) = gpus.iter().find(|g| g.index == index) else {
            return Err(GpuCheckError::Missing {
                index,
                available: gpus.iter().map(|g| g.index).collect(),
            });
        };
        let foreign: Vec<&GpuProcess> = processes
            .iter()
            .filter(|p| p.gpu_uuid == gpu.uuid && !own_pids.contains(&p.pid))
            .collect();
        let listed: u64 = foreign.iter().map(|p| p.used_memory_mib).sum();
        // A containerised process may be missing from the process list, so
        // the card's own "used" figure bounds what is foreign from below.
        let own: u64 = processes
            .iter()
            .filter(|p| p.gpu_uuid == gpu.uuid && own_pids.contains(&p.pid))
            .map(|p| p.used_memory_mib)
            .sum();
        let foreign_mib = listed.max(gpu.memory_used_mib.saturating_sub(own));
        if foreign_mib > budget_mib {
            let mut holders: Vec<String> = foreign
                .iter()
                .map(|p| format!("pid {} {} ({} MiB)", p.pid, p.name, p.used_memory_mib))
                .collect();
            if listed < foreign_mib {
                holders.push(format!(
                    "{} MiB not attributed to a visible process",
                    foreign_mib - listed
                ));
            }
            return Err(GpuCheckError::OverBudget {
                index,
                foreign_mib,
                budget_mib,
                holders: holders.join(", "),
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Recorded on gpu-server-002, 2026-11-27, in the format the queries ask for.
    const GPUS: &str = "0, GPU-aaaa, NVIDIA GeForce RTX 3090, 21285, 24576, 0\n1, GPU-bbbb, NVIDIA GeForce RTX 3090, 7628, 24576, 3\n";
    const APPS: &str = "GPU-aaaa, 4242, python, 21200\nGPU-bbbb, 777, /usr/bin/speaches, 3800\n";

    #[test]
    fn the_inventory_parses() {
        let gpus = parse_gpus(GPUS, "t").unwrap();
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[1].memory_used_mib, 7628);
        let apps = parse_processes(APPS, "t").unwrap();
        assert_eq!(apps[0].pid, 4242);
        assert_eq!(
            parse_processes("No running processes found\n", "t").unwrap(),
            vec![]
        );
        assert_eq!(
            parse_gpus("0, GPU-x, n, [N/A], 100, [Not Supported]\n", "t").unwrap()[0]
                .memory_used_mib,
            0
        );
    }

    #[test]
    fn an_engine_confined_to_gpu_0_ignores_gpu_1() {
        let gpus = parse_gpus(GPUS, "t").unwrap();
        let apps = parse_processes(APPS, "t").unwrap();
        // GPU 1 is busy with speech, but an engine on GPU 0 whose own old
        // instance (pid 4242) holds GPU 0 may start.
        check_engine_gpus(&[0], 2048, &gpus[..1], &apps[..1], &[4242]).unwrap();
    }

    #[test]
    fn a_foreign_holder_on_its_own_card_blocks_the_start_and_is_named() {
        let gpus = parse_gpus(GPUS, "t").unwrap();
        let apps = parse_processes(APPS, "t").unwrap();
        let err = check_engine_gpus(&[0], 2048, &gpus, &apps, &[]).unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("GPU 0") && text.contains("pid 4242 python (21200 MiB)"),
            "{text}"
        );
    }

    #[test]
    fn memory_no_visible_process_explains_still_counts() {
        let gpus = parse_gpus("0, GPU-aaaa, n, 9000, 24576, 0\n", "t").unwrap();
        let err = check_engine_gpus(&[0], 2048, &gpus, &[], &[]).unwrap_err();
        assert!(err.to_string().contains("9000 MiB not attributed"), "{err}");
    }

    #[test]
    fn a_missing_card_is_refused() {
        let gpus = parse_gpus(GPUS, "t").unwrap();
        assert!(matches!(
            check_engine_gpus(&[3], 2048, &gpus, &[], &[]),
            Err(GpuCheckError::Missing { index: 3, .. })
        ));
    }
}
