#[cfg(unix)]
mod dashboard;
mod guided;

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
    /// Serve the private account dashboard independently of MCP and Bridge.
    #[cfg(unix)]
    Dashboard(dashboard::Options),
    /// Serve the four read-only mail tools over Streamable HTTP.
    Serve {
        #[arg(long)]
        config: PathBuf,
        /// Wait for the Bridge helper to publish a mailbox on this read-only mount.
        #[arg(long)]
        guided_mailbox: Option<PathBuf>,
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
    let (config_path, auth_mode, listen_addr, guided_mailbox) = match cli.command {
        #[cfg(unix)]
        Command::Dashboard(options) => return dashboard::serve(options).await,
        Command::Serve {
            config,
            auth_mode,
            listen_addr,
            guided_mailbox,
        } => (config, auth_mode, listen_addr, guided_mailbox),
    };
    let mut config = Config::load(&config_path)?;
    if guided_mailbox.is_some() {
        guided::ensure_key(&config.reference_key_file)?;
        if let (AuthMode::StaticToken, Some(settings)) = (auth_mode, &config.static_token) {
            guided::ensure_key(&settings.token_file)?;
        }
    }
    let reference_key = config.reference_key()?;
    let auth = Auth::new(
        auth_mode,
        config.mailbox_owner.clone(),
        config.static_token.take(),
        config.oauth.take(),
    )
    .await
    .map_err(|error| error.to_string())?;
    let (reference_owner, generation) = if let Some(root) = guided_mailbox {
        let (owner, name) = tokio::select! {
            result = guided::activate(&mut config, &root) => result?,
            _ = shutdown_signal() => return Ok(()),
        };
        (owner, Some((root, name)))
    } else {
        (config.mailbox_owner.clone(), None)
    };
    let mail = MailAdapter::new(config.bridge, reference_owner, reference_key)?;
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
            if let Some((root, name)) = generation {
                tokio::select! {
                    _ = shutdown_signal() => {},
                    _ = guided::wait_for_replacement(&root, &name) => {
                        tracing::info!("Bridge mailbox settings changed; restarting MCP");
                    }
                }
            } else {
                shutdown_signal().await;
            }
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
