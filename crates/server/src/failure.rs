//! Error answers. They never contain details about our own systems.

use actix_web::http::StatusCode;
use actix_web::{HttpResponse, ResponseError};
use serde_json::json;

#[derive(Debug, thiserror::Error)]
#[error("{code}")]
pub struct Failure {
    status: StatusCode,
    code: &'static str,
}

pub type Answer = Result<HttpResponse, Failure>;

impl Failure {
    const fn new(status: StatusCode, code: &'static str) -> Self {
        Self { status, code }
    }

    pub const fn bad_request(code: &'static str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code)
    }

    pub const fn unavailable(code: &'static str) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, code)
    }

    pub const LOGIN_REQUIRED: Self = Self::new(StatusCode::UNAUTHORIZED, "login_required");
    pub const OWNER_ONLY: Self = Self::new(StatusCode::FORBIDDEN, "owner_only");
    pub const FOREIGN_ORIGIN: Self = Self::new(StatusCode::FORBIDDEN, "foreign_origin");
    pub const NOT_FOUND: Self = Self::new(StatusCode::NOT_FOUND, "not_found");
    pub const WRONG_PROTOCOL: Self = Self::new(StatusCode::UPGRADE_REQUIRED, "wrong_protocol");
    pub const LOGIN_SERVER: Self = Self::new(StatusCode::BAD_GATEWAY, "login_server");
}

impl ResponseError for Failure {
    fn status_code(&self) -> StatusCode {
        self.status
    }

    fn error_response(&self) -> HttpResponse {
        HttpResponse::build(self.status).json(json!({"error": self.code}))
    }
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        tracing::error!(%error, "Postgres");
        Self::unavailable("unavailable")
    }
}

impl From<redis::RedisError> for Failure {
    fn from(error: redis::RedisError) -> Self {
        tracing::error!(%error, "Redis");
        Self::unavailable("unavailable")
    }
}
