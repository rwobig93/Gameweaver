//! Reading small multipart uploads into memory, such as avatars and game images.

use axum::extract::{FromRequest, Multipart, Request};
use axum::http::header::CONTENT_LENGTH;

use crate::app::AppState;
use crate::error::ApiError;

/// Multipart framing allowed on top of the file limit.
pub const MULTIPART_OVERHEAD: u64 = 4096;

/// The content of the only field of a `multipart/form-data` body, which must be called `file`.
/// `too_large` is the answer when it has more than `limit` bytes, given before the body is read
/// when its declared length already shows it. The name and type sent with the file are ignored.
/// The route needs its own body limit and an entry in the multipart list of `auth/csrf.rs`.
pub async fn read_file(
    state: &AppState,
    request: Request,
    limit: u64,
    too_large: impl Fn() -> ApiError,
) -> Result<Vec<u8>, ApiError> {
    let declared = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|len| len > limit.saturating_add(MULTIPART_OVERHEAD)) {
        return Err(too_large());
    }
    let invalid = |message: &str| ApiError::Validation(message.to_owned());
    let mut multipart = Multipart::from_request(request, state)
        .await
        .map_err(|_| invalid("the body must be multipart/form-data"))?;
    let mut upload: Option<Vec<u8>> = None;
    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|_| invalid("invalid multipart body"))?
    {
        if field.name() != Some("file") || upload.is_some() {
            return Err(invalid("send one field named `file`"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = field
            .chunk()
            .await
            .map_err(|_| invalid("the upload was interrupted"))?
        {
            if (bytes.len() + chunk.len()) as u64 > limit {
                return Err(too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        upload = Some(bytes);
    }
    upload.ok_or_else(|| invalid("send the image in a field named `file`"))
}
