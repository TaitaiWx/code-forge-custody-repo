use axum::{
    Router,
    http::header,
    response::{Html, IntoResponse, Response},
    routing::get,
};

use super::repository::RepositoryState;

const SPEC: &str = include_str!("../../../../../resources/api/openapi.json");
const PAGE: &str = include_str!("../../../../../resources/api/swagger.html");

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/openapi.json", get(spec))
        .route("/api/docs", get(page))
}

async fn spec() -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-cache"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        SPEC,
    )
        .into_response()
}

async fn page() -> Response {
    (
        [
            (header::CACHE_CONTROL, "no-cache"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
                 img-src 'self' data:; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'",
            ),
        ],
        Html(PAGE),
    )
        .into_response()
}
