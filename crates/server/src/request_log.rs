//! One log line per request, and checks that apply to all of them.

use std::time::Instant;

use actix_web::body::{BoxBody, MessageBody};
use actix_web::dev::{ServiceRequest, ServiceResponse};
use actix_web::http::Method;
use actix_web::http::header::{HeaderName, HeaderValue};
use actix_web::middleware::Next;
use actix_web::{Error, HttpMessage, HttpRequest, ResponseError};
use uuid::Uuid;

use crate::app::Shared;
use crate::failure::Failure;
use crate::ws::is_own_origin;

#[derive(Clone, Copy)]
pub struct RequestId(Uuid);

impl RequestId {
    pub fn of(request: &HttpRequest) -> Uuid {
        let id = request.extensions().get::<Self>().map(|id| id.0);
        id.unwrap_or_default()
    }
}

pub async fn middleware(
    request: ServiceRequest,
    next: Next<impl MessageBody + 'static>,
) -> Result<ServiceResponse<BoxBody>, Error> {
    let start = Instant::now();
    let request_id = Uuid::new_v4();
    request.extensions_mut().insert(RequestId(request_id));
    let app = request
        .app_data::<Shared>()
        .expect("the app is set")
        .clone();

    // R18: other sites cannot make a browser change something here.
    let changes_something = !matches!(*request.method(), Method::GET | Method::HEAD);
    let mut response = if changes_something && !is_own_origin(&app, request.request()) {
        request.into_response(Failure::FOREIGN_ORIGIN.error_response())
    } else {
        // Errors of handlers are already responses here.
        next.call(request).await?.map_into_boxed_body()
    };
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        // Links to rooms contain a token.
        ("referrer-policy", "no-referrer"),
        ("cache-control", "no-store"),
    ] {
        let name = HeaderName::from_static(name);
        let headers = response.headers_mut();
        headers.insert(name, HeaderValue::from_static(value));
    }

    // Only the pattern of the path and the room ID. The rest can have secrets.
    let request = response.request();
    let room_id = request.match_info().get("id");
    let room_id = room_id.and_then(|id| id.parse::<Uuid>().ok());
    tracing::info!(
        %request_id,
        room_id = room_id.map(tracing::field::display),
        method = %request.method(),
        route = request.match_pattern(),
        status = response.status().as_u16(),
        duration_ms = start.elapsed().as_millis() as u64,
        "request"
    );
    Ok(response)
}
