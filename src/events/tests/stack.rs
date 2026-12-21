//! Driven by integration/run.py. The control channel is stdin, never an HTTP endpoint.
use super::*;
use crate::{
    auth::{OAuthConfig, Permissions},
    index::{Index, IndexConfig},
    mail::{BridgeConfig, write::WriteConfig},
};
use std::{env, fs, path::PathBuf};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires disposable integration containers"]
async fn mail_stack() {
    let root = PathBuf::from(env::var("TEST_ROOT").unwrap());
    let owner = env::var("TEST_OWNER").unwrap();
    let state = root.join(&owner);
    if let Ok(step) = env::var("TEST_EXIT_AT") {
        crate::mail::EXIT_AT.set(step).unwrap();
    }
    fs::create_dir_all(&state).unwrap();
    let permissions = if env::var_os("TEST_READ_ONLY").is_some() {
        Permissions::default()
    } else {
        Permissions {
            write: true,
            read_state: true,
            send: true,
        }
    };
    let auth = if let Ok(issuer) = env::var("TEST_ISSUER") {
        crate::auth::test_issuer(
            owner.clone(),
            OAuthConfig {
                issuer,
                subject: env::var("TEST_SUBJECT").unwrap(),
                resource: "https://mail.example.test/mcp".into(),
                metadata_url: "https://mail.example.test/.well-known/oauth-protected-resource/mcp"
                    .into(),
            },
            &fs::read(root.join("issuer/cert.pem")).unwrap(),
        )
        .await
    } else {
        fs::write(state.join("token"), TOKEN).unwrap();
        Auth::new(
            AuthMode::StaticToken,
            owner.clone(),
            Some(StaticTokenConfig {
                token_file: state.join("token"),
            }),
            None,
        )
        .await
        .unwrap()
    }
    .with_permissions(permissions)
    .unwrap();
    let index = Index::open(
        IndexConfig {
            // Stalwart 0.15 omits 1.MIME for single-part messages. Exercise
            // partial coverage across the three adjacent draft fixtures.
            max_consecutive_failures: 8,
            rebuild_generation: env::var("TEST_GENERATION")
                .unwrap_or_default()
                .parse()
                .unwrap_or(0),
            database_file: state.join("index.db"),
            key_file: state.join("index.key"),
            status_file: state.join("status.json"),
            ..Default::default()
        },
        owner.clone(),
    )
    .await
    .unwrap();
    let database = crate::storage::State::open(
        state.join("state"),
        state.join("keys/state-key"),
        owner.clone(),
    )
    .await
    .unwrap();
    let mail = Arc::new(
        MailAdapter::new(
            BridgeConfig {
                address: format!("127.0.0.1:{}", env::var("TEST_IMAP").unwrap()),
                tls_server_name: "127.0.0.1".into(),
                certificate_file: root.join("mail/cert.pem"),
                credential_file: state.join("credential.toml"),
            },
            owner.clone(),
            vec![42; 32],
            index.clone(),
        )
        .unwrap()
        .with_writes(
            WriteConfig {
                permissions,
                smtp_address: format!("127.0.0.1:{}", env::var("TEST_SMTP").unwrap()),
                sender: format!("{owner}@example.test"),
                ..Default::default()
            },
            owner.clone(),
            vec![7; 32],
            Some(database.clone()),
        )
        .unwrap(),
    );
    let mut receiver =
        Receiver::listen(env::var("TEST_CALLBACK_PORT").map_or(0, |p| p.parse().unwrap())).await;
    let mut events = Events::open(mail.clone(), auth.event_principal().unwrap(), database)
        .await
        .unwrap();
    Arc::get_mut(&mut events).unwrap().client = receiver.client.clone();
    let shutdown = tokio_util::sync::CancellationToken::new();
    let app = server::router(
        ProtonMcp::new(mail.clone(), owner).with_events(Some(events.clone())),
        auth,
        vec!["127.0.0.1".into()],
        vec![],
        shutdown.clone(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stop = shutdown.clone();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .unwrap();
    });
    println!(
        "\nSTACK {}",
        json!({"url":format!("http://{address}/mcp"),"callback":receiver.url})
    );
    for line in std::io::stdin().lines() {
        let line = line.unwrap();
        let result = match line.as_str() {
            "index" => {
                mail.index_cycle(&index).await.unwrap();
                json!(true)
            }
            "old-content" => {
                index.simulate_old_content().await;
                json!(true)
            }
            "queue" => {
                events.scan().await.unwrap();
                json!(events.store.pending().await.unwrap().unwrap().id)
            }
            "scan" => {
                events.scan().await.unwrap();
                json!(events.deliver_one().await.unwrap())
            }
            "stop" => break,
            id => receiver.signed(id, &[1]).await,
        };
        println!("STACK {result}");
    }
    shutdown.cancel();
    server.await.unwrap();
}
