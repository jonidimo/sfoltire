//! Live activity & job telemetry shared across the proxy, indexer, and embedder.
//!
//! Combines in-process tracking (active `/v1/chat/completions` streams and
//! batch-by-batch indexing / ingestion / 1024d re-embedding jobs) with an RAII
//! request guard so aborted SSE streams never leak stale "active" badges.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use chrono::{DateTime, Utc};
use serde::Serialize;

const MAX_RECENT_JOBS: usize = 32;

#[derive(Debug, Clone, Serialize)]
pub struct ActiveRequestView {
    pub id: u64,
    pub project: String,
    pub model: String,
    pub session_id: String,
    pub stream: bool,
    pub phase: String,
    pub received_tokens: u64,
    pub started_at: DateTime<Utc>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
struct ActiveRequestEntry {
    id: u64,
    project: String,
    model: String,
    session_id: String,
    stream: bool,
    phase: String,
    received_tokens: u64,
    started_at: DateTime<Utc>,
    instant: Instant,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobView {
    pub id: u64,
    pub project: String,
    pub kind: String,
    pub phase: String,
    pub status: String,
    pub done: usize,
    pub total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    pub started_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
struct JobEntry {
    view: JobView,
    instant: Instant,
}

#[derive(Default)]
struct ActivityInner {
    next_id: AtomicU64,
    total_proxy_requests: AtomicU64,
    total_rescues: AtomicU64,
    total_searches: AtomicU64,
    total_mcp_calls: AtomicU64,
    requests: Mutex<Vec<ActiveRequestEntry>>,
    jobs: Mutex<VecDeque<JobEntry>>,
}

#[derive(Clone, Default)]
pub struct ActivityRegistry {
    inner: Arc<ActivityInner>,
}

pub struct RequestGuard {
    registry: ActivityRegistry,
    id: u64,
}

impl RequestGuard {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn set_phase(&self, phase: impl Into<String>) {
        self.registry.set_request_phase(self.id, phase.into());
    }

    pub fn update_stream(&self, phase: &str, received_tokens: u64) {
        self.registry
            .update_request_stream(self.id, phase, received_tokens);
    }
}

impl Drop for RequestGuard {
    fn drop(&mut self) {
        if let Ok(mut list) = self.registry.inner.requests.lock() {
            list.retain(|r| r.id != self.id);
        }
    }
}

/// RAII guard for a tracked job so cancelled or panicked futures never leave a
/// job stuck in `"running"`.
pub struct JobGuard {
    registry: ActivityRegistry,
    id: u64,
    finished: bool,
}

impl JobGuard {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn finish(mut self, ok: bool, done: usize, message: Option<String>) {
        self.registry.finish_job(self.id, ok, done, message);
        self.finished = true;
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.registry
                .finish_job(self.id, false, 0, Some("cancelled".to_string()));
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct InProcessActivitySnapshot {
    pub total_proxy_requests: u64,
    pub total_rescues: u64,
    pub total_searches: u64,
    pub total_mcp_calls: u64,
    pub active_requests: Vec<ActiveRequestView>,
    pub active_jobs: Vec<JobView>,
    pub recent_jobs: Vec<JobView>,
}

impl ActivityRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_request(
        &self,
        project: impl Into<String>,
        model: impl Into<String>,
        session_id: impl Into<String>,
        stream: bool,
    ) -> RequestGuard {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.inner
            .total_proxy_requests
            .fetch_add(1, Ordering::Relaxed);
        let entry = ActiveRequestEntry {
            id,
            project: project.into(),
            model: model.into(),
            session_id: session_id.into(),
            stream,
            phase: "prefill".to_string(),
            received_tokens: 0,
            started_at: Utc::now(),
            instant: Instant::now(),
        };
        if let Ok(mut list) = self.inner.requests.lock() {
            list.push(entry);
        }
        RequestGuard {
            registry: self.clone(),
            id,
        }
    }

    pub fn set_request_phase(&self, id: u64, phase: String) {
        if let Ok(mut list) = self.inner.requests.lock() {
            if let Some(item) = list.iter_mut().find(|r| r.id == id) {
                item.phase = phase;
            }
        }
    }

    pub fn update_request_stream(&self, id: u64, phase: &str, received_tokens: u64) {
        if let Ok(mut list) = self.inner.requests.lock() {
            if let Some(item) = list.iter_mut().find(|r| r.id == id) {
                if !phase.is_empty() && item.phase != "loop_break" && item.phase != "length_rescue"
                {
                    item.phase = phase.to_string();
                }
                item.received_tokens = received_tokens;
            }
        }
    }

    pub fn record_rescue(&self) {
        self.inner.total_rescues.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_search(&self) {
        self.inner.total_searches.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_mcp_call(&self) {
        self.inner.total_mcp_calls.fetch_add(1, Ordering::Relaxed);
    }

    pub fn begin_job(
        &self,
        project: impl Into<String>,
        kind: impl Into<String>,
        phase: impl Into<String>,
        total: usize,
    ) -> JobGuard {
        let id = self.start_job(project, kind, phase, total);
        JobGuard {
            registry: self.clone(),
            id,
            finished: false,
        }
    }

    pub fn start_job(
        &self,
        project: impl Into<String>,
        kind: impl Into<String>,
        phase: impl Into<String>,
        total: usize,
    ) -> u64 {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let entry = JobEntry {
            view: JobView {
                id,
                project: project.into(),
                kind: kind.into(),
                phase: phase.into(),
                status: "running".to_string(),
                done: 0,
                total,
                message: None,
                started_at: Utc::now(),
                finished_at: None,
                elapsed_ms: 0,
            },
            instant: Instant::now(),
        };
        if let Ok(mut jobs) = self.inner.jobs.lock() {
            jobs.push_front(entry);
            while jobs.len() > MAX_RECENT_JOBS {
                if let Some(pos) = jobs.iter().rposition(|j| j.view.status != "running") {
                    jobs.remove(pos);
                } else {
                    jobs.pop_back();
                }
            }
        }
        id
    }

    pub fn update_job(&self, id: u64, done: usize, total: usize, phase: Option<&str>) {
        if let Ok(mut jobs) = self.inner.jobs.lock() {
            if let Some(job) = jobs.iter_mut().find(|j| j.view.id == id) {
                job.view.done = done;
                if total > 0 {
                    job.view.total = total;
                }
                if let Some(p) = phase {
                    job.view.phase = p.to_string();
                }
                job.view.elapsed_ms = job.instant.elapsed().as_millis() as u64;
            }
        }
    }

    pub fn finish_job(&self, id: u64, ok: bool, done: usize, message: Option<String>) {
        if let Ok(mut jobs) = self.inner.jobs.lock() {
            if let Some(job) = jobs.iter_mut().find(|j| j.view.id == id) {
                job.view.done = done;
                if job.view.total < done {
                    job.view.total = done;
                }
                job.view.status = if ok {
                    "completed".to_string()
                } else {
                    "failed".to_string()
                };
                job.view.phase = job.view.status.clone();
                job.view.message = message;
                job.view.finished_at = Some(Utc::now());
                job.view.elapsed_ms = job.instant.elapsed().as_millis() as u64;
            }
        }
    }

    /// Number of in-flight proxy requests (used to defer same-host embedding
    /// batches while the LLM is generating).
    pub fn active_request_count(&self) -> usize {
        self.inner
            .requests
            .lock()
            .map(|list| list.len())
            .unwrap_or(0)
    }

    /// True when at least one background job with `kind` is currently `"running"`.
    pub fn has_active_job_kind(&self, kind: &str) -> bool {
        self.inner
            .jobs
            .lock()
            .map(|jobs| {
                jobs.iter()
                    .any(|j| j.view.status == "running" && j.view.kind == kind)
            })
            .unwrap_or(false)
    }

    pub fn snapshot(&self) -> InProcessActivitySnapshot {
        let active_requests = self
            .inner
            .requests
            .lock()
            .map(|list| {
                list.iter()
                    .map(|r| ActiveRequestView {
                        id: r.id,
                        project: r.project.clone(),
                        model: r.model.clone(),
                        session_id: r.session_id.clone(),
                        stream: r.stream,
                        phase: r.phase.clone(),
                        received_tokens: r.received_tokens,
                        started_at: r.started_at,
                        elapsed_ms: r.instant.elapsed().as_millis() as u64,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        let (active_jobs, recent_jobs) = self
            .inner
            .jobs
            .lock()
            .map(|jobs| {
                let mut active = Vec::new();
                let mut recent = Vec::new();
                for j in jobs.iter() {
                    let mut v = j.view.clone();
                    if v.status == "running" {
                        v.elapsed_ms = j.instant.elapsed().as_millis() as u64;
                        active.push(v);
                    } else if recent.len() < 12 {
                        recent.push(v);
                    }
                }
                (active, recent)
            })
            .unwrap_or_default();

        InProcessActivitySnapshot {
            total_proxy_requests: self.inner.total_proxy_requests.load(Ordering::Relaxed),
            total_rescues: self.inner.total_rescues.load(Ordering::Relaxed),
            total_searches: self.inner.total_searches.load(Ordering::Relaxed),
            total_mcp_calls: self.inner.total_mcp_calls.load(Ordering::Relaxed),
            active_requests,
            active_jobs,
            recent_jobs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_guard_drop_closes_running_job_as_failed() {
        let reg = ActivityRegistry::new();
        reg.record_mcp_call();
        {
            let _guard = reg.begin_job("proj-cancel", "mcp:truth_query", "running", 1);
            let mid = reg.snapshot();
            assert_eq!(mid.active_jobs.len(), 1);
            assert_eq!(mid.active_jobs[0].status, "running");
        }
        let after = reg.snapshot();
        assert_eq!(after.total_mcp_calls, 1);
        assert!(after.active_jobs.is_empty());
        assert_eq!(after.recent_jobs.len(), 1);
        assert_eq!(after.recent_jobs[0].status, "failed");
        assert_eq!(after.recent_jobs[0].project, "proj-cancel");
        assert_eq!(after.recent_jobs[0].kind, "mcp:truth_query");
    }
}
