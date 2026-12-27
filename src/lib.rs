//! Forge, an incremental C/C++ build system. The `forge` and `forge-build`
//! binaries are the product; see the README for how to use them.
//!
//! This library exists so the binaries and the integration tests can share
//! code. It is **not a stable API**: anything in it may change in any release,
//! including patch releases. Don't depend on it from other crates.

pub mod build;
pub mod cli;
pub mod compdb;
pub mod config;
pub mod configure;
pub mod database;
pub mod depfile;
pub mod deps;
pub mod discover;
pub mod executor;
pub mod explain;
pub mod fingerprint;
pub mod flags;
pub mod graph;
pub mod headers;
pub mod init;
pub mod install;
pub mod interrupt;
pub mod lang;
pub mod lsp;
pub mod metadata;
pub mod pkgconfig;
pub mod planner;
pub mod platform;
mod probe_cache;
pub mod project;
pub mod run_log;
pub mod test_runner;
pub mod test_select;
pub mod tool_cache;
pub mod watched_env;

/// Shared entry point for every binary name.
pub fn cli_main() -> std::process::ExitCode {
    match cli::run() {
        Ok(0) => std::process::ExitCode::SUCCESS,
        // `forge run` passes the program's exit code on, whatever its size
        // (on Unix it becomes the program instead).
        Ok(code) => std::process::exit(code),
        Err(e) => {
            for line in cli::error_report(e.as_ref()) {
                eprintln!("{line}");
            }
            std::process::ExitCode::from(cli::failure_code(&interrupt::Interrupt::process()))
        }
    }
}
