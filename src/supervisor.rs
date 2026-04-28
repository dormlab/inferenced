//! Supervisor for the `mlx_lm.server` Python subprocess.
//!
//! Owns the lifecycle of *one* `mlx_lm.server` child at a time. The child
//! is bound to a loopback port and serves the currently-loaded model. On
//! `swap_model`, the running child is killed and a new one spawned with
//! the new HuggingFace model id. The watchdog respawns the child if it
//! exits unexpectedly, with capped exponential backoff.
//!
//! v0.1 supports a single model at a time. v0.2 will move to a process
//! pool with one child per model; until then `swap_model` is the
//! mechanism the operator uses to change which model is being served.

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, RwLock};
use tracing::{debug, error, info, warn};

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

struct Inner {
    program: String,
    port: u16,
    /// Currently active model id (HuggingFace). Empty string when nothing is loaded.
    model: RwLock<String>,
    /// The supervised child handle. None while between models or at shutdown.
    child: Mutex<Option<Child>>,
    /// Whether the daemon is shutting down; the watchdog stops respawning.
    shutdown: RwLock<bool>,
}

impl Supervisor {
    pub fn new(program: String, model: String, port: u16) -> Self {
        Self {
            inner: Arc::new(Inner {
                program,
                port,
                model: RwLock::new(model),
                child: Mutex::new(None),
                shutdown: RwLock::new(false),
            }),
        }
    }

    /// Start the watchdog and spawn the initial child.
    pub async fn spawn(&self) -> Result<()> {
        let initial_model = self.inner.model.read().await.clone();
        let child = launch(&self.inner.program, &initial_model, self.inner.port).await?;
        *self.inner.child.lock().await = Some(child);
        spawn_watchdog(self.inner.clone());
        Ok(())
    }

    /// The model id currently loaded into `mlx_lm.server`. Empty if unloaded.
    pub async fn current_model(&self) -> String {
        self.inner.model.read().await.clone()
    }

    /// The loopback port the supervised child is bound to.
    pub fn backend_port(&self) -> u16 {
        self.inner.port
    }

    /// Replace the currently-running model. Kills the existing child,
    /// spawns a new one with `new_model`. The watchdog will then resume
    /// guarding the new child.
    ///
    /// Returns once the new child process is spawned (the model itself
    /// loads lazily on first inference request, just as with the initial
    /// `--model`).
    pub async fn swap_model(&self, new_model: String) -> Result<()> {
        info!(new_model = %new_model, "swapping model");
        // Update the recorded model first so the watchdog uses it on respawn.
        *self.inner.model.write().await = new_model.clone();

        // Kill the currently-running child (if any).
        if let Some(mut child) = self.inner.child.lock().await.take() {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                unsafe {
                    kill(pid as i32, 15); // SIGTERM
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => {
                    let _ = child.kill().await;
                }
                _ = child.wait() => {}
            }
        }

        // Launch the new one.
        let child = launch(&self.inner.program, &new_model, self.inner.port).await?;
        *self.inner.child.lock().await = Some(child);
        Ok(())
    }

    /// Stop the current model without spawning a replacement. The
    /// supervisor remains active and `swap_model` can re-load.
    pub async fn unload_model(&self) -> Result<()> {
        info!("unloading model");
        *self.inner.model.write().await = String::new();
        if let Some(mut child) = self.inner.child.lock().await.take() {
            #[cfg(unix)]
            if let Some(pid) = child.id() {
                unsafe {
                    kill(pid as i32, 15);
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(5)) => { let _ = child.kill().await; }
                _ = child.wait() => {}
            }
        }
        Ok(())
    }

    /// Final shutdown — used during process exit. Disables the watchdog
    /// and kills the child.
    pub async fn shutdown(self) {
        info!("shutting down supervisor");
        *self.inner.shutdown.write().await = true;
        let _ = self.unload_model().await;
    }
}

fn spawn_watchdog(inner: Arc<Inner>) {
    tokio::spawn(async move {
        let mut backoff_ms: u64 = 1_000;
        loop {
            // Wait for the active child (if any) to exit.
            let exit_status = {
                let mut guard = inner.child.lock().await;
                if let Some(child) = guard.as_mut() {
                    let id = child.id();
                    drop(guard); // release lock while waiting
                    let mut g = inner.child.lock().await;
                    if let Some(c) = g.as_mut() {
                        match c.wait().await {
                            Ok(s) => {
                                debug!(pid = ?id, ?s, "child exited");
                                Some(s)
                            }
                            Err(e) => {
                                error!(error = %e, "wait failed");
                                None
                            }
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            // If we're shutting down or someone explicitly unloaded, stop.
            if *inner.shutdown.read().await {
                return;
            }
            let model = inner.model.read().await.clone();
            if model.is_empty() {
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }

            if exit_status.is_some() {
                warn!(?exit_status, "mlx_lm.server exited unexpectedly; restarting");
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                backoff_ms = (backoff_ms * 2).min(30_000);
            }

            match launch(&inner.program, &model, inner.port).await {
                Ok(child) => {
                    info!("mlx_lm.server respawned");
                    *inner.child.lock().await = Some(child);
                    backoff_ms = 1_000;
                }
                Err(e) => {
                    error!(error = %e, "respawn failed; will retry");
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    });
}

async fn launch(program: &str, model: &str, port: u16) -> Result<Child> {
    info!(%program, %model, port, "spawning mlx_lm.server");
    let mut cmd = Command::new(program);
    cmd.arg("--model")
        .arg(model)
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawning {program} for model {model}"))?;
    if let Some(out) = child.stdout.take() {
        tokio::spawn(pipe_lines(out, false));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(pipe_lines(err, true));
    }
    Ok(child)
}

async fn pipe_lines<R: tokio::io::AsyncRead + Unpin + Send + 'static>(r: R, is_err: bool) {
    let mut lines = BufReader::new(r).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if is_err {
            warn!(target: "mlx_lm.server", "{line}");
        } else {
            debug!(target: "mlx_lm.server", "{line}");
        }
    }
}

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
}
