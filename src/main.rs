#[cfg(unix)]
mod dashboard;
mod deployment;

use clap::{Parser, Subcommand};
use proton_mcp::{
    config::Config,
    index::Index,
    runtime::{serve, shutdown_signal},
};
use std::path::PathBuf;

#[derive(Parser)]
#[command(version = proton_mcp::version(), about = "Scoped Proton Mail MCP server")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Probe a local listener without credentials or mailbox access.
    Healthcheck {
        #[arg(long)]
        config: PathBuf,
        #[arg(long, value_enum)]
        target: deployment::Target,
    },
    /// Prepare the official tunnel client's configuration and derived token header.
    PrepareTunnel {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        output_dir: PathBuf,
    },
    /// Serve the private account dashboard independently of MCP and Bridge.
    #[cfg(unix)]
    Dashboard(dashboard::Options),
    /// Remove the derived search database after stopping MCP; preserve the encryption key.
    IndexRebuild {
        #[arg(long)]
        config: PathBuf,
    },
    /// Serve scoped mail tools over Streamable HTTP.
    Serve {
        #[arg(long)]
        config: PathBuf,
    },
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run(Cli::parse()).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "{}",
                serde_json::json!({"severity":"ERROR", "component":"proton-mcp", "event":"command_failed", "message":error})
            );
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    let config_path = match cli.command {
        Command::Healthcheck { config, target } => {
            let _logs = proton_mcp::observability::install_logs()?;
            return deployment::healthcheck(&Config::load(&config)?, target).await;
        }
        Command::PrepareTunnel { config, output_dir } => {
            let _logs = proton_mcp::observability::install_logs()?;
            return deployment::prepare_tunnel(&Config::load(&config)?, &output_dir);
        }
        #[cfg(unix)]
        Command::Dashboard(options) => return dashboard::serve(options).await,
        Command::IndexRebuild { config } => {
            let _logs = proton_mcp::observability::install_logs()?;
            let config = Config::load(&config)?;
            return Index::rebuild(config.index).await;
        }
        Command::Serve { config } => config,
    };
    let config = Config::load(&config_path)?;
    deployment::prepare_server_volumes(&config)?;
    let telemetry = proton_mcp::observability::Runtime::start(&config.observability, false).await?;
    let result = serve(config).await;
    telemetry.shutdown().await;
    result
}
