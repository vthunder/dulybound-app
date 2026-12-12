//! HTTP handlers.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{Html, IntoResponse, Response};

use crate::config::Config;
use crate::error::AppError;
use crate::screens::Screen;
use crate::store::Store;
use crate::views::Views;

pub struct AppState {
    pub config: Config,
    pub store: Store,
    pub views: Views,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(store: Store, config: Config) -> anyhow::Result<Self> {
        let views = Views::new(config.dev)?;
        Ok(Self { config, store, views })
    }
}

/// A canvas screen, rendered with its sample content.
pub async fn screen(state: Shared, screen: &'static Screen) -> Result<Html<String>, AppError> {
    Ok(Html(state.views.screen(screen, &state.config.origin)?))
}

pub async fn design_index(State(state): State<Shared>) -> Result<Html<String>, AppError> {
    Ok(Html(state.views.design_index(&state.config.origin)?))
}

pub async fn static_file(State(state): State<Shared>, Path(path): Path<String>) -> Result<Response, AppError> {
    let (content_type, bytes) = state.views.static_file(&path).ok_or(AppError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, content_type)], bytes).into_response())
}

/// 200 "ok" when the server is up and its database answers.
pub async fn healthz(State(state): State<Shared>) -> Result<&'static str, AppError> {
    state.store.ping()?;
    Ok("ok")
}

pub async fn not_found() -> AppError {
    AppError::NotFound
}
