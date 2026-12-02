//! Process runner & live log ring buffer for Sandbox Studio projects.

use std::{
    collections::{HashMap, VecDeque},
    net::TcpListener,
    path::Path,
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

use serde::Serialize;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpStream,
    process::{Child, Command},
    sync::Mutex as AsyncMutex,
};

use super::{DetectedProject, SandboxProject};
use crate::{
    config::Config,
    db::now_ms,
    error::{AppError, AppResult},
};

const MAX_LOG_LINES: usize = 300;

/// How often a project's new output is announced at most.
const OUTPUT_EVERY: Duration = Duration::from_millis(300);

/// What a running project reports while it runs.
#[derive(Debug, Clone, Copy)]
pub enum Happened {
    /// New lines in its log.
    Output,
    /// The process ended by itself.
    Exited,
}

/// Where a running project reports to (see [`super::notifier`]).
pub type Notify = Arc<dyn Fn(Happened) + Send + Sync>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub running: bool,
    pub state: String,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub started_at: Option<i64>,
    pub last_error: Option<String>,
    pub detected_kind: String,
}

struct RunningProc {
    child: AsyncMutex<Child>,
    pid: Option<u32>,
    port: u16,
    started_at: i64,
    logs: Arc<Mutex<VecDeque<String>>>,
    last_error: Arc<Mutex<Option<String>>>,
    exited: Arc<AtomicBool>,
}

/// Manages live preview/server processes for Sandbox Studio projects.
#[derive(Clone, Default)]
pub struct StudioManager {
    procs: Arc<Mutex<HashMap<String, Arc<RunningProc>>>>,
}

impl StudioManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self, project_id: &str, detected_kind: &str) -> RuntimeStatus {
        let map = self.procs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = map.get(project_id) {
            let running = !p.exited.load(Ordering::Relaxed);
            let err = p.last_error.lock().ok().and_then(|g| g.clone());
            return RuntimeStatus {
                running,
                state: if running {
                    "running".into()
                } else {
                    "stopped".into()
                },
                pid: if running { p.pid } else { None },
                port: if running { Some(p.port) } else { None },
                started_at: Some(p.started_at),
                last_error: err,
                detected_kind: detected_kind.into(),
            };
        }
        RuntimeStatus {
            running: false,
            state: "stopped".into(),
            pid: None,
            port: None,
            started_at: None,
            last_error: None,
            detected_kind: detected_kind.into(),
        }
    }

    pub fn logs(&self, project_id: &str) -> Vec<String> {
        let map = self.procs.lock().unwrap_or_else(|e| e.into_inner());
        let Some(p) = map.get(project_id) else {
            return Vec::new();
        };
        p.logs
            .lock()
            .map(|q| q.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn active_port(&self, project_id: &str) -> Option<u16> {
        let map = self.procs.lock().unwrap_or_else(|e| e.into_inner());
        let p = map.get(project_id)?;
        if p.exited.load(Ordering::Relaxed) {
            return None;
        }
        Some(p.port)
    }

    pub async fn stop(&self, project_id: &str) {
        let proc = {
            let mut map = self.procs.lock().unwrap_or_else(|e| e.into_inner());
            map.remove(project_id)
        };
        if let Some(p) = proc {
            p.exited.store(true, Ordering::Relaxed);
            let mut child = p.child.lock().await;
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }

    pub async fn start(
        &self,
        config: &Config,
        project: &SandboxProject,
        dir: &Path,
        detected: &DetectedProject,
        notify: Notify,
    ) -> AppResult<u16> {
        self.stop(&project.id).await;

        let effective_mode = if project.mode == "auto" {
            detected.mode.as_str()
        } else {
            project.mode.as_str()
        };

        if effective_mode == "static" && project.command.trim().is_empty() {
            return Ok(0);
        }

        let port = match project.port {
            Some(p) if p >= 1024 => p,
            _ => pick_free_port()?,
        };

        let raw_cmd = if !project.command.trim().is_empty() {
            project.command.trim().to_string()
        } else if !detected.command.is_empty() {
            detected.command.clone()
        } else {
            return Err(AppError::bad_request(
                "no start command detected; set a start command or switch mode to static",
            ));
        };

        let cmd_str = raw_cmd.replace("$PORT", &port.to_string());
        let path_env = build_runtime_path(config);

        let mut command = Command::new("/bin/sh");
        command
            .arg("-lc")
            .arg(&cmd_str)
            .current_dir(dir)
            .env("PORT", port.to_string())
            .env("HOST", "127.0.0.1")
            .env("RAST_SANDBOX_SLUG", &project.slug)
            .env("RAST_SANDBOX_BASE", format!("/app/{}", project.slug))
            .env("PATH", path_env)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = command
            .spawn()
            .map_err(|e| AppError::bad_request(format!("failed to start sandbox process: {e}")))?;

        let pid = child.id();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)));
        push_log(
            &logs,
            format!("$ {cmd_str}  (PORT={port}, cwd={})", dir.display()),
        );
        let last_error = Arc::new(Mutex::new(None));
        let exited = Arc::new(AtomicBool::new(false));

        // New output is announced at most every OUTPUT_EVERY: readers poke
        // a one-slot channel (a full slot already covers them), and this
        // task announces, waits, and takes the next poke. It ends when both
        // readers have ended.
        let (poke, mut poked) = tokio::sync::mpsc::channel::<()>(1);
        {
            let notify = notify.clone();
            tokio::spawn(async move {
                while poked.recv().await.is_some() {
                    notify(Happened::Output);
                    tokio::time::sleep(OUTPUT_EVERY).await;
                }
            });
        }
        if let Some(out) = stdout {
            let logs_c = logs.clone();
            let poke = poke.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    push_log(&logs_c, line);
                    let _ = poke.try_send(());
                }
            });
        }
        if let Some(err) = stderr {
            let logs_c = logs.clone();
            let err_c = last_error.clone();
            let poke = poke.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if !line.trim().is_empty() {
                        if let Ok(mut g) = err_c.lock() {
                            *g = Some(line.clone());
                        }
                    }
                    push_log(&logs_c, format!("[stderr] {line}"));
                    let _ = poke.try_send(());
                }
            });
        }
        drop(poke);

        let proc = Arc::new(RunningProc {
            child: AsyncMutex::new(child),
            pid,
            port,
            started_at: now_ms(),
            logs: logs.clone(),
            last_error: last_error.clone(),
            exited: exited.clone(),
        });
        {
            let mut map = self.procs.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(project.id.clone(), proc.clone());
        }

        let proc_watch = proc.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(400)).await;
                let done = {
                    let mut c = proc_watch.child.lock().await;
                    match c.try_wait() {
                        Ok(Some(status)) => {
                            push_log(
                                &proc_watch.logs,
                                format!("[sandbox] process exited ({status})"),
                            );
                            if !status.success() {
                                if let Ok(mut g) = proc_watch.last_error.lock() {
                                    if g.is_none() {
                                        *g = Some(format!("exited with {status}"));
                                    }
                                }
                            }
                            true
                        }
                        Ok(None) => false,
                        Err(_) => true,
                    }
                };
                if done {
                    proc_watch.exited.store(true, Ordering::Relaxed);
                    notify(Happened::Exited);
                    break;
                }
            }
        });

        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while tokio::time::Instant::now() < deadline {
            if exited.load(Ordering::Relaxed) {
                break;
            }
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }

        Ok(port)
    }
}

fn push_log(buf: &Arc<Mutex<VecDeque<String>>>, line: String) {
    if let Ok(mut q) = buf.lock() {
        if q.len() >= MAX_LOG_LINES {
            q.pop_front();
        }
        q.push_back(line);
    }
}

fn pick_free_port() -> AppResult<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .map_err(|e| AppError::internal(format!("could not allocate loopback port: {e}")))?;
    Ok(listener
        .local_addr()
        .map_err(|e| AppError::internal(format!("local_addr failed: {e}")))?
        .port())
}

/// App Center's official defaults first, then the system's commands, then
/// imported (third-party) packages' commands, which never replace one of the
/// system's (see `packages::shell::script`).
fn build_runtime_path(config: &Config) -> String {
    let layout = crate::packages::install::Layout::new(config.packages_dir());
    let sys = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    format!(
        "{}:{sys}:{}",
        layout.bin_dir().display(),
        layout.imported_bin_dir().display()
    )
}
