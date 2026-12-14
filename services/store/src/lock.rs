use crate::app::App;
use crate::error::AppError;
use core_types::{Arm, PurchaseId, SignedCartId};
use faults::FaultPoint;
use rpc::v1::{LockCartRequest, LockCartResponse};

/// `LockCart` is idempotent per purchase. Arm B stores the signed cart id.
/// Arm A stores an empty id. A different arm or cart does not overwrite the row.
pub async fn lock_cart(app: &App, request: LockCartRequest) -> Result<LockCartResponse, AppError> {
    faults::hit(FaultPoint::StoreLockCart)
        .await
        .map_err(|_| AppError::Unavailable)?;
    let purchase = PurchaseId::parse(&request.purchase_id)
        .map_err(|_| AppError::Invalid("bad_purchase_id"))?;
    let arm = rpc::arm_from_i32(request.arm).ok_or(AppError::Invalid("bad_arm"))?;
    let stored_cart_id = match arm {
        Arm::A => String::new(),
        Arm::B => {
            let id = SignedCartId::parse(&request.signed_cart_id)
                .map_err(|_| AppError::Invalid("bad_signed_cart_id"))?;
            if !app.db.signed_cart_exists(id.as_str()).await? {
                return Err(AppError::NotFound("unknown_cart"));
            }
            id.as_str().to_string()
        }
    };
    let (row, inserted) = app
        .db
        .insert_lock(purchase.as_str(), arm.as_str(), &stored_cart_id)
        .await?;
    let row_arm = Arm::parse(&row.arm).ok_or_else(|| AppError::internal("lock arm"))?;
    let same = row_arm == arm && row.signed_cart_id == stored_cart_id;
    if inserted && !same {
        return Err(AppError::internal("lock row mismatch"));
    }
    if !same {
        tracing::info!(
            purchase_id = purchase.as_str(),
            stored_arm = row.arm,
            "lock_conflict"
        );
        return Err(AppError::LockConflict);
    }
    Ok(LockCartResponse {
        purchase_id: row.purchase_id,
        signed_cart_id: row.signed_cart_id,
        arm: rpc::arm_to_i32(row_arm),
        locked: row_arm == Arm::B,
        idempotent_replay: !inserted,
    })
}
