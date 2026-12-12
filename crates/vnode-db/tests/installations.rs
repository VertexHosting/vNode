use vnode_db::{
    DatabaseDriver, connect,
    repositories::{
        installations::{InstallConfig, QueueResult},
        instances::{CreateInput, ProvisioningStatus},
    },
};

#[tokio::test]
async fn persists_assets_and_recovers_an_interrupted_installation() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("vnode.sqlite");
    let path = path.to_str().unwrap();
    let config = InstallConfig {
        instructions: "a".repeat(3 * 1024 * 1024),
        identifier: "dev.vertex.example".into(),
        version: "1.0.0".into(),
    };

    let db = connect(DatabaseDriver::Turso, path).await.unwrap();
    db.migrations.migrate().await.unwrap();
    db.instances
        .create(CreateInput {
            id: "instance".into(),
            incus_name: "vnode-instance".into(),
            name: None,
            installation: Some(("attempt-one".into(), config)),
            networking: None,
        })
        .await
        .unwrap();
    assert!(db.installations.queued(4).await.unwrap().is_empty());
    db.instances
        .finish_provisioning("instance", ProvisioningStatus::Ready)
        .await
        .unwrap();
    assert_eq!(db.installations.queued(4).await.unwrap(), ["instance"]);
    let job = db.installations.claim("instance").await.unwrap().unwrap();
    assert_eq!(job.instructions.len(), 3 * 1024 * 1024);
    assert_eq!(job.attempt, "attempt-one");
    assert!(matches!(
        db.installations
            .queue("instance", "competing", None)
            .await
            .unwrap(),
        QueueResult::Busy
    ));
    db.installations
        .output("instance", &job.attempt, "partial output", true)
        .await
        .unwrap();
    drop(db);

    let db = connect(DatabaseDriver::Turso, path).await.unwrap();
    db.installations.interrupt_running().await.unwrap();
    let status = db.installations.status("instance").await.unwrap().unwrap();
    assert_eq!(status.state, "interrupted");
    assert_eq!(status.output, "partial output");
    assert!(status.truncated);
    assert_eq!(status.identifier, "dev.vertex.example");
    assert_eq!(status.version, "1.0.0");
    assert!(matches!(
        db.installations
            .queue("instance", "attempt-two", None)
            .await
            .unwrap(),
        QueueResult::Queued
    ));
    let retry = db.installations.claim("instance").await.unwrap().unwrap();
    assert_eq!(retry.attempt, "attempt-two");
    assert_eq!(retry.instructions, job.instructions);
    db.installations
        .finish("instance", &retry.attempt, None)
        .await
        .unwrap();
    let status = db.installations.status("instance").await.unwrap().unwrap();
    assert_eq!(status.state, "succeeded");
    assert!(status.output.is_empty());
    db.instances.delete("instance").await.unwrap();
    assert!(db.installations.status("instance").await.unwrap().is_none());
}
