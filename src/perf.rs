//! Measurement points. Enabled with `RGW_PERF=1`; a summary of every span is
//! written to stderr every 10 seconds and on exit.
//!
//! Insert a measurement point anywhere with:
//!     let _t = perf::span("name");
//! The span covers the time until `_t` is dropped.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);

struct Stat {
    name: &'static str,
    count: u64,
    total_ns: u64,
    max_ns: u64,
}

static mut STATS: Vec<Stat> = Vec::new();

pub fn init() {
    ENABLED.store(
        std::env::var_os("RGW_PERF").is_some_and(|v| v != "0"),
        Ordering::Relaxed,
    );
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub struct Span {
    name: &'static str,
    start: Instant,
}

#[inline]
pub fn span(name: &'static str) -> Option<Span> {
    if enabled() {
        Some(Span {
            name,
            start: Instant::now(),
        })
    } else {
        None
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        record(self.name, self.start.elapsed().as_nanos() as u64);
    }
}

/// Record a duration measured some other way (e.g. commit-to-present latency).
pub fn record(name: &'static str, ns: u64) {
    if !enabled() {
        return;
    }
    // The compositor is single-threaded.
    #[allow(static_mut_refs)]
    let stats = unsafe { &mut STATS };
    let s = match stats.iter_mut().find(|s| std::ptr::eq(s.name, name) || s.name == name) {
        Some(s) => s,
        None => {
            stats.push(Stat {
                name,
                count: 0,
                total_ns: 0,
                max_ns: 0,
            });
            stats.last_mut().unwrap()
        }
    };
    s.count += 1;
    s.total_ns += ns;
    s.max_ns = s.max_ns.max(ns);
}

/// Print and reset the collected stats.
pub fn report() {
    if !enabled() {
        return;
    }
    #[allow(static_mut_refs)]
    let stats = unsafe { &mut STATS };
    if stats.is_empty() {
        return;
    }
    eprintln!(
        "[perf] {:<24} {:>8} {:>10} {:>10}",
        "span", "count", "avg(us)", "max(us)"
    );
    for s in stats.iter() {
        let avg = s.total_ns as f64 / s.count.max(1) as f64 / 1000.0;
        eprintln!(
            "[perf] {:<24} {:>8} {:>10.1} {:>10.1}",
            s.name,
            s.count,
            avg,
            s.max_ns as f64 / 1000.0
        );
    }
    stats.clear();
}
