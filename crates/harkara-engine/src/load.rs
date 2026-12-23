//! Performance tests: many virtual users run a collection at the same time.

use crate::{items, run, Execution, RunEvent, RunOptions, Session};
use harkara_model::Collection;
use hdrhistogram::Histogram;
use serde_json::Value;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Profile {
    /// Everyone from the start.
    #[default]
    Fixed,
    /// Grows to the full number by half time and stays there.
    RampUp,
    /// A tenth, with a short burst of everyone in the middle.
    Spike,
    /// A fifth, rising to everyone for the middle part and falling again.
    Peak,
}

/// Active users after the share `t` (0 to 1) of the test.
pub fn users_at(profile: Profile, users: usize, t: f64) -> usize {
    // Between two points, the number follows a straight line.
    let line = |points: &[(f64, f64)]| {
        let after = points
            .iter()
            .position(|(x, _)| *x >= t)
            .unwrap_or(points.len() - 1);
        let ((x0, y0), (x1, y1)) = (points[after.saturating_sub(1)], points[after]);
        if x1 <= x0 {
            y1
        } else {
            y0 + (y1 - y0) * (t - x0) / (x1 - x0)
        }
    };
    let share = match profile {
        Profile::Fixed => 1.0,
        Profile::RampUp => line(&[(0.0, 0.0), (0.5, 1.0), (1.0, 1.0)]),
        Profile::Spike => line(&[
            (0.0, 0.1),
            (0.4, 0.1),
            (0.45, 1.0),
            (0.55, 1.0),
            (0.6, 0.1),
            (1.0, 0.1),
        ]),
        Profile::Peak => line(&[
            (0.0, 0.2),
            (0.2, 0.2),
            (0.4, 1.0),
            (0.6, 1.0),
            (0.8, 0.2),
            (1.0, 0.2),
        ]),
    };
    ((users as f64 * share).round() as usize).clamp(1, users.max(1))
}

#[derive(Debug, Clone, Default)]
pub struct LoadOptions {
    pub users: usize,
    pub duration: Duration,
    pub profile: Profile,
    /// Pause between the requests of one user.
    pub delay: Duration,
    pub folders: Vec<String>,
    /// Each user takes the next row for each iteration.
    pub data: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct Stats {
    pub name: String,
    pub requests: u64,
    /// No response, or a status of 400 and above.
    pub errors: u64,
    pub failed_tests: u64,
    /// Microseconds.
    times: Histogram<u64>,
}

impl Stats {
    fn new(name: &str) -> Self {
        Self {
            name: name.into(),
            requests: 0,
            errors: 0,
            failed_tests: 0,
            // Up to an hour, with three exact digits.
            times: Histogram::new_with_max(3_600_000_000, 3).expect("valid limits"),
        }
    }

    fn add(&mut self, e: &Execution) {
        self.requests += 1;
        let bad = e.exchanges.last().is_none_or(|x| x.status >= 400);
        self.errors += u64::from(e.request_error.is_some() || bad);
        self.failed_tests += e
            .assertions
            .iter()
            .filter(|a| !a.passed && !a.skipped)
            .count() as u64;
        if !e.exchanges.is_empty() {
            let time: Duration = e.exchanges.iter().map(|x| x.timing.total).sum();
            self.times.saturating_record(time.as_micros() as u64);
        }
    }

    /// Response time in milliseconds that `p` percent of the requests stayed within.
    pub fn percentile(&self, p: f64) -> f64 {
        self.times.value_at_percentile(p) as f64 / 1000.0
    }

    pub fn average(&self) -> f64 {
        self.times.mean() / 1000.0
    }

    pub fn error_rate(&self) -> f64 {
        self.errors as f64 / self.requests.max(1) as f64
    }
}

#[derive(Debug, Clone)]
pub struct LoadReport {
    pub elapsed: Duration,
    pub total: Stats,
    /// In the order of the collection.
    pub items: Vec<Stats>,
}

impl LoadReport {
    pub fn per_second(&self) -> f64 {
        self.total.requests as f64 / self.elapsed.as_secs_f64().max(0.001)
    }

    pub fn summary(&self) -> String {
        format!(
            "{} requests in {:.1} s, {:.1} requests/s",
            self.total.requests,
            self.elapsed.as_secs_f64(),
            self.per_second()
        )
    }

    /// Columns for a fixed-width font: a head, a line for each request, and the total.
    pub fn table(&self) -> String {
        let mut table = format!(
            "{:<32} {:>9} {:>8} {:>9} {:>9} {:>9} {:>9} {:>9}  failed tests\n",
            "", "requests", "errors", "avg ms", "p50", "p90", "p95", "p99"
        );
        for s in self.items.iter().chain([&self.total]) {
            let name = s.name.chars().map(|c| if c.is_control() { ' ' } else { c });
            let name: String = name.take(32).collect();
            let errors = s.error_rate() * 100.0;
            table += &format!("{name:<32} {:>9} {errors:>7.1}%", s.requests);
            for t in [
                s.average(),
                s.percentile(50.0),
                s.percentile(90.0),
                s.percentile(95.0),
                s.percentile(99.0),
            ] {
                table += &format!(" {t:>9.1}");
            }
            table += &format!("  {}\n", s.failed_tests);
        }
        table
    }
}

/// Folders and name of a request, without the collection.
fn label(path: &[String]) -> String {
    path.get(1..).unwrap_or_default().join(" / ")
}

/// Runs until the time is up. `session` makes the session of each user, with its own cookies.
pub async fn run_load(
    collection: &Collection,
    options: &LoadOptions,
    session: impl Fn() -> Session,
) -> Result<LoadReport, String> {
    let list = items(collection, &options.folders).map_err(|e| e.to_string())?;
    let mut empty: Vec<Stats> = vec![];
    for item in &list {
        let name = label(&item.path);
        if !empty.iter().any(|s| s.name == name) {
            empty.push(Stats::new(&name));
        }
    }
    let stats = Arc::new(Mutex::new((Stats::new("Total"), empty)));
    let collection = Arc::new(collection.clone());
    let start = Instant::now();
    let end = start + options.duration;
    let next_row = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut users = tokio::task::JoinSet::new();
    for user in 0..options.users.max(1) {
        let mut session = session();
        let (stats, collection, options) = (stats.clone(), collection.clone(), options.clone());
        let next_row = next_row.clone();
        users.spawn(async move {
            let initial = session.variables.clone();
            loop {
                let now = Instant::now();
                if now >= end {
                    return;
                }
                let share = (now - start).as_secs_f64() / options.duration.as_secs_f64();
                if user >= users_at(options.profile, options.users, share) {
                    tokio::time::sleep(Duration::from_millis(20).min(end - now)).await;
                    continue;
                }
                let row = next_row.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let row = options.data.get(row % options.data.len().max(1)).cloned();
                let one = RunOptions {
                    iterations: Some(1),
                    data: row.into_iter().collect(),
                    folders: options.folders.clone(),
                    delay: options.delay,
                    ..Default::default()
                };
                session.variables = initial.clone();
                let mut emit = |e: RunEvent| {
                    if let RunEvent::ItemDone(e) = e {
                        if e.skipped {
                            return;
                        }
                        let name = label(&e.path);
                        let mut stats = stats.lock().unwrap_or_else(|p| p.into_inner());
                        stats.0.add(&e);
                        if let Some(s) = stats.1.iter_mut().find(|s| s.name == name) {
                            s.add(&e);
                        }
                    }
                };
                let work = run(&mut session, &collection, &one, &mut emit);
                if tokio::time::timeout_at(end, work).await.is_err() {
                    return;
                }
                // An empty collection must not keep the thread to itself.
                tokio::task::yield_now().await;
            }
        });
    }
    while users.join_next().await.is_some() {}
    let elapsed = start.elapsed();
    let (total, items) = stats.lock().unwrap_or_else(|p| p.into_inner()).clone();
    Ok(LoadReport {
        elapsed,
        total,
        items,
    })
}
