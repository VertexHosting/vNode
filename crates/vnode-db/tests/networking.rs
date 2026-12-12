use vnode_db::{
    DatabaseDriver, connect,
    repositories::{instances::CreateInput, networking::Entry},
};

#[tokio::test]
async fn network_claim_conflicts_rollback_and_instance_deletion_releases_claims() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("vnode.sqlite");
    let db = connect(DatabaseDriver::Turso, database.to_str().unwrap())
        .await
        .unwrap();
    db.migrations.migrate().await.unwrap();

    let mut owners = Vec::new();
    for id in ["one", "two"] {
        db.instances
            .create(CreateInput {
                id: id.into(),
                incus_name: format!("vnode-{id}"),
                name: None,
                installation: None,
                networking: None,
            })
            .await
            .unwrap();
        owners.push(Entry {
            id: format!("port:{id}:game"),
            kind: "port".into(),
            instance_id: Some(id.into()),
            state: "pending".into(),
            data: "{}".into(),
        });
    }
    let overlapping = "port:tcp:192.0.2.1:25565".to_owned();
    let extra = "port:tcp:192.0.2.1:25566".to_owned();
    assert!(
        db.networking
            .insert(&owners[0], std::slice::from_ref(&overlapping))
            .await
            .unwrap()
    );
    assert!(
        !db.networking
            .insert(&owners[1], &[extra.clone(), overlapping.clone()])
            .await
            .unwrap()
    );
    assert!(db.networking.get(&owners[1].id).await.unwrap().is_none());
    assert_eq!(
        db.networking.claimed().await.unwrap(),
        std::slice::from_ref(&overlapping)
    );
    db.instances.delete("one").await.unwrap();
    assert!(db.networking.claimed().await.unwrap().is_empty());
    assert!(
        db.networking
            .insert(&owners[1], &[extra, overlapping])
            .await
            .unwrap()
    );
}
