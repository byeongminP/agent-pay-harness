//! Read path for the reconciler. Decisions are rows in `gateway.authorizations`;
//! this service does not call `Decide`.

// The generated gRPC trait returns `tonic::Status`.
#![allow(clippy::result_large_err)]

use crate::db::{self, AuthRow, PgPool};
use crate::stripe::valid_opaque_id;
use faults::FaultPoint;
use rpc::v1::gateway_service_server::GatewayService;
use rpc::v1::{
    AuthorizationRecord, GetAuthorizationRequest, ListAuthorizationsRequest,
    ListAuthorizationsResponse,
};
use std::time::Duration;
use tonic::{Request, Response, Status};

#[derive(Clone)]
pub struct GatewayRpc {
    db: PgPool,
}

impl GatewayRpc {
    pub fn new(db: PgPool) -> Self {
        Self { db }
    }
}

#[tonic::async_trait]
impl GatewayService for GatewayRpc {
    async fn list_authorizations(
        &self,
        request: Request<ListAuthorizationsRequest>,
    ) -> Result<Response<ListAuthorizationsResponse>, Status> {
        let purchase_id = request.into_inner().purchase_id;
        if !valid_opaque_id(&purchase_id) {
            return Err(Status::invalid_argument("purchase_id is required"));
        }
        hit_db().await?;
        let mut conn = self.db.get().await.map_err(db_status)?;
        let rows = db::list_authorizations(&mut conn, &purchase_id)
            .await
            .map_err(db_status)?;
        Ok(Response::new(ListAuthorizationsResponse {
            authorizations: rows.iter().map(to_proto).collect(),
        }))
    }

    async fn get_authorization(
        &self,
        request: Request<GetAuthorizationRequest>,
    ) -> Result<Response<AuthorizationRecord>, Status> {
        let authorization_id = request.into_inner().authorization_id;
        if !valid_opaque_id(&authorization_id) {
            return Err(Status::invalid_argument("authorization_id is required"));
        }
        hit_db().await?;
        let mut conn = self.db.get().await.map_err(db_status)?;
        match db::load_authorization(&mut conn, &authorization_id)
            .await
            .map_err(db_status)?
        {
            Some(row) => Ok(Response::new(to_proto(&row))),
            None => Err(Status::not_found("authorization not found")),
        }
    }
}

pub fn to_json(row: &AuthorizationRecord) -> serde_json::Value {
    serde_json::json!({
        "authorization_id": row.authorization_id,
        "card_id": row.card_id,
        "purchase_id": row.purchase_id,
        "arm": arm_label(row.arm),
        "amount_cents": row.amount_cents,
        "merchant": row.merchant,
        "approved": row.approved,
        "reason": row.reason,
        "decide_ms": row.decide_ms,
        "deadline_hit": row.deadline_hit,
        "final_status": row.final_status,
    })
}

fn to_proto(row: &AuthRow) -> AuthorizationRecord {
    AuthorizationRecord {
        authorization_id: row.authorization_id.clone(),
        card_id: row.card_id.clone(),
        purchase_id: row.purchase_id.clone(),
        arm: rpc::arm_to_i32(row.arm),
        amount_cents: row.amount_cents,
        merchant: row.merchant.clone(),
        approved: row.approved,
        reason: row.reason.clone(),
        decide_ms: i64::from(row.decide_ms),
        deadline_hit: row.deadline_hit,
        final_status: row.final_status.clone(),
    }
}

fn arm_label(arm: i32) -> String {
    rpc::arm_from_i32(arm)
        .map(|arm| arm.as_str().to_string())
        .unwrap_or_else(|| "unspecified".into())
}

async fn hit_db() -> Result<(), Status> {
    faults::hit(FaultPoint::GatewayDbQuery)
        .await
        .map_err(|dropped| Status::unavailable(dropped.to_string()))
}

fn db_status(err: db::DbError) -> Status {
    tracing::warn!(error = %err, "gateway read failed");
    match err {
        db::DbError::Timeout => Status::unavailable("database query timed out"),
        db::DbError::Unavailable(_) | db::DbError::Unique { .. } => {
            Status::unavailable("database unavailable")
        }
    }
}

pub async fn fetch_json(addr: std::net::SocketAddr, args: &[String]) -> Result<String, String> {
    if let Some(id) = arg_value(args, "--get") {
        let row = client(addr)
            .await?
            .get_authorization(GetAuthorizationRequest {
                authorization_id: id,
            })
            .await
            .map_err(|err| err.to_string())?
            .into_inner();
        return Ok(to_json(&row).to_string());
    }
    if let Some(id) = arg_value(args, "--list") {
        let rows = client(addr)
            .await?
            .list_authorizations(ListAuthorizationsRequest { purchase_id: id })
            .await
            .map_err(|err| err.to_string())?
            .into_inner()
            .authorizations;
        let body = serde_json::json!({
            "authorizations": rows.iter().map(to_json).collect::<Vec<_>>(),
        });
        return Ok(body.to_string());
    }
    Err("missing --get or --list".into())
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    let mut items = args.iter();
    while let Some(arg) = items.next() {
        if arg == flag {
            return items.next().cloned();
        }
        if let Some(value) = arg.strip_prefix(&format!("{flag}=")) {
            return Some(value.to_string());
        }
    }
    None
}

pub fn wants_client(args: &[String]) -> bool {
    args.iter().any(|arg| {
        arg == "--get" || arg == "--list" || arg.starts_with("--get=") || arg.starts_with("--list=")
    })
}

async fn client(
    addr: std::net::SocketAddr,
) -> Result<rpc::v1::gateway_service_client::GatewayServiceClient<tonic::transport::Channel>, String>
{
    let url = grpc_url(addr);
    let endpoint = tonic::transport::Endpoint::from_shared(url)
        .map_err(|err| err.to_string())?
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3));
    let channel = endpoint.connect().await.map_err(|err| err.to_string())?;
    Ok(rpc::v1::gateway_service_client::GatewayServiceClient::new(
        channel,
    ))
}

pub fn grpc_url(addr: std::net::SocketAddr) -> String {
    let ip = if addr.ip().is_unspecified() {
        "127.0.0.1".to_string()
    } else {
        addr.ip().to_string()
    };
    format!("http://{ip}:{}", addr.port())
}
