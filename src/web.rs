//! Embedded admin UI (`web/`), served with a strict CSP.
use crate::util::ApiError;
use axum::http::{header, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

#[derive(rust_embed::RustEmbed)]
#[folder = "web/"]
struct Assets;

const CSP: &str = "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'self'";

pub async fn static_handler(uri: Uri) -> Response {
    let path = uri.path();
    if path.starts_with("/api/") {
        return ApiError::not_found().into_response();
    }
    let p = path.trim_start_matches('/');
    let p = if p.is_empty() { "index.html" } else { p };
    if p.split('/').any(|seg| seg == ".." || seg.starts_with('.')) {
        return (StatusCode::NOT_FOUND, "Not found").into_response();
    }
    match Assets::get(p) {
        Some(f) => {
            let mime = f.metadata.mimetype().to_string();
            let mut res = Response::new(axum::body::Body::from(f.data.into_owned()));
            let h = res.headers_mut();
            if let Ok(v) = HeaderValue::from_str(&mime) {
                h.insert(header::CONTENT_TYPE, v);
            }
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            h.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
            res
        }
        None => (StatusCode::NOT_FOUND, [(header::CONTENT_SECURITY_POLICY, CSP)], "Not found").into_response(),
    }
}
