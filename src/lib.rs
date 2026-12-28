//! Forge, an incremental C/C++ build system. The `forge` and `forge-build`
//! binaries are the product, with `forge-lsp`, the language server for its
//! manifest; see the README for how to use them.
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

const LSP_HELP: &str = "\
A language server for project.toml, forge's manifest. Editors start it and talk
to it over its standard input and output.

Usage: forge-lsp [--stdio]

Options:
      --stdio    Accepted, as some editors pass it: there is no other way
  -h, --help     Print help
  -V, --version  Print version
";

/// Entry point of `forge-lsp`.
pub fn lsp_main() -> std::process::ExitCode {
    use std::io::{IsTerminal, Write};
    use std::process::ExitCode;

    let (mut help, mut version) = (false, false);
    for argument in std::env::args_os().skip(1) {
        match argument.to_str() {
            Some("--stdio") => {}
            Some("-h" | "--help") => help = true,
            Some("-V" | "--version") => version = true,
            _ => {
                let argument = argument.to_string_lossy();
                eprintln!("forge-lsp: unknown argument `{argument}`; see `forge-lsp --help`");
                return ExitCode::from(2);
            }
        }
    }
    if help || version {
        let text = match help {
            true => LSP_HELP.to_owned(),
            false => format!("forge-lsp {}\n", env!("CARGO_PKG_VERSION")),
        };
        // Whoever reads it may have gone.
        let _ = std::io::stdout().write_all(text.as_bytes());
        return ExitCode::SUCCESS;
    }
    if std::io::stdin().is_terminal() {
        eprintln!("forge-lsp is started by editors, to help with project.toml.");
        eprintln!("There is nothing to run here. For VS Code, install the Forge extension.");
        return ExitCode::FAILURE;
    }
    match lsp::server::serve(std::io::stdin(), std::io::stdout().lock()) {
        Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            eprintln!("forge-lsp: {error}");
            ExitCode::FAILURE
        }
    }
}
