//! Admin API: model load/unload/list and host info.
//!
//! Used by the inferenced-operator (or any client with admin scope) to
//! drive runtime model management remotely. See
//! `docs/api.md#admin-api` in the repo for the protocol details.

use std::process::Command as StdCommand;
use std::time::SystemTime;

use anyhow::{Context, Result};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get},
};
use serde::{Deserialize, Serialize};
use tracing::error;

use crate::AppState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoadRequest {
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModelEntry {
    pub id: String,
    pub backend_port: u16,
}

#[derive(Debug, Clone, Serialize)]
pub struct HostInfo {
    /// Hostname of the macOS machine.
    pub hostname: String,
    /// Total physical memory, bytes (`hw.memsize`).
    pub memory_total_bytes: u64,
    /// Free physical memory, bytes (best-effort, from `hw.memsize - active`).
    pub memory_free_bytes: u64,
    /// CPU brand string (e.g. "Apple M4").
    pub cpu_brand: String,
    /// Number of physical CPU cores.
    pub cpu_cores: u32,
    /// Currently loaded model id; empty when unloaded.
    pub current_model: String,
    /// `inferenced` version (compile-time).
    pub version: &'static str,
    /// Unix epoch, seconds, when this response was produced.
    pub timestamp: u64,
}

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/admin/info", get(info_handler))
        .route("/admin/models", get(list_models).post(load_model))
        .route("/admin/models/{id}", delete(delete_model))
        .with_state(state)
}

async fn info_handler(State(state): State<AppState>) -> impl IntoResponse {
    match collect_info(&state).await {
        Ok(info) => (StatusCode::OK, Json(info)).into_response(),
        Err(e) => {
            error!(error = %e, "failed to collect host info");
            (StatusCode::INTERNAL_SERVER_ERROR, format!("error: {e}\n")).into_response()
        }
    }
}

async fn list_models(State(state): State<AppState>) -> impl IntoResponse {
    let current = state.supervisor.current_model().await;
    let entries: Vec<ModelEntry> = if current.is_empty() {
        Vec::new()
    } else {
        vec![ModelEntry {
            id: current,
            backend_port: state.supervisor.backend_port(),
        }]
    };
    (StatusCode::OK, Json(entries))
}

async fn load_model(
    State(state): State<AppState>,
    Json(req): Json<LoadRequest>,
) -> impl IntoResponse {
    if req.id.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "id is required\n").into_response();
    }
    match state.supervisor.swap_model(req.id.clone()).await {
        Ok(()) => (
            StatusCode::OK,
            Json(ModelEntry {
                id: req.id,
                backend_port: state.supervisor.backend_port(),
            }),
        )
            .into_response(),
        Err(e) => {
            error!(error = %e, "swap failed");
            (StatusCode::INTERNAL_SERVER_ERROR, format!("swap failed: {e}\n")).into_response()
        }
    }
}

async fn delete_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let current = state.supervisor.current_model().await;
    if current.is_empty() {
        return (StatusCode::NOT_FOUND, "no model loaded\n").into_response();
    }
    if current != id {
        return (
            StatusCode::NOT_FOUND,
            format!("loaded model is {current:?}, not {id:?}\n"),
        )
            .into_response();
    }
    match state.supervisor.unload_model().await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => {
            error!(error = %e, "unload failed");
            (StatusCode::INTERNAL_SERVER_ERROR, format!("unload failed: {e}\n")).into_response()
        }
    }
}

async fn collect_info(state: &AppState) -> Result<HostInfo> {
    let memory_total_bytes = sysctl_u64("hw.memsize")?;
    let memory_free_bytes = vm_free_bytes().unwrap_or(0);
    let cpu_brand = sysctl_string("machdep.cpu.brand_string").unwrap_or_else(|_| "unknown".into());
    let cpu_cores = sysctl_u64("hw.physicalcpu").unwrap_or(0) as u32;
    let hostname = sysctl_string("kern.hostname").unwrap_or_else(|_| "unknown".into());
    let current_model = state.supervisor.current_model().await;

    Ok(HostInfo {
        hostname,
        memory_total_bytes,
        memory_free_bytes,
        cpu_brand,
        cpu_cores,
        current_model,
        version: env!("CARGO_PKG_VERSION"),
        timestamp: SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    })
}

fn sysctl_string(key: &str) -> Result<String> {
    let out = StdCommand::new("sysctl")
        .args(["-n", key])
        .output()
        .with_context(|| format!("running sysctl -n {key}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn sysctl_u64(key: &str) -> Result<u64> {
    let s = sysctl_string(key)?;
    Ok(s.parse()?)
}

/// Best-effort free memory in bytes by parsing `vm_stat` page counts.
fn vm_free_bytes() -> Result<u64> {
    let out = StdCommand::new("vm_stat").output()?;
    let txt = String::from_utf8_lossy(&out.stdout);
    let mut page_size: u64 = 16384;
    let mut free_pages: u64 = 0;
    let mut speculative_pages: u64 = 0;
    let mut inactive_pages: u64 = 0;
    for line in txt.lines() {
        if let Some(rest) = line.strip_prefix("Mach Virtual Memory Statistics: (page size of ") {
            if let Some(num) = rest.split(' ').next().and_then(|n| n.parse::<u64>().ok()) {
                page_size = num;
            }
        } else if let Some((k, v)) = line.split_once(':') {
            let k = k.trim();
            let v = v.trim().trim_end_matches('.');
            if let Ok(n) = v.parse::<u64>() {
                match k {
                    "Pages free" => free_pages = n,
                    "Pages speculative" => speculative_pages = n,
                    "Pages inactive" => inactive_pages = n,
                    _ => {}
                }
            }
        }
    }
    Ok((free_pages + speculative_pages + inactive_pages) * page_size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_free_runs_or_skips() {
        // Smoke test only — vm_stat may not exist in all build environments.
        let _ = vm_free_bytes();
    }
}
