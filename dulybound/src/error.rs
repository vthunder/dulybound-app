//! Error types that render as HTTP responses: [`AppError`] for pages (plain
//! text), [`ApiError`] for the JSON endpoints (`{ "error": … }`).

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("Not found")]
    NotFound,
    /// No session, on an endpoint that answers JSON. (Pages redirect to
    /// `/sign-in` instead of raising this.)
    #[error("Not signed in")]
    NotAuthenticated,
    /// Signed in, but the request is not allowed: a missing or wrong CSRF
    /// value, or an identity that is not the caller's.
    #[error("Forbidden")]
    Forbidden,
    /// The sign-in presentation did not verify. The detail is logged.
    #[error("The sign-in could not be verified.")]
    InvalidPresentation(String),
    /// The message is shown to the caller.
    #[error("{0}")]
    BadRequest(String),
    #[error("Too many requests")]
    TooManyRequests,
    /// Something this server depends on could not be reached. The message
    /// is shown to the caller.
    #[error("{0}")]
    Unavailable(String),
    #[error("Internal error")]
    Internal(String),
}

impl AppError {
    fn status(&self) -> StatusCode {
        match self {
            AppError::NotFound => StatusCode::NOT_FOUND,
            AppError::NotAuthenticated => StatusCode::UNAUTHORIZED,
            AppError::Forbidden => StatusCode::FORBIDDEN,
            AppError::InvalidPresentation(_) | AppError::BadRequest(_) => StatusCode::BAD_REQUEST,
            AppError::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
            AppError::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            AppError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The detail goes to the log, not to the visitor.
    fn log(&self) {
        match self {
            AppError::Internal(detail) => tracing::error!("{detail}"),
            AppError::InvalidPresentation(detail) => tracing::info!("sign-in refused: {detail}"),
            _ => {}
        }
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::Internal(e.to_string())
    }
}

impl From<rusqlite::Error> for AppError {
    fn from(e: rusqlite::Error) -> Self {
        AppError::Internal(format!("db: {}", e))
    }
}

impl From<minijinja::Error> for AppError {
    fn from(e: minijinja::Error) -> Self {
        // `{:#}` adds the template name and line.
        AppError::Internal(format!("template: {:#}", e))
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        self.log();
        (self.status(), self.to_string()).into_response()
    }
}

/// An [`AppError`] answered as JSON.
#[derive(Debug)]
pub struct ApiError(pub AppError);

impl<E: Into<AppError>> From<E> for ApiError {
    fn from(e: E) -> Self {
        ApiError(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        self.0.log();
        (self.0.status(), Json(serde_json::json!({ "error": self.0.to_string() }))).into_response()
    }
}
