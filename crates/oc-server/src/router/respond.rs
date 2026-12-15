use super::*;

#[derive(Serialize)]
struct PublicRef<'a> {
    directory: &'a str,
}

#[derive(Serialize)]
struct LocationEnvelope<'a, T> {
    location: PublicRef<'a>,
    data: &'a T,
}

#[derive(Serialize)]
struct DataEnvelope<'a, T> {
    data: &'a T,
}

pub(crate) fn json<T: Serialize + ?Sized>(status: StatusCode, value: &T) -> Response {
    match crate::support::to_js_vec(value) {
        Ok(bytes) => {
            let mut res = (status, bytes).into_response();
            res.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            res
        }
        Err(e) => {
            ApiError::encode_failed(format!("failed to encode response: {e}")).into_response()
        }
    }
}

/// `{location:{directory}, data}`
pub(crate) fn location<T: Serialize>(ctx: &RequestContext, data: &T) -> Response {
    json(
        StatusCode::OK,
        &LocationEnvelope {
            location: PublicRef {
                directory: &ctx.location.directory,
            },
            data,
        },
    )
}

/// `{data}`
pub(crate) fn data<T: Serialize>(data: &T) -> Response {
    json(StatusCode::OK, &DataEnvelope { data })
}

/// The value as-is.
pub(crate) fn bare<T: Serialize>(data: &T) -> Response {
    json(StatusCode::OK, data)
}

/// `204`, empty body, no content-type.
pub(crate) fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}
