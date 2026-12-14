use super::error::PurchaseError;
use async_trait::async_trait;
use core_types::{Arm, ReasonCode};
use std::sync::Arc;
use tonic::transport::Channel;
use tonic::Code;

#[derive(Debug)]
pub struct LockCartOutcome {
    pub purchase_id: String,
    pub signed_cart_id: String,
    pub arm: Arm,
    pub locked: bool,
    pub idempotent_replay: bool,
}

#[derive(Debug)]
pub enum LockCartError {
    Retryable(String),
    Conflict(String),
}

#[async_trait]
pub trait CartLocker: Send + Sync {
    async fn lock_cart(
        &self,
        purchase_id: &str,
        signed_cart_id: &str,
        arm: Arm,
    ) -> Result<LockCartOutcome, LockCartError>;
}

#[derive(Debug, Clone)]
pub struct RunnerRequest {
    pub purchase_id: String,
    pub arm: Arm,
    pub prompt: String,
    pub simulated: bool,
}

#[async_trait]
pub trait RunnerStart: Send + Sync {
    async fn start_purchase(&self, request: RunnerRequest) -> Result<(), PurchaseError>;
}

#[derive(Clone)]
pub struct GrpcCartLocker {
    client: rpc::v1::store_service_client::StoreServiceClient<Channel>,
}

impl GrpcCartLocker {
    pub async fn connect(url: impl AsRef<str>) -> Result<Self, PurchaseError> {
        let client =
            rpc::v1::store_service_client::StoreServiceClient::connect(url.as_ref().to_string())
                .await
                .map_err(|err| PurchaseError::Db(format!("store connect: {err}")))?;
        Ok(Self { client })
    }

    pub fn from_client(client: rpc::v1::store_service_client::StoreServiceClient<Channel>) -> Self {
        Self { client }
    }
}

#[async_trait]
impl CartLocker for GrpcCartLocker {
    async fn lock_cart(
        &self,
        purchase_id: &str,
        signed_cart_id: &str,
        arm: Arm,
    ) -> Result<LockCartOutcome, LockCartError> {
        let mut client = self.client.clone();
        let response = client
            .lock_cart(rpc::v1::LockCartRequest {
                purchase_id: purchase_id.to_string(),
                signed_cart_id: signed_cart_id.to_string(),
                arm: rpc::arm_to_i32(arm),
            })
            .await
            .map_err(map_lock_status)?;
        let response = response.into_inner();
        let response_arm = rpc::arm_from_i32(response.arm)
            .ok_or_else(|| LockCartError::Conflict("lock response arm is unspecified".into()))?;
        Ok(LockCartOutcome {
            purchase_id: response.purchase_id,
            signed_cart_id: response.signed_cart_id,
            arm: response_arm,
            locked: response.locked,
            idempotent_replay: response.idempotent_replay,
        })
    }
}

fn map_lock_status(status: tonic::Status) -> LockCartError {
    let message = status.message().to_string();
    if message.contains("lock_conflict") {
        return LockCartError::Conflict(message);
    }
    match status.code() {
        Code::Unavailable | Code::DeadlineExceeded | Code::Aborted | Code::Unknown => {
            LockCartError::Retryable(message)
        }
        _ => LockCartError::Conflict(message),
    }
}

#[derive(Clone)]
pub struct GrpcRunner {
    client: rpc::v1::runner_service_client::RunnerServiceClient<Channel>,
}

impl GrpcRunner {
    pub async fn connect(url: impl AsRef<str>) -> Result<Self, PurchaseError> {
        let client =
            rpc::v1::runner_service_client::RunnerServiceClient::connect(url.as_ref().to_string())
                .await
                .map_err(|err| PurchaseError::Db(format!("runner connect: {err}")))?;
        Ok(Self { client })
    }

    pub fn from_client(
        client: rpc::v1::runner_service_client::RunnerServiceClient<Channel>,
    ) -> Self {
        Self { client }
    }
}

#[async_trait]
impl RunnerStart for GrpcRunner {
    async fn start_purchase(&self, request: RunnerRequest) -> Result<(), PurchaseError> {
        let mut client = self.client.clone();
        let response = client
            .start_purchase(rpc::v1::StartPurchaseRequest {
                purchase_id: request.purchase_id,
                arm: rpc::arm_to_i32(request.arm),
                prompt: request.prompt,
                simulated: request.simulated,
            })
            .await
            .map_err(|err| {
                if matches!(
                    err.code(),
                    Code::Unavailable | Code::DeadlineExceeded | Code::Aborted | Code::Unknown
                ) {
                    PurchaseError::Reason(ReasonCode::Unavailable)
                } else {
                    PurchaseError::Db(format!("runner start: {err}"))
                }
            })?;
        if response.into_inner().accepted {
            Ok(())
        } else {
            Err(PurchaseError::Reason(ReasonCode::Unavailable))
        }
    }
}

pub type SharedLocker = Arc<dyn CartLocker>;
pub type SharedRunner = Arc<dyn RunnerStart>;

/// Arm B must come back locked on the signed cart. Arm A must come back unlocked.
pub(crate) fn accept_lock_outcome(
    purchase_id: &str,
    cart_id: &str,
    arm: Arm,
    outcome: &LockCartOutcome,
) -> Result<(), PurchaseError> {
    if outcome.purchase_id != purchase_id || outcome.arm != arm {
        return Err(PurchaseError::Reason(ReasonCode::LockConflict));
    }
    let accepted = match arm {
        Arm::A => !outcome.locked,
        Arm::B => outcome.locked && outcome.signed_cart_id == cart_id,
    };
    if accepted {
        Ok(())
    } else {
        Err(PurchaseError::Reason(ReasonCode::LockConflict))
    }
}
