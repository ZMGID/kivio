use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use kivio_link_proto::{DpopFailureCode, DpopVerifyError, JwtVerifyError, RelayApiErrorDto};
use uuid::Uuid;

use crate::crypto::now_epoch_ms;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub body: Box<RelayApiErrorDto>,
}

impl ApiError {
    pub fn new(
        status: StatusCode,
        code: impl Into<String>,
        error: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        let code_str = code.into();
        let err_str = error.into();
        Self {
            status,
            body: Box::new(RelayApiErrorDto {
                code: code_str,
                error: err_str.clone(),
                reason: Some(err_str),
                message: Some(message.into()),
                dpop_failure_reason: None,
                dpop_failure_reason_snake: None,
                server_time_ms: Some(now_epoch_ms()),
                hop: Some("relay".to_string()),
                endpoint_failure: None,
                offline_reason: None,
                status: None,
                trace_id: Uuid::new_v4().to_string(),
            }),
        }
    }

    pub fn bad_request(code: impl Into<String>, message: impl Into<String>) -> Self {
        let c = code.into();
        Self::new(StatusCode::BAD_REQUEST, c.clone(), c, message)
    }

    pub fn oauth_error(status: StatusCode, oauth_error: &str, description: impl Into<String>) -> Self {
        Self::new(status, oauth_error, oauth_error, description)
    }

    pub fn unauthorized(reason: &str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "auth_invalid", reason, message)
    }

    pub fn forbidden(code: &str, reason: &str, message: impl Into<String>) -> Self {
        let mut err = Self::new(StatusCode::FORBIDDEN, code, reason, message);
        err.body.reason = Some(reason.to_string());
        err
    }

    pub fn not_found(code: &str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, code, message)
    }

    pub fn conflict(code: &str, current_status: &str, message: impl Into<String>) -> Self {
        let mut err = Self::new(StatusCode::CONFLICT, code, code, message);
        err.body.status = Some(current_status.to_string());
        err
    }

    pub fn too_many_requests(code: &str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, code, code, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "internal_error",
            message,
        )
    }

    pub fn dpop_error(err: DpopVerifyError) -> Self {
        let reason_str = err.code.as_str().to_string();
        let mut api_err = Self::new(
            StatusCode::UNAUTHORIZED,
            "auth_invalid",
            "invalid_dpop",
            err.reason,
        );
        api_err.body.dpop_failure_reason = Some(reason_str.clone());
        api_err.body.dpop_failure_reason_snake = Some(reason_str);
        api_err.body.server_time_ms = Some(err.server_time_ms);
        api_err
    }

    pub fn dpop_replay() -> Self {
        Self::dpop_error(DpopVerifyError {
            code: DpopFailureCode::Replay,
            reason: "DPoP proof jti has already been consumed.".to_string(),
            server_time_ms: now_epoch_ms(),
        })
    }

    pub fn jwt_proof_error(code: &str, err: JwtVerifyError) -> Self {
        let status = if err.is_expired() || err.is_clock_skew() {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::BAD_REQUEST
        };
        let reason = err.failure_reason().to_string();
        let mut api_err = Self::new(status, code, reason.clone(), err.to_string());
        if err.is_clock_skew() {
            api_err.body.dpop_failure_reason = Some("clock_skew".to_string());
            api_err.body.dpop_failure_reason_snake = Some("clock_skew".to_string());
        }
        api_err
    }

    pub fn tunnel_unavailable(
        endpoint_failure: &str,
        offline_reason: Option<String>,
        message: impl Into<String>,
    ) -> Self {
        let mut err = Self::new(
            StatusCode::BAD_GATEWAY,
            "environment_endpoint_unavailable",
            "endpoint_request_failed",
            message,
        );
        err.body.hop = Some("tunnel".to_string());
        err.body.endpoint_failure = Some(endpoint_failure.to_string());
        err.body.offline_reason = offline_reason;
        err
    }

    pub fn tunnel_timeout(message: impl Into<String>) -> Self {
        let mut err = Self::new(
            StatusCode::GATEWAY_TIMEOUT,
            "environment_endpoint_timed_out",
            "timeout",
            message,
        );
        err.body.hop = Some("tunnel".to_string());
        err.body.endpoint_failure = Some("timeout".to_string());
        err
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let server_ms = self.body.server_time_ms.unwrap_or_else(now_epoch_ms);
        let mut res = (self.status, Json(*self.body)).into_response();
        if let Ok(val) = HeaderValue::from_str(&server_ms.to_string()) {
            res.headers_mut().insert("x-kivio-server-time-ms", val);
        }
        res
    }
}
