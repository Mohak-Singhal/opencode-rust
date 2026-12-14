//! Artifact error mapping and generated-type payload decoding tests.

use oc_server::ApiError;
use oc_server::generated::{
    ArtifactContent, ArtifactContentSource, ArtifactCreateInput, ArtifactProvider,
    ArtifactVisibility,
};
use serde_json::json;

use crate::backend::helpers::artifact_error;
use crate::util::from_json;

// `handlers/artifact.ts` `mapCommon`: each typed artifact failure as the routes report it.
#[test]
fn artifact_error_maps_to_protocol_tags() {
    use oc_core::artifact::Error as E;
    let disabled = artifact_error(E::Disabled);
    assert_eq!(disabled.tag(), Some("ForbiddenError"));
    assert_eq!(disabled.status().as_u16(), 403);

    let missing = artifact_error(E::NotFound("art_1".into()));
    assert_eq!(missing.tag(), Some("ArtifactNotFoundError"));
    assert_eq!(missing.body()["artifactID"], "art_1");
    assert_eq!(missing.status().as_u16(), 404);

    let no_provider = artifact_error(E::ProviderNotFound("s3".into()));
    assert_eq!(no_provider.tag(), Some("ProviderNotFoundError"));
    assert_eq!(no_provider.body()["providerID"], "s3");
    assert_eq!(no_provider.status().as_u16(), 404);

    let invalid = artifact_error(E::Invalid {
        reason: "nope".into(),
        field: Some("provider"),
    });
    assert_eq!(invalid.tag(), Some("InvalidRequestError"));
    assert_eq!(invalid.body()["kind"], "artifact_invalid");
    assert_eq!(invalid.body()["field"], "provider");
    assert_eq!(invalid.status().as_u16(), 400);

    let provider = artifact_error(E::Provider {
        provider_id: "cloudflare".into(),
        message: Some("down".into()),
    });
    assert_eq!(provider.tag(), Some("ServiceUnavailableError"));
    assert_eq!(provider.body()["service"], "cloudflare");
    assert_eq!(provider.status().as_u16(), 503);

    let session = artifact_error(E::SessionNotFound("ses_1".into()));
    assert_eq!(session.tag(), Some("SessionNotFoundError"));

    let file = artifact_error(E::FileMissing {
        artifact_id: "art_1".into(),
        path: "missing.js".into(),
    });
    assert_eq!(file.tag(), Some("FileNotFoundError"));
    assert_eq!(file.body()["path"], "missing.js");

    assert!(matches!(
        artifact_error(E::Defect("boom".into())),
        ApiError::Defect(_)
    ));
}

// The providers op encodes through the generated `ArtifactProvider` type: audiences and
// defaultAudience are required there, so the core payload must carry them (op-1 fix).
#[test]
fn artifact_providers_payload_decodes_into_generated_provider() {
    let payload = json!({
        "id": "local",
        "name": "Local",
        "capabilities": ["static"],
        "audiences": ["local"],
        "defaultAudience": "local",
        "default": true
    });
    let decoded: ArtifactProvider = from_json(payload.clone()).unwrap();
    assert_eq!(decoded.default_audience, ArtifactVisibility::Local);
    assert_eq!(decoded.audiences, vec![ArtifactVisibility::Local]);
    // The pre-fix payload (no audiences) no longer has to decode — it must fail loudly
    // instead of silently dropping the fields.
    let legacy = json!({
        "id": "local",
        "name": "Local",
        "capabilities": ["static"],
        "default": true
    });
    assert!(from_json::<ArtifactProvider>(legacy).is_err());
}

// The get op encodes `Artifact.Content`: omitted and source ride along (op-4 fix).
#[test]
fn artifact_content_payload_decodes_with_omitted_and_source() {
    let payload = json!({
        "info": {
            "id": "art_1",
            "provider": "local",
            "title": "Report",
            "entry": "index.html",
            "url": "/api/experimental/artifacts/art_1/view/",
            "visibility": "local",
            "time": { "created": 100, "updated": 200 }
        },
        "files": { "index.html": "<h1>v1</h1>" },
        "omitted": { "data.json": 66560 },
        "source": "snapshot"
    });
    let decoded: ArtifactContent = from_json(payload).unwrap();
    assert_eq!(decoded.info.visibility, Some(ArtifactVisibility::Local));
    assert_eq!(decoded.source, ArtifactContentSource::Snapshot);
    assert_eq!(decoded.omitted.get("data.json"), Some(&66560.0));
}

// Create requests carry visibility through to the core input (backend wiring).
#[test]
fn artifact_create_input_carries_visibility() {
    let payload = json!({
        "title": "Shared",
        "files": { "index.html": "<p>x</p>" },
        "provider": "s3",
        "visibility": "public"
    });
    let decoded: ArtifactCreateInput = from_json(payload).unwrap();
    assert_eq!(decoded.visibility, Some(ArtifactVisibility::Public));
    assert_eq!(decoded.provider.as_deref(), Some("s3"));
}
