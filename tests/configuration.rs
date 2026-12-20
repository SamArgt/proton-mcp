//! Native CLI acceptance using synthetic files, no mailbox access.
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[tokio::test]
async fn standalone_cli_generates_and_reuses_owned_keys_without_mailbox_access() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let certificate = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    std::fs::write(root.join("cert.pem"), certificate.cert.pem()).unwrap();
    std::fs::write(
        root.join("credential.toml"),
        "username = 'synthetic'\npassword = 'synthetic'",
    )
    .unwrap();
    std::fs::create_dir(root.join("state")).unwrap();
    std::fs::write(root.join("state/retained"), "synthetic persistent state").unwrap();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = socket.local_addr().unwrap();
    drop(socket);
    let mut document: toml::Value =
        toml::from_str(include_str!("../deploy/config.standalone.toml")).unwrap();
    document["standalone"]["state_directory"] = root.to_str().unwrap().into();
    document["standalone"]["listen_addr"] = address.to_string().into();
    document["standalone"]["bridge"]["certificate_file"] =
        root.join("cert.pem").to_str().unwrap().into();
    document["standalone"]["bridge"]["credential_file"] =
        root.join("credential.toml").to_str().unwrap().into();
    // Closed loopback port: successful startup/discovery must not require IMAP.
    document["standalone"]["bridge"]["address"] = "127.0.0.1:9".into();
    std::fs::write(
        root.join("config.toml"),
        toml::to_string(&document).unwrap(),
    )
    .unwrap();
    let mut retained_keys = None;
    for _ in 0..2 {
        let mut process = Process(
            Command::new(env!("CARGO_BIN_EXE_proton-mcp"))
                .args(["serve", "--config"])
                .arg(root.join("config.toml"))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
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
                process.0.try_wait().unwrap().is_none(),
                "native server exited before readiness"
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
        if let Some(previous) = &retained_keys {
            assert_eq!(previous, &(token.clone(), key.clone()));
        }
        retained_keys = Some((token, key));
        assert_eq!(
            std::fs::read_to_string(root.join("state/retained")).unwrap(),
            "synthetic persistent state"
        );
        drop(process);
    }
}
