//! Runtime acceptance using a synthetic managed mailbox published on disk.
use std::time::Duration;

#[tokio::test]
async fn managed_runtime_reuses_keys_and_opens_index_before_serving() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mailbox = root.join("mail-test");
    std::fs::create_dir(&mailbox).unwrap();
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    std::fs::write(mailbox.join("cert.pem"), certificate.cert.pem()).unwrap();
    std::fs::write(
        mailbox.join("credential.toml"),
        "username = 'synthetic'\npassword = 'synthetic'",
    )
    .unwrap();
    std::fs::write(
        mailbox.join("mailbox.json"),
        serde_json::json!({
            "port":9,"smtp_port":1025,"sender":"test@example.invalid","owner_hash":"a".repeat(64)
        })
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir(root.join("state")).unwrap();
    std::fs::write(root.join("state/retained"), "synthetic persistent state").unwrap();
    let mut retained_keys = None;
    for _ in 0..2 {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = socket.local_addr().unwrap();
        drop(socket);
        std::os::unix::fs::symlink("mail-test", root.join("current")).unwrap();
        let mut config: proton_mcp::config::Config =
            toml::from_str(include_str!("../deploy/config.example.toml")).unwrap();
        config.listen_addr = address;
        config.guided_mailbox = root.to_owned();
        config.guided.poll_interval_ms = 25;
        config.dashboard.token_file = root.join("token-copy");
        config.reference_key_file = root.join("keys/reference-key");
        config.static_token.as_mut().unwrap().token_file = root.join("keys/mcp-token");
        config.state_directory = root.join("state");
        config.index.database_file = root.join("index/search.db");
        config.index.key_file = root.join("keys/index-key");
        config.index.status_file = root.join("status.json");
        let process = tokio::spawn(proton_mcp::runtime::serve(config));
        let client = reqwest::Client::new();
        let mut ready = false;
        for _ in 0..100 {
            if client
                .get(format!("http://{address}/healthz"))
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                ready = true;
                break;
            }
            assert!(
                !process.is_finished(),
                "managed server exited before readiness"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(ready);
        assert!(!root.join("state/state.db").exists());
        assert!(!root.join("keys/state-key").exists());
        assert_eq!(
            client
                .get(format!("http://{address}/readyz"))
                .send()
                .await
                .unwrap()
                .status(),
            503
        );
        let token = std::fs::read_to_string(root.join("keys/mcp-token")).unwrap();
        let key = std::fs::read(root.join("keys/reference-key")).unwrap();
        assert!(token.len() >= 32 && key.len() >= 32);
        let call = || {
            client
                .post(format!("http://{address}/mcp"))
                .header("accept", "application/json, text/event-stream")
                .header("content-type", "application/json")
                .body(
                    serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}})
                        .to_string(),
                )
        };
        assert_eq!(call().send().await.unwrap().status(), 401);
        assert!(
            call()
                .bearer_auth(&token)
                .send()
                .await
                .unwrap()
                .status()
                .is_success()
        );
        let index_key = std::fs::read(root.join("keys/index-key")).unwrap();
        assert_eq!(index_key.len(), 32);
        assert!(root.join("index/search.db").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("token-copy")).unwrap(),
            token
        );
        if let Some(previous) = &retained_keys {
            assert_eq!(previous, &(token.clone(), key.clone(), index_key.clone()));
        }
        retained_keys = Some((token, key, index_key));
        assert_eq!(
            std::fs::read_to_string(root.join("state/retained")).unwrap(),
            "synthetic persistent state"
        );
        std::os::unix::fs::symlink("mail-next", root.join("next")).unwrap();
        std::fs::rename(root.join("next"), root.join("current")).unwrap();
        tokio::time::timeout(Duration::from_secs(3), process)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        std::fs::remove_file(root.join("current")).unwrap();
    }
}
