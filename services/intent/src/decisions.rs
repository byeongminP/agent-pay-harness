//! Gateway authorizations for the reconciler. Intent cannot SELECT
//! `gateway.authorizations`; it reads them over gRPC and stamps `created_at`
//! from the purchase's latest `checkout_started` event (charge time proxy).

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use core_types::PurchaseId;
use deadpool_postgres::Pool;
use eventlog::{AuthorizationSnapshot, DecisionSource, EventLogError};
use rpc::v1::gateway_service_client::GatewayServiceClient;
use rpc::v1::ListAuthorizationsRequest;
use tonic::transport::Channel;

#[derive(Clone)]
pub struct GatewayDecisions {
    channel: Channel,
    pool: Pool,
}

impl GatewayDecisions {
    pub async fn connect(gateway_grpc_url: &str, pool: Pool) -> Result<Self, String> {
        let channel = tonic::transport::Endpoint::from_shared(gateway_grpc_url.to_string())
            .map_err(|err| err.to_string())?
            .connect_timeout(std::time::Duration::from_secs(2))
            .timeout(std::time::Duration::from_secs(5))
            .connect()
            .await
            .map_err(|err| err.to_string())?;
        Ok(Self { channel, pool })
    }
}

#[async_trait]
impl DecisionSource for GatewayDecisions {
    async fn authorizations(&self) -> Result<Vec<AuthorizationSnapshot>, EventLogError> {
        let client = self
            .pool
            .get()
            .await
            .map_err(|err| EventLogError::Other(err.to_string()))?;
        let rows = client
            .query(
                "SELECT purchase_id::text
                 FROM intent.purchases
                 WHERE state IN (
                     'checking_out', 'retrying', 'awaiting_receipt', 'canceling_card',
                     'card_issued', 'issuing_card', 'confirmed'
                 )
                 ORDER BY created_at ASC
                 LIMIT 500",
                &[],
            )
            .await
            .map_err(|err| EventLogError::Other(err.to_string()))?;
        let mut out = Vec::new();
        let mut gateway = GatewayServiceClient::new(self.channel.clone());
        for row in rows {
            let purchase_id: String = row
                .try_get(0)
                .map_err(|err| EventLogError::Other(err.to_string()))?;
            let Ok(parsed) = PurchaseId::parse(&purchase_id) else {
                continue;
            };
            let listed = match gateway
                .list_authorizations(ListAuthorizationsRequest {
                    purchase_id: purchase_id.clone(),
                })
                .await
            {
                Ok(response) => response.into_inner(),
                Err(err) => {
                    tracing::warn!(
                        purchase_id = %purchase_id,
                        error = %err,
                        "gateway list_authorizations failed"
                    );
                    continue;
                }
            };
            if listed.authorizations.is_empty() {
                continue;
            }
            let created_at = charge_time(&client, &purchase_id).await?;
            for auth in listed.authorizations {
                out.push(AuthorizationSnapshot {
                    authorization_id: auth.authorization_id,
                    purchase_id: parsed.clone(),
                    card_id: auth.card_id,
                    approved: auth.approved,
                    final_status: auth.final_status,
                    created_at,
                });
            }
        }
        Ok(out)
    }
}

async fn charge_time(
    client: &deadpool_postgres::Object,
    purchase_id: &str,
) -> Result<DateTime<Utc>, EventLogError> {
    let row = client
        .query_opt(
            "SELECT at FROM intent.events
             WHERE purchase_id = $1 AND type = 'checkout_started'
             ORDER BY seq DESC LIMIT 1",
            &[&purchase_id],
        )
        .await
        .map_err(|err| EventLogError::Other(err.to_string()))?;
    if let Some(row) = row {
        let at: std::time::SystemTime = row
            .try_get(0)
            .map_err(|err| EventLogError::Other(err.to_string()))?;
        return Ok(DateTime::<Utc>::from(at));
    }
    let row = client
        .query_one(
            "SELECT created_at FROM intent.purchases WHERE purchase_id = $1",
            &[&purchase_id],
        )
        .await
        .map_err(|err| EventLogError::Other(err.to_string()))?;
    let at: std::time::SystemTime = row
        .try_get(0)
        .map_err(|err| EventLogError::Other(err.to_string()))?;
    Ok(DateTime::<Utc>::from(at))
}
