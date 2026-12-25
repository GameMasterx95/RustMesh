//! Pieces shared by the game API and the console API.
use crate::AppState;
use axum::{
    Json,
    extract::{
        ConnectInfo, FromRequest, FromRequestParts, Path, Query, Request,
        rejection::{JsonRejection, PathRejection, QueryRejection},
    },
    http::{HeaderMap, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use rustmesh_core::Error;
use serde_json::json;
use std::net::SocketAddr;

pub type ApiResult<T> = Result<T, ApiError>;

pub struct ApiError(pub Error);

impl<E: Into<Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code) = match &self.0 {
            Error::Invalid { code, .. } => (StatusCode::BAD_REQUEST, *code),
            Error::Unauthorized { code, .. } => (StatusCode::UNAUTHORIZED, *code),
            Error::Forbidden { code, .. } => (StatusCode::FORBIDDEN, *code),
            Error::NotFound(_) => (StatusCode::NOT_FOUND, "not_found"),
            Error::Conflict { code, .. } => (StatusCode::CONFLICT, *code),
            Error::RateLimited { .. } => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            Error::Refused { code, .. } => (StatusCode::BAD_REQUEST, code.as_str()),
            Error::ScriptFailed => (StatusCode::INTERNAL_SERVER_ERROR, "script_error"),
            Error::Database(_) | Error::Cache(_) | Error::Internal(_) => {
                tracing::error!(error = %self.0, "request failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal")
            }
        };
        // Details of internal failures stay in the log.
        let message = if status.is_server_error() && code != "script_error" {
            "something went wrong on the server".to_owned()
        } else {
            self.0.to_string()
        };
        let mut res = (status, Json(json!({ "error": { "code": code, "message": message } })))
            .into_response();
        if let Error::RateLimited { retry_after } = self.0 {
            res.headers_mut().insert(header::RETRY_AFTER, retry_after.into());
        }
        res
    }
}

macro_rules! extractor {
    ($name:ident, $inner:ident, $rejection:ident, $trait:ident, $method:ident, $input:ty $(, $mode:ty)?) => {
        /// Same as axum's, but rejections use our error format.
        pub struct $name<T>(pub T);
        impl<T> $trait<AppState $(, $mode)?> for $name<T>
        where
            $inner<T>: $trait<AppState, Rejection = $rejection>,
        {
            type Rejection = ApiError;
            async fn $method(input: $input, state: &AppState) -> Result<Self, ApiError> {
                match <$inner<T> as $trait<AppState>>::$method(input, state).await {
                    Ok($inner(v)) => Ok(Self(v)),
                    Err(e) => Err(Error::invalid("invalid_request", e.body_text()).into()),
                }
            }
        }
    };
}
extractor!(Body, Json, JsonRejection, FromRequest, from_request, Request);
extractor!(Params, Path, PathRejection, FromRequestParts, from_request_parts, &mut Parts);
extractor!(Search, Query, QueryRejection, FromRequestParts, from_request_parts, &mut Parts);

pub struct ClientIp(pub String);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if state.trust_proxy
            // The last entry is the one our own proxy added; earlier ones can be forged.
            && let Some(ip) = parts
                .headers
                .get_all("x-forwarded-for")
                .iter()
                .next_back()
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit(',').next())
                .and_then(|v| v.trim().parse::<std::net::IpAddr>().ok())
        {
            return Ok(Self(ip.to_canonical().to_string()));
        }
        let ConnectInfo(addr) = ConnectInfo::<SocketAddr>::from_request_parts(parts, state)
            .await
            .map_err(Error::internal)?;
        Ok(Self(addr.ip().to_canonical().to_string()))
    }
}

pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(header::AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}
