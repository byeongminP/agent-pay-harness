use axum::body::Body;
use axum::http::{header, Response, StatusCode};

/// Realtime decisions are exactly one JSON field. Anything else is not an approval.
pub enum HttpReply {
    Decision(bool),
    /// Async webhook acknowledgement. Empty body, not an authorization decision.
    EmptyOk,
    BadRequest,
    Unavailable,
}

impl HttpReply {
    pub fn into_response(self) -> Response<Body> {
        match self {
            Self::Decision(true) => json_body(r#"{"approved":true}"#),
            Self::Decision(false) => json_body(r#"{"approved":false}"#),
            Self::EmptyOk => empty(StatusCode::OK),
            Self::BadRequest => empty(StatusCode::BAD_REQUEST),
            Self::Unavailable => empty(StatusCode::SERVICE_UNAVAILABLE),
        }
    }
}

fn json_body(body: &'static str) -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("static response")
}

fn empty(status: StatusCode) -> Response<Body> {
    Response::builder()
        .status(status)
        .body(Body::empty())
        .expect("static response")
}
