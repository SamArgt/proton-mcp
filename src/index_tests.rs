use super::*;

fn configuration(root: &std::path::Path) -> IndexConfig {
    IndexConfig {
        database_file: root.join("index.db"),
        key_file: root.join("key"),
        status_file: root.join("status.json"),
        ..IndexConfig::default()
    }
}
fn document(uid: u32, body: &str) -> Document {
    Document {
        received_at: None,
        uid,
        subject: "Synthetic insurance".into(),
        sender: "billing@example.invalid".into(),
        recipients: "reader@example.invalid".into(),
        body: body.into(),
        truncated: false,
        has_attachments: false,
    }
}

#[tokio::test]
async fn generation_rebuild_is_exclusive_applied_once_and_preserves_other_state() {
    let root = tempfile::tempdir().unwrap();
    let mut config = configuration(root.path());
    for name in [
        "bridge-state",
        "reference-key",
        "mcp-token",
        "state.db",
        "state-key",
    ] {
        std::fs::write(root.path().join(name), format!("synthetic-{name}")).unwrap();
    }
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    let key = std::fs::read(&config.key_file).unwrap();
    index.prepare_folder("INBOX".into(), 7, 3, 3).await.unwrap();
    index
        .put("INBOX".into(), 7, document(3, "old text"))
        .await
        .unwrap();
    let nonce = index.cursor_nonce().to_owned();
    config.rebuild_generation = 1;
    assert!(
        Index::open(config.clone(), "owner".into())
            .await
            .err()
            .unwrap()
            .contains("in use")
    );
    assert_eq!(rebuild::applied_generation(&config).unwrap(), 0);
    assert_eq!(index.known("INBOX".into(), 7, 1, 3).await.unwrap(), vec![3]);
    drop(index);
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    assert_eq!(rebuild::applied_generation(&config).unwrap(), 1);
    assert_ne!(index.cursor_nonce(), nonce);
    index.prepare_folder("INBOX".into(), 7, 3, 3).await.unwrap();
    assert!(
        index
            .known("INBOX".into(), 7, 1, 3)
            .await
            .unwrap()
            .is_empty()
    );
    index.prepare_folder("INBOX".into(), 7, 3, 3).await.unwrap();
    index
        .put("INBOX".into(), 7, document(3, "rebuilt text"))
        .await
        .unwrap();
    index
        .finish_range("INBOX".into(), 7, 3, 3, vec![3])
        .await
        .unwrap();
    drop(index);
    // Restart during backfill retains both content and its scan checkpoint.
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    assert_eq!(index.known("INBOX".into(), 7, 1, 3).await.unwrap(), vec![3]);
    assert_eq!(
        index.prepare_folder("INBOX".into(), 7, 3, 3).await.unwrap(),
        2
    );
    drop(index);
    let before = std::fs::read(&config.database_file).unwrap();
    config.rebuild_generation = 0;
    assert!(
        Index::open(config.clone(), "owner".into())
            .await
            .err()
            .unwrap()
            .contains("lower than")
    );
    assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
    config.rebuild_generation = 1;
    Index::rebuild(config.clone()).await.unwrap();
    assert_eq!(rebuild::applied_generation(&config).unwrap(), 1);
    drop(Index::open(config.clone(), "owner".into()).await.unwrap());
    assert_eq!(std::fs::read(&config.key_file).unwrap(), key);
    for name in [
        "bridge-state",
        "reference-key",
        "mcp-token",
        "state.db",
        "state-key",
    ] {
        assert_eq!(
            std::fs::read_to_string(root.path().join(name)).unwrap(),
            format!("synthetic-{name}")
        );
    }
}

#[tokio::test]
async fn generation_rebuild_recovers_unreadable_cache_and_retries_failed_reset() {
    let root = tempfile::tempdir().unwrap();
    let mut config = configuration(root.path());
    drop(Index::open(config.clone(), "owner".into()).await.unwrap());
    let key = std::fs::read(&config.key_file).unwrap();
    std::fs::write(&config.database_file, "synthetic corrupt cache").unwrap();
    assert!(Index::open(config.clone(), "owner".into()).await.is_err());
    assert_eq!(
        std::fs::read_to_string(&config.database_file).unwrap(),
        "synthetic corrupt cache"
    );
    config.rebuild_generation = 1;
    // Simulate interruption/failure after cache deletion, before initialization.
    std::fs::create_dir(&config.status_file).unwrap();
    assert!(Index::open(config.clone(), "owner".into()).await.is_err());
    assert_eq!(rebuild::applied_generation(&config).unwrap(), 0);
    std::fs::remove_dir(&config.status_file).unwrap();
    drop(Index::open(config.clone(), "owner".into()).await.unwrap());
    assert_eq!(rebuild::applied_generation(&config).unwrap(), 1);
    assert_eq!(std::fs::read(&config.key_file).unwrap(), key);
    let before = std::fs::read(&config.database_file).unwrap();
    std::fs::write(sidecar(&config, ".generation"), "not a generation").unwrap();
    config.rebuild_generation = 2;
    assert!(Index::open(config.clone(), "owner".into()).await.is_err());
    assert_eq!(std::fs::read(&config.database_file).unwrap(), before);
}

#[tokio::test]
async fn failed_initialization_does_not_consume_generation_request() {
    let root = tempfile::tempdir().unwrap();
    let config = IndexConfig {
        rebuild_generation: 1,
        max_database_bytes: 1048576,
        ..configuration(root.path())
    };
    // Exceed the page budget while inserting the binding in the schema transaction.
    let error = Index::open(config.clone(), "x".repeat(2 * 1048576))
        .await
        .err()
        .unwrap();
    assert!(error.contains("storage full during initialization"));
    assert_eq!(rebuild::applied_generation(&config).unwrap(), 0);
    drop(Index::open(config.clone(), "owner".into()).await.unwrap());
    assert_eq!(rebuild::applied_generation(&config).unwrap(), 1);
}

#[tokio::test]
async fn encrypted_persistence_unicode_search_and_account_binding() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    let index = Index::open(config.clone(), "synthetic-owner".into())
        .await
        .unwrap();
    index.prepare_folder("INBOX".into(), 1, 5, 2).await.unwrap();
    index
        .put(
            "INBOX".into(),
            1,
            document(5, "ConfidentialMarker cinéma annual insurance"),
        )
        .await
        .unwrap();
    index
        .put("INBOX".into(), 1, document(4, "unrelated contents"))
        .await
        .unwrap();
    index
        .finish_range("INBOX".into(), 1, 1, 5, vec![4, 5])
        .await
        .unwrap();
    let id = index
        .snapshot(&crate::index::Search::test(
            "INBOX",
            1,
            "filters",
            "CINEMA \"annual insurance\"",
        ))
        .await
        .unwrap();
    let page = index
        .page(
            &crate::index::Search::test("INBOX", 1, "filters", "CINEMA \"annual insurance\""),
            id,
            None,
            20,
        )
        .await
        .unwrap();
    assert_eq!(
        page.items.iter().map(|c| c.uid).collect::<Vec<_>>(),
        vec![5]
    );
    assert_eq!(page.coverage.indexed, 2);
    assert_eq!(page.coverage.pending, 0);
    assert!(matches!(
        index
            .page(
                &crate::index::Search::test("INBOX", 1, "other", "test"),
                id,
                None,
                20
            )
            .await,
        Err(MailError::InvalidReference)
    ));
    drop(index);
    let bytes = std::fs::read(&config.database_file).unwrap();
    assert!(!bytes.starts_with(b"SQLite format 3"));
    assert!(
        !bytes
            .windows(b"ConfidentialMarker".len())
            .any(|b| b == b"ConfidentialMarker")
    );
    assert!(
        Index::open(config.clone(), "different-owner".into())
            .await
            .is_err()
    );
    let index = Index::open(config.clone(), "synthetic-owner".into())
        .await
        .unwrap();
    assert_eq!(index.known("INBOX".into(), 1, 1, 5).await.unwrap().len(), 2);
    drop(index);
    std::fs::write(&config.key_file, [77u8; 32]).unwrap();
    assert!(Index::open(config, "synthetic-owner".into()).await.is_err());
}

#[tokio::test]
async fn snapshots_remain_ordered_and_reconciliation_removes_deleted_text() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    index.prepare_folder("INBOX".into(), 1, 8, 2).await.unwrap();
    for uid in [8, 6] {
        index
            .put("INBOX".into(), 1, document(uid, "needle"))
            .await
            .unwrap();
    }
    let id = index
        .snapshot(&crate::index::Search::test("INBOX", 1, "f", "needle"))
        .await
        .unwrap();
    index
        .put("INBOX".into(), 1, document(9, "needle"))
        .await
        .unwrap();
    assert_eq!(
        index
            .page(
                &crate::index::Search::test("INBOX", 1, "f", "needle"),
                id,
                Some(crate::index::Position::Offset(1)),
                1
            )
            .await
            .unwrap()
            .items[0]
            .uid,
        6
    );
    index
        .finish_range("INBOX".into(), 1, 1, 8, vec![6])
        .await
        .unwrap();
    let fresh = index
        .snapshot(&crate::index::Search::test("INBOX", 1, "f", "needle"))
        .await
        .unwrap();
    assert_eq!(
        index
            .page(
                &crate::index::Search::test("INBOX", 1, "f", "needle"),
                fresh,
                None,
                20
            )
            .await
            .unwrap()
            .items
            .iter()
            .map(|c| c.uid)
            .collect::<Vec<_>>(),
        vec![9, 6]
    );
    index.prepare_folder("INBOX".into(), 2, 8, 1).await.unwrap();
    assert!(
        index
            .known("INBOX".into(), 2, 1, 9)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        index
            .page(
                &crate::index::Search::test("INBOX", 1, "f", "needle"),
                id,
                None,
                1
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn failed_and_truncated_messages_are_reported_and_sessions_expire() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    index.prepare_folder("INBOX".into(), 1, 3, 3).await.unwrap();
    let mut d = document(3, "needle");
    d.truncated = true;
    index.put("INBOX".into(), 1, d).await.unwrap();
    index.failed("INBOX".into(), 1, 2, None).await.unwrap();
    let id = index
        .snapshot(&crate::index::Search::test("INBOX", 1, "f", "needle"))
        .await
        .unwrap();
    let page = index
        .page(
            &crate::index::Search::test("INBOX", 1, "f", "needle"),
            id,
            None,
            20,
        )
        .await
        .unwrap();
    assert_eq!(
        (
            page.coverage.indexed,
            page.coverage.pending,
            page.coverage.truncated,
            page.coverage.failed
        ),
        (1, 1, 1, 1)
    );
    index
        .run(move |db, _| {
            db.execute("UPDATE sessions SET expires=0 WHERE id=?", [id])
                .map_err(unavailable)?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(matches!(
        index
            .page(
                &crate::index::Search::test("INBOX", 1, "f", "needle"),
                id,
                None,
                20
            )
            .await,
        Err(MailError::CursorExpired)
    ));
}

#[test]
fn literal_query_grammar_limits_and_safe_operators() {
    let c = IndexConfig::default();
    assert_eq!(
        expression("OR invoice", &c).unwrap(),
        "\"OR\" AND \"invoice\""
    );
    assert_eq!(
        expression("\"annual insurance\" cinema", &c).unwrap(),
        "\"annual insurance\" AND \"cinema\""
    );
    for value in ["", "  ", "\"unterminated", "***", "bad\nquery"] {
        assert_eq!(expression(value, &c), Err(MailError::InvalidArguments));
    }
    let c = IndexConfig {
        query_terms: 1,
        ..c
    };
    assert_eq!(expression("a b", &c), Err(MailError::InvalidArguments));
}

#[tokio::test]
async fn rebuild_requires_exclusive_access_and_preserves_key() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    let key = std::fs::read(&config.key_file).unwrap();
    assert!(Index::open(config.clone(), "owner".into()).await.is_err());
    assert!(Index::rebuild(config.clone()).await.is_err());
    drop(index);
    Index::rebuild(config.clone()).await.unwrap();
    assert!(!config.database_file.exists());
    assert_eq!(std::fs::read(&config.key_file).unwrap(), key);
    assert!(Index::open(config, "owner".into()).await.is_ok());
}

#[tokio::test]
async fn new_arrivals_checkpoint_does_not_discard_backfill() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    index
        .prepare_folder("INBOX".into(), 1, 1000, 3)
        .await
        .unwrap();
    index
        .finish_range("INBOX".into(), 1, 500, 1000, vec![])
        .await
        .unwrap();
    assert_eq!(
        index
            .prepare_folder("INBOX".into(), 1, 1100, 4)
            .await
            .unwrap(),
        499
    );
    assert_eq!(index.fresh_boundary("INBOX".into(), 1).await.unwrap(), 1000);
    index
        .finish_fresh_range("INBOX".into(), 1, 1001, 1100, vec![])
        .await
        .unwrap();
    assert_eq!(index.fresh_boundary("INBOX".into(), 1).await.unwrap(), 1100);
    assert_eq!(
        index
            .prepare_folder("INBOX".into(), 1, 1100, 4)
            .await
            .unwrap(),
        499
    );
}

#[tokio::test]
async fn failed_messages_wait_before_retrying_and_recovery_clears_failure() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    index.prepare_folder("INBOX".into(), 1, 3, 1).await.unwrap();
    index.failed("INBOX".into(), 1, 3, None).await.unwrap();
    assert_eq!(index.known("INBOX".into(), 1, 1, 3).await.unwrap(), vec![3]);
    index
        .run(|db, _| {
            db.execute("UPDATE documents SET failed_at=0", [])
                .map_err(unavailable)?;
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        index
            .known("INBOX".into(), 1, 1, 3)
            .await
            .unwrap()
            .is_empty()
    );
    index
        .put("INBOX".into(), 1, document(3, "recovered"))
        .await
        .unwrap();
    assert_eq!(index.known("INBOX".into(), 1, 1, 3).await.unwrap(), vec![3]);
    let status = index
        .run(|db, c| coverage(db, c, None, false))
        .await
        .unwrap();
    assert_eq!((status.indexed, status.failed), (1, 0));
}

#[tokio::test]
async fn status_writes_are_throttled_but_failure_and_recovery_are_immediate() {
    let root = tempfile::tempdir().unwrap();
    let config = IndexConfig {
        status_interval_seconds: 86400,
        ..configuration(root.path())
    };
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    index.prepare_folder("INBOX".into(), 1, 1, 1).await.unwrap();
    index.publish_status(false).await.unwrap();
    index
        .put("INBOX".into(), 1, document(1, "synthetic"))
        .await
        .unwrap();
    index.publish_status(false).await.unwrap();
    let status: IndexStatus =
        serde_json::from_slice(&std::fs::read(&config.status_file).unwrap()).unwrap();
    assert_eq!(status.indexed, 0);
    index.publish_status(true).await.unwrap();
    let status: IndexStatus =
        serde_json::from_slice(&std::fs::read(&config.status_file).unwrap()).unwrap();
    assert_eq!(status.state, "degraded");
    assert_eq!(status.indexed, 1);
    index.publish_status(false).await.unwrap();
    let status: IndexStatus =
        serde_json::from_slice(&std::fs::read(&config.status_file).unwrap()).unwrap();
    assert_eq!(status.state, "indexing");
    index
        .finish_range("INBOX".into(), 1, 1, 1, vec![1])
        .await
        .unwrap();
    index.publish_cycle_status(false).await.unwrap();
    let status: IndexStatus =
        serde_json::from_slice(&std::fs::read(&config.status_file).unwrap()).unwrap();
    assert_eq!(status.sync_state, SyncState::Synchronized);
}

#[tokio::test]
async fn snapshot_capacity_evicts_abandoned_cursors_and_rejects_broad_queries() {
    let root = tempfile::tempdir().unwrap();
    let config = IndexConfig {
        max_results: 1,
        max_sessions: 1,
        ..configuration(root.path())
    };
    let index = Index::open(config, "owner".into()).await.unwrap();
    index.prepare_folder("INBOX".into(), 1, 2, 2).await.unwrap();
    index
        .put("INBOX".into(), 1, document(1, "needle"))
        .await
        .unwrap();
    let search = Search::test("INBOX", 1, "f", "needle");
    let id = index.snapshot(&search).await.unwrap();
    let next = index.snapshot(&search).await.unwrap();
    assert!(matches!(
        index.page(&search, id, None, 1).await,
        Err(MailError::CursorExpired)
    ));
    assert_eq!(
        index.page(&search, next, None, 1).await.unwrap().items[0].uid,
        1
    );
    index.close_snapshot(next).await.unwrap();
    index
        .put("INBOX".into(), 1, document(2, "needle"))
        .await
        .unwrap();
    assert!(matches!(
        index
            .snapshot(&crate::index::Search::test("INBOX", 1, "f", "needle"))
            .await,
        Err(MailError::SearchTooBroad)
    ));
}

#[tokio::test]
async fn database_budget_failure_preserves_existing_searchable_content() {
    let root = tempfile::tempdir().unwrap();
    let mut config = IndexConfig {
        max_database_bytes: 1048576,
        ..configuration(root.path())
    };
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    index.prepare_folder("INBOX".into(), 1, 2, 2).await.unwrap();
    index
        .put("INBOX".into(), 1, document(1, "needle"))
        .await
        .unwrap();
    assert!(matches!(
        index
            .put("INBOX".into(), 1, document(2, &"x".repeat(2 * 1048576)))
            .await,
        Err(MailError::IndexStorageFull)
    ));
    assert!(std::fs::metadata(&config.database_file).unwrap().len() <= config.max_database_bytes);
    let id = index
        .snapshot(&crate::index::Search::test("INBOX", 1, "f", "needle"))
        .await
        .unwrap();
    assert_eq!(
        index
            .page(
                &crate::index::Search::test("INBOX", 1, "f", "needle"),
                id,
                None,
                20
            )
            .await
            .unwrap()
            .items[0]
            .uid,
        1
    );
    // A successful read or routine status update must not hide the capacity error.
    index.publish_status(false).await.unwrap();
    let status: IndexStatus =
        serde_json::from_slice(&std::fs::read(&config.status_file).unwrap()).unwrap();
    assert_eq!(status.state, "storage_full");
    assert!(status.storage.full);
    assert_eq!(status.storage.max_database_bytes, 1048576);
    assert_eq!(
        status.storage.database_bytes,
        std::fs::metadata(&config.database_file).unwrap().len()
    );
    assert_eq!((status.indexed, status.failed), (1, 0));
    drop(index);
    // Raising the budget resumes this cache without a generation change or rebuild.
    config.max_database_bytes = 8 * 1048576;
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    index
        .put("INBOX".into(), 1, document(2, &"x".repeat(2 * 1048576)))
        .await
        .unwrap();
    assert_eq!(index.known("INBOX".into(), 1, 1, 2).await.unwrap().len(), 2);
    index.publish_status(false).await.unwrap();
    let status: IndexStatus =
        serde_json::from_slice(&std::fs::read(&config.status_file).unwrap()).unwrap();
    assert!(!status.storage.full);
    assert_eq!(status.storage.max_database_bytes, config.max_database_bytes);
    drop(index);
    config.max_database_bytes = 1048576;
    let error = Index::open(config.clone(), "owner".into())
        .await
        .err()
        .unwrap();
    assert!(error.contains("index.max_database_bytes"));
    let status: IndexStatus =
        serde_json::from_slice(&std::fs::read(&config.status_file).unwrap()).unwrap();
    assert!(status.storage.full);
    assert!(status.storage.database_bytes > status.storage.max_database_bytes);
}

#[tokio::test]
async fn cancelled_caller_keeps_writer_lock_until_blocking_work_finishes() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn({
        let index = index.clone();
        async move {
            index
                .run(move |_, _| {
                    let _ = entered_tx.send(());
                    release_rx.recv().map_err(unavailable)?;
                    let _ = finished_tx.send(());
                    Ok(())
                })
                .await
        }
    });
    entered_rx.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop(index);
    let error = Index::open(config, "owner".into()).await.err().unwrap();
    assert!(error.contains("index is in use"));
    release_tx.send(()).unwrap();
    finished_rx.await.unwrap();
}

#[tokio::test]
async fn cancelled_queued_work_cannot_recreate_a_folder() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let blocker = tokio::spawn({
        let index = index.clone();
        async move {
            index
                .run(move |_, _| {
                    entered_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    Ok(())
                })
                .await
        }
    });
    entered_rx.await.unwrap();
    let queued = tokio::spawn({
        let index = index.clone();
        async move { index.prepare_folder("INBOX".into(), 7, 1, 1).await }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while index.queue.available_permits() != index.config.queue_capacity - 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    queued.abort();
    assert!(queued.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();
    blocker.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while index.queue.available_permits() != index.config.queue_capacity {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        index.fresh_boundary("INBOX".into(), 7).await,
        Err(MailError::IndexUnavailable)
    );
}

#[tokio::test]
async fn writes_preserve_content_snapshots_and_checkpoints_but_reject_stale_workers() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    for folder in ["Drafts", "INBOX"] {
        index
            .prepare_folder(folder.into(), 7, 1000, 2)
            .await
            .unwrap();
        index
            .put(folder.into(), 7, document(999, "synthetic marker"))
            .await
            .unwrap();
        index
            .finish_range(folder.into(), 7, 500, 1000, vec![999])
            .await
            .unwrap();
    }
    let drafts = index
        .snapshot(&crate::index::Search::test("Drafts", 7, "filter", "marker"))
        .await
        .unwrap();
    let stale = index.worker_view();
    index.invalidate(vec!["Drafts".into()]).await.unwrap();
    let page = index
        .page(
            &crate::index::Search::test("Drafts", 7, "filter", "marker"),
            drafts,
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].uid, 999);
    assert_eq!(
        index
            .prepare_folder("Drafts".into(), 7, 1001, 3)
            .await
            .unwrap(),
        499
    );
    assert_eq!(
        index.fresh_boundary("Drafts".into(), 7).await.unwrap(),
        1000
    );
    assert_eq!(
        index.known("INBOX".into(), 7, 1, 1000).await.unwrap(),
        vec![999]
    );
    assert_eq!(
        stale.put("Drafts".into(), 7, document(998, "stale")).await,
        Err(MailError::IndexUnavailable)
    );
    assert_eq!(
        stale.failed("Drafts".into(), 7, 998, None).await,
        Err(MailError::IndexUnavailable)
    );
    assert_eq!(
        stale.finish_range("Drafts".into(), 7, 1, 499, vec![]).await,
        Err(MailError::IndexUnavailable)
    );
    let fresh = index.worker_view();
    fresh
        .put("Drafts".into(), 7, document(1001, "arrival"))
        .await
        .unwrap();
    fresh
        .finish_fresh_range("Drafts".into(), 7, 1001, 1001, vec![1001])
        .await
        .unwrap();
    assert_eq!(
        index
            .prepare_folder("Drafts".into(), 7, 1001, 3)
            .await
            .unwrap(),
        499
    );
    assert_eq!(
        index.fresh_boundary("Drafts".into(), 7).await.unwrap(),
        1001
    );
    // Reconciliation removes absent UIDs without discarding unrelated text.
    fresh
        .finish_range("Drafts".into(), 7, 500, 1000, vec![])
        .await
        .unwrap();
    assert_eq!(
        index.known("Drafts".into(), 7, 1, 1001).await.unwrap(),
        vec![1001]
    );
}

#[tokio::test]
async fn status_writer_waits_and_failures_do_not_block_database_work() {
    let root = tempfile::tempdir().unwrap();
    let config = configuration(root.path());
    let index = Index::open(config.clone(), "owner".into()).await.unwrap();
    index.prepare_folder("INBOX".into(), 7, 1, 1).await.unwrap();
    let held = index.status_gate.clone().acquire_owned().await.unwrap();
    let publish = tokio::spawn({
        let index = index.clone();
        async move { index.publish_status(false).await }
    });
    tokio::task::yield_now().await;
    tokio::time::timeout(
        Duration::from_secs(1),
        index.put("INBOX".into(), 7, document(1, "marker")),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(!publish.is_finished());
    drop(held);
    publish.await.unwrap().unwrap();
    std::fs::remove_file(&config.status_file).unwrap();
    std::fs::create_dir(&config.status_file).unwrap();
    assert_eq!(
        index.publish_status(true).await,
        Err(MailError::IndexUnavailable)
    );
    assert_eq!(index.known("INBOX".into(), 7, 1, 1).await.unwrap(), vec![1]);
}

#[tokio::test]
async fn weighted_relevance_prefers_subject_and_shows_body_for_header_hits() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    index.prepare_folder("INBOX".into(), 1, 4, 4).await.unwrap();
    for (uid, subject, body, received_at) in [
        (1, "Orchid", "garden", Some(100)),
        (2, "Garden", "orchid", Some(300)),
        (3, "Garden", "orchid", Some(200)),
        (4, "Garden", "orchid", None),
    ] {
        let mut d = document(uid, body);
        d.subject = subject.into();
        d.received_at = received_at;
        index.put("INBOX".into(), 1, d).await.unwrap();
    }
    let mut search = Search::test("INBOX", 1, "digest", "orchid");
    for (sort, expected) in [
        (crate::mail::SearchSort::Relevance, [1, 2, 3, 4]),
        (crate::mail::SearchSort::ReceivedDesc, [2, 3, 1, 4]),
    ] {
        search.sort = sort;
        let id = index.snapshot(&search).await.unwrap();
        let page = index.page(&search, id, None, 10).await.unwrap();
        assert_eq!(
            page.items.iter().map(|item| item.uid).collect::<Vec<_>>(),
            expected
        );
        let snippets = index.snippets(&search, vec![1, 99, 2]).await.unwrap();
        assert_eq!(
            snippets,
            [Some("garden".into()), None, Some("orchid".into())]
        );
    }
}

#[tokio::test]
async fn browse_snapshot_survives_backfill_and_retry_beyond_the_text_result_cap() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(
        IndexConfig {
            max_results: 2,
            ..configuration(root.path())
        },
        "owner".into(),
    )
    .await
    .unwrap();
    index.prepare_folder("INBOX".into(), 1, 7, 7).await.unwrap();
    for uid in [1, 2, 4, 7] {
        index
            .put("INBOX".into(), 1, document(uid, "needle"))
            .await
            .unwrap();
    }
    index.failed("INBOX".into(), 1, 5, None).await.unwrap();
    let mut search = Search::test("INBOX", 1, "digest", "needle");
    assert_eq!(
        index.snapshot(&search).await.unwrap_err(),
        MailError::SearchTooBroad
    );
    search.query = None;
    search.sort = crate::mail::SearchSort::ReceivedDesc;
    let id = index.snapshot(&search).await.unwrap();
    let first = index.page(&search, id, None, 1).await.unwrap();
    assert_eq!(first.items[0].uid, 7);
    assert!(first.more);
    for uid in [5, 6] {
        index
            .put("INBOX".into(), 1, document(uid, "needle"))
            .await
            .unwrap();
    }
    let next = index
        .page(&search, id, Some(first.items[0].position), 10)
        .await
        .unwrap();
    assert_eq!(
        next.items.iter().map(|i| i.uid).collect::<Vec<_>>(),
        [5, 4, 2, 1]
    );
    assert!(!next.more);
    assert_eq!(next.coverage.failed, 1);
}

#[tokio::test]
async fn coverage_counts_follow_retries_removal_and_generation_changes() {
    let root = tempfile::tempdir().unwrap();
    let index = Index::open(configuration(root.path()), "owner".into())
        .await
        .unwrap();
    for folder in ["INBOX", "Sent"] {
        index.prepare_folder(folder.into(), 1, 2, 2).await.unwrap();
        let mut d = document(1, "partial");
        d.truncated = true;
        index.put(folder.into(), 1, d).await.unwrap();
        index.failed(folder.into(), 1, 2, None).await.unwrap();
    }
    let counts = || {
        index.run(|db, c| {
            let status = coverage(db, c, None, false)?;
            Ok((status.indexed, status.truncated, status.failed))
        })
    };
    assert_eq!(counts().await.unwrap(), (2, 2, 2));
    index.failed("INBOX".into(), 1, 1, None).await.unwrap();
    assert_eq!(counts().await.unwrap(), (1, 1, 3));
    index
        .put("INBOX".into(), 1, document(1, "recovered"))
        .await
        .unwrap();
    index
        .finish_range("INBOX".into(), 1, 1, 2, vec![1])
        .await
        .unwrap();
    assert_eq!(counts().await.unwrap(), (2, 1, 1));
    index.prepare_folder("Sent".into(), 2, 0, 0).await.unwrap();
    assert_eq!(counts().await.unwrap(), (1, 0, 0));
}

#[tokio::test]
async fn incomplete_extraction_backoff_survives_restart_and_resets_on_upgrade_or_success() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = configuration(dir.path());
    config.bridge_version = Some("v1.0.0".into());
    let mut index = Index::open(config.clone(), "owner".into()).await.unwrap();
    index.prepare_folder("INBOX".into(), 1, 1, 1).await.unwrap();
    let known = |index: Arc<Index>| async move {
        !index
            .known("INBOX".into(), 1, 1, 1)
            .await
            .unwrap()
            .is_empty()
    };
    let age = |index: Arc<Index>, seconds: i64| async move {
        index
            .run(move |db, _| {
                db.execute("UPDATE documents SET failed_at=?", [now() - seconds])
                    .map_err(sql_error)?;
                Ok(())
            })
            .await
            .unwrap()
    };
    for (step, delay) in [300, 1800, 7200, 86400, 86400].into_iter().enumerate() {
        let header = (step == 0).then(|| crate::mail::Envelope {
            subject: Some("Recovery".into()),
            ..Default::default()
        });
        index
            .incomplete("INBOX".into(), 1, 1, None, header)
            .await
            .unwrap();
        drop(index);
        index = Index::open(config.clone(), "owner".into()).await.unwrap();
        age(index.clone(), delay - 30).await;
        assert!(known(index.clone()).await);
        age(index.clone(), delay + 1).await;
        assert!(!known(index.clone()).await);
    }
    let search = Search::test("INBOX", 1, "filter", "Recovery");
    let id = index.snapshot(&search).await.unwrap();
    let page = index.page(&search, id, None, 10).await.unwrap();
    assert_eq!(
        (
            page.items.len(),
            page.coverage.header_only,
            page.coverage.failed
        ),
        (1, 1, 0)
    );
    age(index.clone(), 0).await;
    assert!(known(index.clone()).await);
    drop(index);
    config.bridge_version = Some("v1.1.0".into());
    let index = Index::open(config, "owner".into()).await.unwrap();
    assert!(!known(index.clone()).await);
    index.failed("INBOX".into(), 1, 1, None).await.unwrap();
    assert!(known(index.clone()).await);
    age(index.clone(), 301).await;
    assert!(!known(index.clone()).await);
    index.failed("INBOX".into(), 1, 1, None).await.unwrap();
    index
        .put("INBOX".into(), 1, document(1, "Recovered"))
        .await
        .unwrap();
    let counts = index
        .run(|db, c| coverage(db, c, None, false))
        .await
        .unwrap();
    assert_eq!(
        (counts.indexed, counts.header_only, counts.failed),
        (1, 0, 0)
    );
    index.failed("INBOX".into(), 1, 1, None).await.unwrap();
    age(index.clone(), 301).await;
    assert!(!known(index).await);
}
