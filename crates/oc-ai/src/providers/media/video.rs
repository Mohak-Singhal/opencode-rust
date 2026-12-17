//! Video entrypoints of the native provider packages.

use super::{Result, key_disabled, options, standard, take_rest};
use crate::json::Object;
use crate::providers::{PREFIX, Settings};
use crate::route::auth;
use crate::route::media::Deployment;
use crate::video::VideoModel;

/// Build video models for the native provider video entrypoints.
pub fn video_model(package: &str, model_id: &str, settings: &Object) -> Option<Result<VideoModel>> {
    let name = package.strip_prefix(PREFIX)?;
    let mut s = Settings::new(settings);
    Some(match name {
        "xai/videos" => video_simple(model_id, &mut s, &["XAI_API_KEY"], crate::video::xai::model),
        "meta/videos" => video_simple(
            model_id,
            &mut s,
            &["META_API_KEY"],
            crate::video::meta::model,
        ),
        "minimax/videos" => video_simple(
            model_id,
            &mut s,
            &["MINIMAX_API_KEY"],
            crate::video::minimax::model,
        ),
        "volcengine/videos" => video_simple(
            model_id,
            &mut s,
            &["ARK_API_KEY"],
            crate::video::seedance::volcengine_model,
        ),
        "byteplus/videos" => video_simple(
            model_id,
            &mut s,
            &["BYTEPLUS_API_KEY"],
            crate::video::seedance::byteplus_model,
        ),
        "openrouter/videos" => video_simple(
            model_id,
            &mut s,
            &["OPENROUTER_API_KEY"],
            crate::video::openrouter::model,
        ),
        "google/videos" => google_video(model_id, &mut s),
        _ => return None,
    })
}

fn video_simple(
    model_id: &str,
    s: &mut Settings,
    env: &[&str],
    build: fn(&str, &Deployment, Option<Object>) -> VideoModel,
) -> Result<VideoModel> {
    // apiKey: false disables auth instead of falling back to an environment key.
    let keyless = key_disabled(s);
    let deployment = if keyless {
        Deployment::new(auth::none(), s.string("baseURL"), s.headers(), s.body())
    } else {
        standard(s, env, None)
    };
    let po = options(std::mem::replace(s, Settings::new(&Object::new())));
    Ok(build(model_id, &deployment, po))
}

fn google_video(model_id: &str, s: &mut Settings) -> Result<VideoModel> {
    let keyless = key_disabled(s);
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let headers = s.headers();
    let body = s.body();
    let auth = if keyless {
        auth::none()
    } else {
        let credential =
            crate::route::auth::key_credential(api_key, crate::providers::GOOGLE_API_KEY_ENV);
        auth::header("x-goog-api-key", credential)
    };
    let deployment = Deployment::new(auth, base, headers, body);
    Ok(crate::video::google_interactions::model(
        model_id,
        &deployment,
        Some(take_rest(s)),
    ))
}
