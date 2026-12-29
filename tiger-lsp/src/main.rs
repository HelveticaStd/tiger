//! A language server that runs `vic3-tiger` on the mod being edited and publishes its reports as
//! diagnostics. It also shows the scope types of script blocks as inlay hints, and offers
//! quick fixes.
//!
//! Tiger runs as a separate process, because it keeps global state. The process is reused until a
//! different mod is checked.

// `Uri` has a cell inside, but it is compared and hashed by its string.
#![allow(clippy::mutable_key_type)]
mod actions;
mod check;
mod completion;
mod definition;
mod diagnostics;
mod documents;
mod highlight;
mod hints;
mod hover;
mod mods;
mod script;
mod server;
mod shift;
mod uri;

use std::env::{consts::EXE_SUFFIX, current_exe};
use std::ffi::OsString;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use lsp_server::Connection;

/// Language server for Victoria 3 mods. It communicates over stdin and stdout.
#[derive(Debug, Parser)]
#[clap(version)]
struct Cli {
    /// Path to the vic3-tiger executable. By default, look next to tiger-lsp and then in PATH.
    #[clap(long)]
    tiger: Option<PathBuf>,
    /// Only check when a file is saved, instead of also while typing
    #[clap(long)]
    save_only: bool,
    /// Use about a third less memory, but take longer to show problems while typing
    #[clap(long)]
    low_memory: bool,
    /// Accepted because many editors pass it. Stdio is always used.
    #[clap(long, hide = true)]
    stdio: bool,
    /// Extra options for vic3-tiger, for example `-- --game <GAME>`
    #[clap(last = true)]
    tiger_args: Vec<OsString>,
}

fn default_tiger() -> PathBuf {
    let name = format!("vic3-tiger{EXE_SUFFIX}");
    current_exe()
        .ok()
        .map(|exe| exe.with_file_name(&name))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = server::Config {
        tiger: cli.tiger.unwrap_or_else(default_tiger),
        tiger_args: cli.tiger_args,
        save_only: cli.save_only,
        low_memory: cli.low_memory,
    };

    let (connection, io_threads) = Connection::stdio();
    server::run(&connection, config)?;
    // The writer thread only stops when the connection is closed.
    drop(connection);
    io_threads.join()?;
    Ok(())
}
