//! Process sampling is independent of database traffic. Only an open
//! dashboard requests history, and concurrent viewers share the result.
use super::{Error, Shared};
use axum::{
    extract::{Path, RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use s3graph::tx::WindowEnd;
use serde::Serialize;
use std::{
    collections::{HashMap, VecDeque},
    fmt::Write,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Serialize)]
struct Sample {
    ms: i64,
    rss: u64,
    cpu: Option<f32>,
}
#[derive(Default)]
struct Reports {
    windows: HashMap<(u8, WindowEnd), (Instant, Bytes)>,
    cache: s3graph::tx::ActivityCache,
}
#[derive(Default)]
pub(super) struct Dashboard {
    history: Arc<Mutex<VecDeque<Sample>>>,
    reports: Arc<tokio::sync::Mutex<Reports>>,
}

impl Dashboard {
    pub(super) fn start(&self) {
        let history = self.history.clone();
        let reports = self.reports.clone();
        tokio::spawn(async move {
            let pid = Pid::from_u32(std::process::id());
            let mut system = System::new();
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                if let Ok(mut r) = reports.try_lock() {
                    r.windows
                        .retain(|_, (time, _)| time.elapsed() < Duration::from_secs(60));
                    if r.windows.is_empty() {
                        *r = Reports::default();
                    }
                }
                let samples = history.clone();
                let Ok(next) = tokio::task::spawn_blocking(move || {
                    system.refresh_processes_specifics(
                        ProcessesToUpdate::Some(&[pid]),
                        true,
                        ProcessRefreshKind::nothing()
                            .with_memory()
                            .with_cpu()
                            .without_tasks(),
                    );
                    if let Some(process) = system.process(pid) {
                        let mut records = samples.lock().unwrap();
                        let cpu = (!records.is_empty())
                            .then(|| process.cpu_usage())
                            .filter(|v| v.is_finite());
                        if records.len() >= 301 {
                            records.pop_front();
                        }
                        records.push_back(Sample {
                            ms: chrono::Utc::now().timestamp_millis(),
                            rss: process.memory(),
                            cpu,
                        });
                    }
                    system
                })
                .await
                else {
                    break;
                };
                system = next;
            }
        });
    }

    pub(super) fn metrics(&self, text: &mut String) {
        if let Some(s) = self.history.lock().unwrap().back() {
            writeln!(text, "s3graph_process_resident_memory_bytes {}", s.rss).unwrap();
            if let Some(cpu) = s.cpu {
                writeln!(text, "s3graph_process_cpu_percent {cpu}").unwrap();
            }
        }
    }
}

pub(super) async fn page() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; connect-src 'self'; script-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'",
            ),
        ],
        include_str!("dashboard.html"),
    )
}
pub(super) async fn script() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        include_str!("dashboard.js"),
    )
}

fn json(body: Bytes) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body,
    )
        .into_response()
}

pub(super) async fn resources(State(s): State<Shared>) -> Result<Response, Error> {
    #[derive(Serialize)]
    struct Resources<'a> {
        samples: &'a VecDeque<Sample>,
        deduplicated_bytes: u64,
        deduplicated_triples: u64,
        union: bool,
    }
    let io = s.db.io();
    let value = serde_json::to_vec(&Resources {
        samples: &s.dashboard.history.lock().unwrap(),
        deduplicated_bytes: io.deduplicated_bytes,
        deduplicated_triples: io.deduplicated_triples,
        union: s.union,
    })
    .map_err(|_| Error::INTERNAL)?;
    Ok(json(value.into()))
}

pub(super) async fn activity(
    State(s): State<Shared>,
    Path(minutes): Path<u8>,
    RawQuery(query): RawQuery,
) -> Result<Response, Error> {
    if !matches!(minutes, 1 | 5 | 10) {
        return Err(Error::bad("expected 1, 5 or 10 minutes"));
    }
    let end = match query.as_deref() {
        None | Some("") => WindowEnd::Now,
        Some("end=commit") => WindowEnd::LastCommit,
        _ => return Err(Error::bad("expected end=commit or no query string")),
    };
    let busy = || Error(StatusCode::SERVICE_UNAVAILABLE, "activity refresh busy");
    let mut reports = s
        .dashboard
        .reports
        .clone()
        .try_lock_owned()
        .map_err(|_| busy())?;
    if let Some((timestamp, data)) = reports.windows.get(&(minutes, end))
        && timestamp.elapsed() < Duration::from_secs(15)
    {
        return Ok(json(data.clone()));
    }
    let permit = s.slots.clone().try_acquire_owned().map_err(|_| busy())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let report = s
            .graphs
            .activity_with_cache(minutes, end, &mut reports.cache)
            .map_err(Error::database)?;
        let data: Bytes = serde_json::to_vec(&report)
            .map_err(|_| Error::INTERNAL)?
            .into();
        reports
            .windows
            .insert((minutes, end), (Instant::now(), data.clone()));
        Ok(json(data))
    })
    .await
    .map_err(|_| Error::INTERNAL)?
}
