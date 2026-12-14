//! Internal HTTP outcomes the runner reports when a purchase stops without a
//! receipt. Not part of the frozen gRPC surface; same pattern as `/internal/charge`.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use core_types::PurchaseId;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::purchase::PurchaseService;

#[derive(Clone)]
pub(crate) struct OutcomeState {
    pub purchases: PurchaseService,
}

#[derive(Deserialize)]
pub(crate) struct AgentFailedBody {
    purchase_id: String,
    #[serde(default)]
    reason: String,
}

#[derive(Deserialize)]
pub(crate) struct CheckoutRejectedBody {
    purchase_id: String,
    attempt_no: i32,
    #[serde(default)]
    reason: String,
}

pub(crate) async fn agent_failed(
    State(state): State<OutcomeState>,
    Json(body): Json<AgentFailedBody>,
) -> (StatusCode, Json<Value>) {
    let Ok(purchase_id) = PurchaseId::parse(&body.purchase_id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "bad_purchase_id"})),
        );
    };
    let reason = if body.reason.trim().is_empty() {
        "agent_failed"
    } else {
        body.reason.trim()
    };
    match state.purchases.mark_agent_failed(&purchase_id, reason).await {
        Ok(row) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "purchase_id": row.purchase_id.as_str(),
                "state": row.state.as_str(),
            })),
        ),
        Err(err) => {
            tracing::warn!(purchase_id = %purchase_id, error = %err, "agent_failed rejected");
            (
                StatusCode::CONFLICT,
                Json(json!({"ok": false, "error": err.to_string()})),
            )
        }
    }
}

pub(crate) async fn checkout_rejected(
    State(state): State<OutcomeState>,
    Json(body): Json<CheckoutRejectedBody>,
) -> (StatusCode, Json<Value>) {
    let Ok(purchase_id) = PurchaseId::parse(&body.purchase_id) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"ok": false, "error": "bad_purchase_id"})),
        );
    };
    let reason = if body.reason.trim().is_empty() {
        "checkout_rejected"
    } else {
        body.reason.trim()
    };
    match state
        .purchases
        .reject_checkout(&purchase_id, body.attempt_no, reason)
        .await
    {
        Ok(row) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "purchase_id": row.purchase_id.as_str(),
                "state": row.state.as_str(),
            })),
        ),
        Err(err) => {
            tracing::warn!(
                purchase_id = %purchase_id,
                attempt_no = body.attempt_no,
                error = %err,
                "checkout_rejected rejected"
            );
            (
                StatusCode::CONFLICT,
                Json(json!({"ok": false, "error": err.to_string()})),
            )
        }
    }
}
