//! Woven, the Gameweaver host service that runs on each game host and executes commands from the server.

mod cli;
mod config;
mod keystore;
#[cfg(windows)]
mod keystore_windows_ffi;
mod logging;
mod paths;
mod service;
mod state;

use clap::Parser;

fn main() -> anyhow::Result<()> {
    cli::execute(cli::Cli::parse().command)
}
