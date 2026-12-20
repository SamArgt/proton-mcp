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
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinSet, time::Instant};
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
    let state = if config.events_enabled || config.write.permissions.send {
        Some(
            crate::storage::State::open(
                config.state_directory,
                config.reference_key_file.with_file_name("state-key"),
                reference_owner.clone(),
            )
            .await?,
        )
    } else {
        None
    };
    let mut mail = MailAdapter::from_material(
        config.bridge,
        reference_owner.clone(),
        reference_key.clone(),
        config.mail,
        material,
    )?
    .with_writes(
        config.write,
        reference_owner.clone(),
        reference_key,
        state.clone(),
    )?;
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
                auth.event_principal()?,
                state.ok_or("events require persistent state")?,
            )
            .await?,
        )
    } else {
        None
    };
    let (observations, readiness) = watch::channel(None);
    let app = server::router_with_limits(
        ProtonMcp::new(mail.clone(), config.mailbox_owner).with_events(events.clone()),
        auth,
        config.allowed_hosts,
        config.allowed_origins,
        shutdown.clone(),
        config.http.max_request_body_bytes,
        readiness,
    );
    let listener = tokio::net::TcpListener::bind(listen_addr)
        .await
        .map_err(|_| "cannot bind listen_addr")?;
    let mut workers = JoinSet::new();
    if let Some(events) = events {
        workers.spawn(worker("events", events.run(shutdown.clone())));
    }
    if config.index.enabled {
        workers.spawn(worker(
            "index",
            (*mail).clone().run_indexer(shutdown.clone()),
        ));
    }
    workers.spawn(worker(
        "readiness",
        monitor_mailbox(mail, observations, shutdown.clone()),
    ));
    crate::observability::metrics().value("service", "serving", 1);
    tracing::info!(event = "service_serving", "MCP server listening");
    let stop = async {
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
    };
    let http = axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.clone().cancelled_owned())
        .into_future();
    supervise(workers, shutdown, stop, http).await
}

async fn monitor_mailbox(
    mail: Arc<MailAdapter>,
    observations: watch::Sender<Option<Instant>>,
    shutdown: CancellationToken,
) {
    use crate::observability as obs;
    let monitor = async {
        loop {
            let ready = tokio::time::timeout(Duration::from_secs(10), mail.list_folders())
                .await
                .is_ok_and(|result| result.is_ok());
            observations.send_replace(ready.then(Instant::now));
            obs::metrics().value("service", "mailbox_ready", ready as i64);
            tokio::time::sleep(Duration::from_secs(if ready { 30 } else { 10 })).await;
        }
    };
    tokio::select! {
        _ = shutdown.cancelled() => {},
        _ = obs::READINESS.scope((), monitor) => {},
    }
}

// Retain the component name on panic without logging the panic payload.
async fn worker(name: &'static str, task: impl Future<Output = ()>) -> (&'static str, bool) {
    use futures_util::FutureExt;
    (
        name,
        std::panic::AssertUnwindSafe(task)
            .catch_unwind()
            .await
            .is_ok(),
    )
}

async fn supervise(
    mut workers: JoinSet<(&'static str, bool)>,
    shutdown: CancellationToken,
    stop: impl Future<Output = ()>,
    http: impl Future<Output = std::io::Result<()>>,
) -> Result<(), String> {
    tokio::pin!(http);
    // Workers are long-lived. Even a clean return before cancellation is a fault.
    let mut result = tokio::select! {
        _ = stop => Ok(()),
        exit = workers.join_next() => {
            let name = match exit {
                Some(Ok((name, _))) => name,
                _ => "background",
            };
            Err(format!("{name} worker stopped unexpectedly"))
        },
        _ = &mut http => {
            shutdown.cancel();
            return Err("HTTP server stopped unexpectedly".into());
        }
    };
    shutdown.cancel();
    crate::observability::metrics().value("service", "serving", 0);
    let drain = async {
        let join_workers = async {
            while let Some(worker) = workers.join_next().await {
                if !matches!(worker, Ok((_, true))) && result.is_ok() {
                    result = Err("background worker failed during shutdown".into());
                }
            }
        };
        let ((), served) = tokio::join!(join_workers, http);
        served.map_err(|_| "HTTP server failed during shutdown".to_owned())?;
        result
    };
    tokio::time::timeout(Duration::from_secs(15), drain)
        .await
        .map_err(|_| "MCP shutdown timed out".to_owned())?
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;

    #[tokio::test]
    async fn early_return_and_panic_stop_http_and_sibling_workers() {
        for panic in [false, true] {
            let shutdown = CancellationToken::new();
            let mut workers = JoinSet::new();
            workers.spawn(worker("events", async move {
                assert!(!panic, "synthetic worker fault");
            }));
            let (finished, observed) = tokio::sync::oneshot::channel();
            let cancelled = shutdown.clone().cancelled_owned();
            workers.spawn(worker("index", async move {
                cancelled.await;
                finished.send(()).unwrap();
            }));
            let http = async {
                shutdown.cancelled().await;
                Ok(())
            };
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                supervise(workers, shutdown.clone(), pending(), http),
            )
            .await
            .unwrap();
            assert_eq!(result.unwrap_err(), "events worker stopped unexpectedly");
            observed.await.unwrap();
        }
    }

    #[tokio::test]
    async fn requested_stop_drains_workers_and_http_successfully() {
        let shutdown = CancellationToken::new();
        let mut workers = JoinSet::new();
        workers.spawn(worker("readiness", shutdown.clone().cancelled_owned()));
        supervise(workers, shutdown.clone(), async {}, async {
            shutdown.cancelled().await;
            Ok(())
        })
        .await
        .unwrap();
    }
}
