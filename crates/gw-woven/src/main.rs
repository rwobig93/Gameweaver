//! Woven, the Gameweaver host service that runs on each game host and executes commands from the server.

use clap::Parser;
use gw_woven::cli;

fn main() -> anyhow::Result<()> {
    cli::execute(cli::Cli::parse().command)
}
