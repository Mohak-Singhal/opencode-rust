use super::*;

#[tokio::test]
async fn artifact_service_disabled_location_refuses() {
    let setup = setup(false).await;
    let service = Service::new(&setup.app, &setup.location);
    assert!(!service.enabled());
    assert!(matches!(
        service.list(None, None).unwrap_err(),
        Error::Disabled
    ));
}

#[tokio::test]
async fn artifact_service_update_carries_over_omitted_files() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let big = "x".repeat(65 * 1024);
    let created = service
        .create(CreateInput {
            title: "Large".into(),
            files: vec![
                ("index.html".into(), b"<h1>v1</h1>".to_vec()),
                ("data.json".into(), big.into_bytes()),
            ],
            ..Default::default()
        })
        .await
        .unwrap();
    let read = service.get(&created.id).await.unwrap();
    assert_eq!(read["omitted"]["data.json"], 65 * 1024);
    service
        .update(
            &created.id,
            UpdateInput {
                files: files(&[("index.html", "<h1>v2</h1>")]),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let on_disk = std::fs::read(
        setup
            .app
            .global
            .data
            .join("artifacts")
            .join(&created.id)
            .join("data.json"),
    )
    .unwrap();
    assert_eq!(on_disk.len(), 65 * 1024);
    service
        .update(
            &created.id,
            UpdateInput {
                files: files(&[("index.html", "<h1>v3</h1>")]),
                complete: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(
        !setup
            .app
            .global
            .data
            .join("artifacts")
            .join(&created.id)
            .join("data.json")
            .exists()
    );
}

#[tokio::test]
async fn artifact_service_manifest_assets_layout() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let refused = service
        .create(CreateInput {
            title: "App".into(),
            files: files(&[
                ("artifact.json", r#"{"assets":"dist","server":"server.js"}"#),
                ("dist/index.html", "<h1>App</h1>"),
                ("server.js", "export default {}"),
            ]),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(matches!(refused, Error::Invalid { .. }), "{refused:?}");
    let created = service
        .create(CreateInput {
            title: "App".into(),
            files: files(&[
                ("artifact.json", r#"{"assets":"dist"}"#),
                ("dist/index.html", "<h1>App</h1>"),
                ("dist/app.js", "console.log(1)"),
                ("src/secret.ts", "stays"),
            ]),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(created.entry, "index.html");
    let served = service.read_local_file(&created.id, None).unwrap();
    assert_eq!(served.bytes, b"<h1>App</h1>");
    let asset = service
        .read_local_file(&created.id, Some("app.js"))
        .unwrap();
    assert_eq!(asset.bytes, b"console.log(1)");
    assert!(
        !setup
            .app
            .global
            .data
            .join("artifacts")
            .join(&created.id)
            .join("src")
            .exists()
    );
    let content = service.get(&created.id).await.unwrap();
    assert_eq!(content["files"]["dist/index.html"], "<h1>App</h1>");
    assert!(content["files"].get("src/secret.ts").is_none());
}

#[tokio::test]
async fn artifact_service_remove_missing_provider_keeps_record() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let mut row = test_row("ghost");
    row.project_id = setup.location.project.id.clone();
    row.directory = setup.location.key.clone();
    insert_row(&setup.app.db, &row).unwrap();
    let error = service.remove(&row.id).await.unwrap_err();
    assert!(matches!(error, Error::ProviderNotFound(_)), "{error:?}");
    assert!(service.info(&row.id).is_ok());
    let error = service
        .update(
            &row.id,
            UpdateInput {
                files: files(&[("index.html", "x")]),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::ProviderNotFound(_)), "{error:?}");
}

#[tokio::test]
async fn artifact_service_destination_pinned_refuses_update() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let mut row = test_row("local");
    row.project_id = setup.location.project.id.clone();
    row.directory = setup.location.key.clone();
    row.destination = Some("elsewhere".into());
    insert_row(&setup.app.db, &row).unwrap();
    let error = service
        .update(
            &row.id,
            UpdateInput {
                files: files(&[("index.html", "x")]),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Invalid { .. }), "{error:?}");
    assert!(
        error
            .message()
            .contains("was published to elsewhere, but provider local now publishes to local")
    );
    let error = service.remove(&row.id).await.unwrap_err();
    assert!(matches!(error, Error::Invalid { .. }), "{error:?}");
    assert!(service.info(&row.id).is_ok());
}

#[tokio::test]
async fn artifact_service_concurrent_updates_do_not_race() {
    let setup = setup(true).await;
    let app = setup.app.clone();
    let location = Arc::new(setup.location);
    let service = Service::new(&app, &location);
    let created = service
        .create(CreateInput {
            title: "Race".into(),
            files: files(&[("index.html", "<h1>v0</h1>")]),
            ..Default::default()
        })
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for i in 0..16 {
        let app = app.clone();
        let location = location.clone();
        let id = created.id.clone();
        tasks.push(tokio::spawn(async move {
            let service = Service::new(&app, &location);
            service
                .update(
                    &id,
                    UpdateInput {
                        title: Some(format!("Revision {i}")),
                        files: vec![
                            ("index.html".into(), format!("<h1>v{i}</h1>").into_bytes()),
                            (format!("assets/{i}.txt"), vec![b'x'; 256 * 1024]),
                        ],
                        ..Default::default()
                    },
                )
                .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    let service = Service::new(&app, &location);
    let content = service.get(&created.id).await.unwrap();
    assert!(
        content["files"]["index.html"]
            .as_str()
            .unwrap()
            .starts_with("<h1>v")
    );
}

#[tokio::test]
async fn artifact_service_providers_payload_shape() {
    let setup = setup(true).await;
    let service = Service::new(&setup.app, &setup.location);
    let providers = service.providers().await.unwrap();
    assert_eq!(providers.len(), 1);
    let local = &providers[0];
    assert_eq!(local["id"], "local");
    assert_eq!(local["audiences"], json!(["local"]));
    assert_eq!(local["defaultAudience"], "local");
    assert_eq!(local["default"], true);
}
