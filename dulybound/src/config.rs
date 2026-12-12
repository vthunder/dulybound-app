//! Runtime configuration (all via env, with sensible local-dev defaults).

use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Config {
    /// Address to bind the HTTP server.
    pub bind: String,
    /// The site's public origin (e.g. "https://dulybound.org"), no trailing slash.
    pub origin: String,
    /// Path to the SQLite store.
    pub db_path: PathBuf,
    /// Dev mode: templates, static files and sample data are read from the
    /// source tree on every request instead of from the copies in the binary.
    pub dev: bool,
}

fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_string()))
}

fn env_or(key: &str, default: impl Into<String>) -> String {
    std::env::var(key).unwrap_or_else(|_| default.into())
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            bind: env_or("DULYBOUND_BIND", "0.0.0.0:7895"),
            origin: env_or("DULYBOUND_ORIGIN", "http://localhost:7895")
                .trim_end_matches('/')
                .to_string(),
            db_path: std::env::var("DULYBOUND_DB")
                .map(PathBuf::from)
                .unwrap_or_else(|_| home().join(".dulybound").join("dulybound.sqlite")),
            dev: std::env::var("DULYBOUND_DEV")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
        }
    }
}
