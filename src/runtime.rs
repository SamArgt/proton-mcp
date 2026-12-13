//! Service lifecycle shared by the CLI and synthetic runtime tests.
use crate::{
    auth::{Auth, AuthMode},
    config::Config,
    guided,
    index::Index,
    mail::MailAdapter,
    mcp::ProtonMcp,
    server,
};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

pub async fn serve(mut config: Config) -> Result<(), String> {
    let auth_mode = config.auth_mode;
    let listen_addr = config.listen_addr;
    let guided_mailbox = config.guided_mailbox.clone();
    let dashboard_token_file = config.dashboard_token_file.clone();
    if let Some(path) = &dashboard_token_file {
        guided::publish_dashboard_token_with_limit(None, path, config.auth_limits.max_token_bytes)?;
    }
    guided::ensure_key(&config.reference_key_file)?;
    if let (AuthMode::StaticToken, Some(settings)) = (auth_mode, &config.static_token) {
        guided::ensure_key(&settings.token_file)?;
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
    crate::observability::metrics().value(
        "service",
        "waiting_for_mailbox",
        config.guided_mailbox.is_some() as i64,
    );
    let (reference_owner, generation, material) = if let Some(root) = guided_mailbox {
        let (owner, name, material) = tokio::select! {
            result = guided::activate(&mut config, &root) => result?,
            _ = shutdown_signal() => return Ok(()),
        };
        (owner, Some((root, name)), material)
    } else {
        (
            config.mailbox_owner.clone(),
            None,
            crate::mail::BridgeMaterial::load(&config.bridge, &config.mail)?,
        )
    };
    crate::observability::metrics().value("service", "waiting_for_mailbox", 0);
    let event_directory = config.write.receipt_directory.join("events");
    let mut mail = MailAdapter::from_material(
        config.bridge,
        reference_owner.clone(),
        reference_key.clone(),
        config.mail,
        material,
    )?
    .with_writes(config.write, reference_owner.clone(), reference_key)
    .await?;
    if config.index.enabled {
        let index = Index::open(config.index.clone(), reference_owner.clone()).await?;
        mail = mail.with_index(index);
    }
    let shutdown = CancellationToken::new();
    let mail = Arc::new(mail);
    let events = if config.events_enabled {
        Some(
            crate::events::Events::open(
                mail.clone(),
                reference_owner,
                auth.event_principal()?,
                event_directory,
                config.reference_key_file.with_file_name("events-key"),
            )
            .await?,
        )
    } else {
        None
    };
    let app = server::router_with_limits(
        ProtonMcp::new(mail.clone(), config.mailbox_owner).with_events(events.clone()),
        auth,
        config.allowed_hosts,
        config.allowed_origins,
        shutdown.clone(),
        config.http.max_request_body_bytes,
    );
    let listener = tokio::net::TcpListener::bind(listen_addr)
        .await
        .map_err(|_| "cannot bind listen_addr")?;
    let event_worker = events.map(|events| tokio::spawn(events.run(shutdown.clone())));
    let worker = config.index.enabled.then(|| {
        let worker_mail = (*mail).clone();
        let worker_shutdown = shutdown.clone();
        tokio::spawn(async move { worker_mail.run_indexer(worker_shutdown).await })
    });
    crate::observability::metrics().value("service", "serving", 1);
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
    if let Some(worker) = event_worker {
        worker
            .await
            .map_err(|_| "event worker stopped unexpectedly".to_owned())?;
    }
    if let Some(worker) = worker {
        let _ = worker.await;
    }
    result
}

pub async fn shutdown_signal() {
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
