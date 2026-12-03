use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use clap::{Parser, Subcommand};
use proton_mcp::{
    auth::{Auth, AuthMode},
    config::Config,
    mail::MailAdapter,
    mcp::ProtonMcp,
    server,
};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(version, about = "Read-only Proton Mail MCP server")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Serve the four read-only mail tools over Streamable HTTP.
    Serve {
        #[arg(long)]
        config: PathBuf,
        /// Explicitly select oauth, static-token, or none. There is no fallback.
        #[arg(long)]
        auth_mode: AuthMode,
        #[arg(long, env = "PROTON_MCP_LISTEN_ADDR", default_value = "127.0.0.1:8765")]
        listen_addr: SocketAddr,
    },
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    // Restrict logs to our sanitized events; dependency debug logs can contain mail.
    tracing_subscriber::fmt()
        .with_env_filter("off,proton_mcp=info")
        .with_target(false)
        .init();
    match run(Cli::parse()).await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("proton-mcp: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    let Command::Serve {
        config,
        auth_mode,
        listen_addr,
    } = cli.command;
    let config = Config::load(&config)?;
    let reference_key = config.reference_key()?;
    let auth = Auth::new(
        auth_mode,
        config.mailbox_owner.clone(),
        config.static_token,
        config.oauth,
    )
    .await
    .map_err(|error| error.to_string())?;
    let mail = MailAdapter::new(config.bridge, config.mailbox_owner.clone(), reference_key)?;
    let shutdown = CancellationToken::new();
    let app = server::router(
        ProtonMcp::new(Arc::new(mail), config.mailbox_owner),
        auth,
        config.allowed_hosts,
        config.allowed_origins,
        shutdown.clone(),
    );
    let listener = tokio::net::TcpListener::bind(listen_addr)
        .await
        .map_err(|_| "cannot bind PROTON_MCP_LISTEN_ADDR")?;
    tracing::info!("MCP server listening");
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            shutdown.cancel();
        })
        .await
        .map_err(|_| "HTTP server stopped unexpectedly".into())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        if let Ok(mut terminate) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {},
                _ = terminate.recv() => {},
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
