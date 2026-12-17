//! Direct generation endpoints (`experimental.generate.*`) and generated media lookup.

use oc_server::generated::{
    ExperimentalGenerateDecisionsRequest, ExperimentalGenerateImageRequest,
    ExperimentalGenerateSpeechRequest, ExperimentalGenerateTextRequest,
    ExperimentalGenerateTranscriptionRequest, ExperimentalGenerateVideoCreateRequest,
    ExperimentalGenerateVideoGetRequest, ExperimentalMediaGetRequest, GenerateDecisionsResponse,
    GenerateImageResponse, GenerateTextResponse, GenerateTranscriptionResponse,
    GenerateVideoCreateResponse, GenerateVideoGetResponse, VideoNotFoundErrorEncoded,
};
use oc_server::{ApiError, RequestContext};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::{defect, from_json};

use super::helpers::generate_error;
use super::unavailable;

impl Engine {
    pub(super) async fn experimental_generate_text_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateTextRequest,
    ) -> Result<GenerateTextResponse, ApiError> {
        // Runs at the location whose directory is the global config directory, with what its plugins loaded so far.
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let model = req.body.model.map(crate::util::core_model_ref);
        match runner
            .generate_text(&directory, &req.body.prompt, model)
            .await
        {
            Ok(text) => from_json(json!({"data": {"text": text}})),
            Err(e) => Err(generate_error(e)),
        }
    }

    pub(super) async fn experimental_generate_image_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateImageRequest,
    ) -> Result<GenerateImageResponse, ApiError> {
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        match runner.generate_image(&directory, &body).await {
            Ok(data) => from_json(json!({ "data": data })),
            Err(e) => Err(generate_error(e)),
        }
    }

    pub(super) async fn experimental_generate_decisions_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateDecisionsRequest,
    ) -> Result<GenerateDecisionsResponse, ApiError> {
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let questions =
            serde_json::to_value(&req.body.questions).map_err(|e| defect(e.to_string()))?;
        let names: Vec<&str> = questions
            .as_array()
            .map(|q| {
                q.iter()
                    .filter_map(|q| q.get("name").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let unique: std::collections::HashSet<&str> = names.iter().copied().collect();
        if unique.len() != names.len() {
            return Err(
                ApiError::invalid_request("Decision question names must be unique")
                    .with_field("questions"),
            );
        }
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        match runner.generate_decisions(&directory, &body).await {
            Ok(data) => from_json(json!({ "data": data })),
            Err(e) => Err(generate_error(e)),
        }
    }

    pub(super) async fn experimental_generate_speech_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateSpeechRequest,
    ) -> Result<bytes::Bytes, ApiError> {
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        match runner.generate_speech(&directory, &body).await {
            Ok((_mime, bytes)) => Ok(bytes::Bytes::from(bytes)),
            Err(e) => Err(generate_error(e)),
        }
    }

    pub(super) async fn experimental_generate_transcription_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateTranscriptionRequest,
    ) -> Result<GenerateTranscriptionResponse, ApiError> {
        let directory = self.app.global.config.display().to_string();
        self.locations.get(&directory).await?;
        let Some(runner) = &self.runner else {
            return Err(unavailable("generate"));
        };
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        match runner.generate_transcription(&directory, &body).await {
            Ok(data) => from_json(json!({ "data": data })),
            Err(e) => Err(generate_error(e)),
        }
    }

    pub(super) async fn experimental_media_get_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalMediaGetRequest,
    ) -> Result<oc_server::MediaBlob, ApiError> {
        let blob = self
            .app
            .db
            .with(|c| oc_storage::stored::read_blob(c, &req.hash))
            .map_err(defect)?;
        match blob {
            Some((mime, data)) => Ok(oc_server::MediaBlob {
                mime,
                data: data.into(),
            }),
            None => Err(ApiError::file_not_found_message(
                format!("/api/experimental/media/{}", req.hash),
                format!("Media blob not found: {}", req.hash),
            )),
        }
    }

    pub(super) async fn experimental_generate_video_create_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateVideoCreateRequest,
    ) -> Result<GenerateVideoCreateResponse, ApiError> {
        // A standalone API-only backend cannot submit provider jobs. An explicit per-location
        // `experimental.video_generate: false` remains authoritative when a runner is installed.
        let Some(runner) = &self.runner else {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        };
        let directory = self.app.global.config.display().to_string();
        let location = self.locations.get(&directory).await?;
        if matches!(
            oc_config::fold::video_generate(&location.location.entries),
            Some(oc_config::schema::VideoGenerate::Enabled(false))
        ) {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        }
        let body = serde_json::to_value(&req.body).map_err(|e| defect(e.to_string()))?;
        let result = runner
            .generate_video_start(&directory, &body)
            .await
            .map_err(generate_error)?;
        from_json(json!({ "data": result }))
    }

    pub(super) async fn experimental_generate_video_get_inherent(
        &self,
        _ctx: &RequestContext,
        req: ExperimentalGenerateVideoGetRequest,
    ) -> Result<GenerateVideoGetResponse, ApiError> {
        let Some(runner) = &self.runner else {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        };
        let directory = self.app.global.config.display().to_string();
        let location = self.locations.get(&directory).await?;
        if matches!(
            oc_config::fold::video_generate(&location.location.entries),
            Some(oc_config::schema::VideoGenerate::Enabled(false))
        ) {
            return Err(ApiError::forbidden(crate::automations::VIDEO_DISABLED));
        }
        let job = runner
            .generate_video_get(&req.id)
            .map_err(|e| defect(e.to_string()))?
            .ok_or_else(|| {
                ApiError::typed(VideoNotFoundErrorEncoded {
                    video_id: req.id.clone(),
                    message: format!("Video not found: {}", req.id),
                    ..Default::default()
                })
            })?;
        from_json(json!({ "data": job }))
    }
}
