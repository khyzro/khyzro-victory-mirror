//! One tracing setup for every binary.
//!
//! Filter with `VICTORY_LOG` (falls back to `RUST_LOG`), e.g.
//! `VICTORY_LOG=victory_loader=trace,info`. Debug and trace output exist
//! only in builds with the `diagnostics` feature; a plain release build
//! logs info and above whatever the filter asks for.

use std::sync::OnceLock;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// Target used by the GPU meter for optional per-pass statistics.
pub const STATS_TARGET: &str = "victory::stats";

fn mentions_stats(filter: &str) -> bool {
    filter.split(',').any(|part| part.trim().split('=').next() == Some(STATS_TARGET))
}

pub fn stats_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let enabled = crate::env::var("VICTORY_STATS_LOG").unwrap_or_default();
        match enabled.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => return true,
            "0" | "false" | "no" | "off" => return false,
            _ => {}
        }
        let log = crate::env::var("VICTORY_LOG").or_else(|_| crate::env::var("RUST_LOG")).unwrap_or_default();
        mentions_stats(&log) && !log.contains("victory::stats=off")
    })
}

pub fn init(default_level: &str) {
    let log = crate::env::var("VICTORY_LOG")
        .or_else(|_| crate::env::var("RUST_LOG"))
        .ok()
        .filter(|v| !v.trim().is_empty());
    let mut filter = log.as_deref()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(default_level));
    if !log.as_deref().is_some_and(mentions_stats) {
        let level = if stats_enabled() { "info" } else { "off" };
        let directive = format!("{STATS_TARGET}={level}").parse().expect("GPU statistics log directive");
        filter = filter.add_directive(directive);
    }
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_writer(std::io::stderr),
        )
        .try_init();
}
