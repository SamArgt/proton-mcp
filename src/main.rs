#[cfg(unix)]
mod dashboard;
mod deployment;
mod guided;

use std::{path::PathBuf, sync::Arc};

use clap::{Parser, Subcommand};
use proton_mcp::{
    auth::{Auth, AuthMode},
    config::Config,
    index::Index,
    mail::MailAdapter,
    mcp::ProtonMcp,
    server,
};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(version, about = "Scoped Proton Mail MCP server")]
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
    let telemetry = proton_mcp::observability::Runtime::start(&config.observability, false).await?;
    let result = serve(config).await;
    telemetry.shutdown().await;
    result
}

async fn serve(mut config: Config) -> Result<(), String> {
    let auth_mode = config.auth_mode;
    let listen_addr = config.listen_addr;
    let guided_mailbox = config.guided_mailbox.clone();
    let dashboard_token_file = config.dashboard_token_file.clone();
    if let Some(path) = &dashboard_token_file {
        guided::publish_dashboard_token_with_limit(None, path, config.auth_limits.max_token_bytes)?;
    }
    if guided_mailbox.is_some() {
        guided::ensure_key(&config.reference_key_file)?;
        if let (AuthMode::StaticToken, Some(settings)) = (auth_mode, &config.static_token) {
            guided::ensure_key(&settings.token_file)?;
        }
    }
    let reference_key = config.reference_key()?;
    if let Some(path) = &dashboard_token_file
        && auth_mode == AuthMode::StaticToken
        && let Some(settings) = &mut config.static_token
    {
        guided::publish_dashboard_token_with_limit(
            Some(settings),
            path,
            config.auth_limits.max_token_bytes,
        )?;
        // Authenticate against the exact snapshot the dashboard can reveal.
        settings.token_file = path.clone();
    }
    let auth = Auth::new_with_limits(
        auth_mode,
        config.mailbox_owner.clone(),
        config.static_token.take(),
        config.oauth.take(),
        config.auth_limits.clone(),
    )
    .await
    .map_err(|error| error.to_string())?
    .with_permissions(config.write.permissions)
    .map_err(|error| error.to_string())?;
    proton_mcp::observability::metrics().value(
        "service",
        "waiting_for_mailbox",
        config.guided_mailbox.is_some() as i64,
    );
    let (reference_owner, generation) = if let Some(root) = guided_mailbox {
        let (owner, name) = tokio::select! {
            result = guided::activate(&mut config, &root) => result?,
            _ = shutdown_signal() => return Ok(()),
        };
        (owner, Some((root, name)))
    } else {
        (config.mailbox_owner.clone(), None)
    };
    proton_mcp::observability::metrics().value("service", "waiting_for_mailbox", 0);
    let mut mail = MailAdapter::new_configured(
        config.bridge,
        reference_owner.clone(),
        reference_key.clone(),
        config.mail,
    )?
    .with_writes(config.write, reference_owner.clone(), reference_key)?;
    if config.index.enabled {
        let index = Index::open(config.index.clone(), reference_owner).await?;
        mail = mail.with_index(index);
    }
    let shutdown = CancellationToken::new();
    let app = server::router_with_limits(
        ProtonMcp::new(Arc::new(mail.clone()), config.mailbox_owner),
        auth,
        config.allowed_hosts,
        config.allowed_origins,
        shutdown.clone(),
        config.http.max_request_body_bytes,
    );
    let listener = tokio::net::TcpListener::bind(listen_addr)
        .await
        .map_err(|_| "cannot bind listen_addr")?;
    let worker = config.index.enabled.then(|| {
        let worker_mail = mail.clone();
        let worker_shutdown = shutdown.clone();
        tokio::spawn(async move { worker_mail.run_indexer(worker_shutdown).await })
    });
    proton_mcp::observability::metrics().value("service", "serving", 1);
    tracing::info!(event = "service_serving", "MCP server listening");
    let shutdown_request = shutdown.clone();
    let result = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            if let Some((root, name)) = generation {
                tokio::select! {
                    _ = shutdown_signal() => {},
                    _ = guided::wait_for_replacement(&root, &name, config.guided.poll_interval_ms) => {
                        tracing::info!("Bridge mailbox settings changed; restarting MCP");
                    }
                }
            } else {
                shutdown_signal().await;
            }
            shutdown_request.cancel();
        })
        .await
        .map_err(|_| "HTTP server stopped unexpectedly".to_owned());
    shutdown.cancel();
    if let Some(worker) = worker {
        let _ = worker.await;
    }
    result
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
