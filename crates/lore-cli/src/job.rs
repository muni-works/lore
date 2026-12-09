//! Job system for persistent background execution.
//!
//! Long-running commands (collect, embed, synth) daemonize into the background
//! so they survive terminal disconnects. Status is written to data/jobs/.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

const JOBS_DIR: &str = "data/jobs";

// ──────────────────────────────────────────────────────────────────────
// Types
// ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    pub command: String,
    pub status: JobStatus,
    pub pid: u32,
    pub started_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub progress: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Running,
    Completed,
    Failed,
}

// ──────────────────────────────────────────────────────────────────────
// Job progress handle (used by the daemonized process)
// ──────────────────────────────────────────────────────────────────────

pub struct JobHandle {
    job_path: PathBuf,
    pub job: Job,
}

impl JobHandle {
    /// Update progress. Writes atomically (tmp + rename).
    pub fn update_progress(&mut self, progress: serde_json::Value) {
        self.job.progress = progress;
        self.job.updated_at = Utc::now();
        let _ = write_job_atomic(&self.job_path, &self.job);
    }

    /// Mark job as completed.
    pub fn complete(&mut self, progress: serde_json::Value) {
        self.job.status = JobStatus::Completed;
        self.job.progress = progress;
        self.job.updated_at = Utc::now();
        let _ = write_job_atomic(&self.job_path, &self.job);
    }

    /// Mark job as failed.
    pub fn fail(&mut self, error: &str) {
        self.job.status = JobStatus::Failed;
        self.job.progress = serde_json::json!({ "error": error });
        self.job.updated_at = Utc::now();
        let _ = write_job_atomic(&self.job_path, &self.job);
    }
}

// ──────────────────────────────────────────────────────────────────────
// Daemonize
// ──────────────────────────────────────────────────────────────────────

/// Fork into the background and run `work`. The parent prints the job ID and exits.
///
/// Returns `Ok(None)` in the parent (meaning: exit now).
/// Returns `Ok(Some(handle))` in the child (meaning: do the work, then call handle.complete()).
///
/// If `--foreground` was passed, returns `Ok(Some(handle))` without forking.
pub fn daemonize(command_name: &str, foreground: bool) -> Result<Option<JobHandle>> {
    let now = Utc::now();
    let id = format!("{}-{}", command_name, now.format("%Y%m%d-%H%M%S"));

    fs::create_dir_all(JOBS_DIR).context("failed to create jobs directory")?;

    let job_path = PathBuf::from(JOBS_DIR).join(format!("{id}.json"));
    let log_path = PathBuf::from(JOBS_DIR).join(format!("{id}.log"));

    if foreground {
        let job = Job {
            id: id.clone(),
            command: command_name.to_string(),
            status: JobStatus::Running,
            pid: std::process::id(),
            started_at: now,
            updated_at: now,
            progress: serde_json::Value::Null,
        };
        write_job_atomic(&job_path, &job)?;

        eprintln!("job {id} (foreground, log: {})", log_path.display());

        return Ok(Some(JobHandle { job_path, job }));
    }

    // Double-fork to detach from terminal.
    match unsafe { nix::unistd::fork() }.context("fork failed")? {
        nix::unistd::ForkResult::Parent { child } => {
            // Parent: print job info and return None (caller should exit).
            eprintln!(
                "job {id} started (pid {child}, log: {})",
                log_path.display()
            );
            return Ok(None);
        }
        nix::unistd::ForkResult::Child => {
            // Child: become session leader.
            nix::unistd::setsid().context("setsid failed")?;

            // Redirect stdout/stderr to log file.
            let log_file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .context("failed to open log file")?;

            let log_fd = std::os::unix::io::AsRawFd::as_raw_fd(&log_file);
            // Redirect stderr and stdout to log file.
            nix::unistd::dup2(log_fd, 1).ok(); // stdout
            nix::unistd::dup2(log_fd, 2).ok(); // stderr
            // Close stdin.
            nix::unistd::close(0).ok();

            let job = Job {
                id: id.clone(),
                command: command_name.to_string(),
                status: JobStatus::Running,
                pid: std::process::id(),
                started_at: now,
                updated_at: now,
                progress: serde_json::Value::Null,
            };
            write_job_atomic(&job_path, &job)?;

            Ok(Some(JobHandle { job_path, job }))
        }
    }
}

// ──────────────────────────────────────────────────────────────────────
// List / query jobs
// ──────────────────────────────────────────────────────────────────────

/// List all known jobs, sorted by start time descending.
pub fn list_jobs() -> Result<Vec<Job>> {
    let dir = Path::new(JOBS_DIR);
    if !dir.exists() {
        return Ok(vec![]);
    }

    let mut jobs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "json") {
            if let Ok(contents) = fs::read_to_string(&path) {
                if let Ok(mut job) = serde_json::from_str::<Job>(&contents) {
                    // Check if running job is actually alive.
                    if job.status == JobStatus::Running && !is_pid_alive(job.pid) {
                        job.status = JobStatus::Failed;
                        job.progress = serde_json::json!({ "error": "process disappeared" });
                        let _ = write_job_atomic(&path, &job);
                    }
                    jobs.push(job);
                }
            }
        }
    }

    jobs.sort_by(|a, b| b.started_at.cmp(&a.started_at));
    Ok(jobs)
}

/// Read the log file for a job.
pub fn job_log(id: &str, tail: usize) -> Result<String> {
    let log_path = PathBuf::from(JOBS_DIR).join(format!("{id}.log"));
    let contents =
        fs::read_to_string(&log_path).with_context(|| format!("no log file for job {id}"))?;

    if tail == 0 {
        return Ok(contents);
    }

    let lines: Vec<&str> = contents.lines().collect();
    let start = lines.len().saturating_sub(tail);
    Ok(lines[start..].join("\n"))
}

/// Cancel a running job by sending SIGTERM.
pub fn cancel_job(id: &str) -> Result<()> {
    let job_path = PathBuf::from(JOBS_DIR).join(format!("{id}.json"));
    let contents =
        fs::read_to_string(&job_path).with_context(|| format!("no job file for {id}"))?;
    let job: Job = serde_json::from_str(&contents)?;

    if job.status != JobStatus::Running {
        anyhow::bail!("job {id} is not running (status: {:?})", job.status);
    }

    if !is_pid_alive(job.pid) {
        anyhow::bail!("job {id} process (pid {}) is already dead", job.pid);
    }

    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(job.pid as i32),
        nix::sys::signal::Signal::SIGTERM,
    )
    .with_context(|| format!("failed to send SIGTERM to pid {}", job.pid))?;

    println!("sent SIGTERM to job {id} (pid {})", job.pid);
    Ok(())
}

// ──────────────────────────────────────────────────────────────────────
// Helpers
// ──────────────────────────────────────────────────────────────────────

fn write_job_atomic(path: &Path, job: &Job) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    let json = serde_json::to_string_pretty(job)?;
    let mut f = fs::File::create(&tmp)?;
    f.write_all(json.as_bytes())?;
    f.flush()?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn is_pid_alive(pid: u32) -> bool {
    nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid as i32),
        None, // signal 0 = check if process exists
    )
    .is_ok()
}

/// Format a duration for human display.
pub fn format_age(dt: DateTime<Utc>) -> String {
    let secs = (Utc::now() - dt).num_seconds();
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        format!("{h}h{m}m ago")
    } else {
        format!("{}d ago", secs / 86400)
    }
}
