//! Fault driver. Sets `FAULT=`, store and simulated-issuer fault modes, and
//! stops Postgres (spec §10).

use anyhow::{anyhow, Result};
use faults::FaultPlan;
use std::fmt;

/// Store fault modes from spec §10. Chunk B reads `STORE_FAULT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreFault {
    WithholdReceipt,
    WrongItem,
    DuplicateReceipt,
    SlowResponse,
}

impl StoreFault {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WithholdReceipt => "withhold_receipt",
            Self::WrongItem => "wrong_item",
            Self::DuplicateReceipt => "duplicate_receipt",
            Self::SlowResponse => "slow_response",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "withhold_receipt" => Self::WithholdReceipt,
            "wrong_item" => Self::WrongItem,
            "duplicate_receipt" => Self::DuplicateReceipt,
            "slow_response" => Self::SlowResponse,
            _ => return None,
        })
    }
}

impl fmt::Display for StoreFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Simulated-issuer fault modes from spec §10. Chunk C2 reads `SIM_FAULT` on intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimFault {
    LoseApproval,
    DuplicateWebhook,
    OutOfOrder,
}

impl SimFault {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LoseApproval => "lose_approval",
            Self::DuplicateWebhook => "duplicate_webhook",
            Self::OutOfOrder => "out_of_order",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        Some(match raw {
            "lose_approval" => Self::LoseApproval,
            "duplicate_webhook" => Self::DuplicateWebhook,
            "out_of_order" => Self::OutOfOrder,
            _ => return None,
        })
    }
}

impl fmt::Display for SimFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Desired fault environment for the test profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultSpec {
    /// `FAULT=` value. Empty arms nothing.
    pub fault: String,
    pub store: Option<StoreFault>,
    pub sim: Option<SimFault>,
}

impl FaultSpec {
    pub fn none() -> Self {
        Self {
            fault: String::new(),
            store: None,
            sim: None,
        }
    }

    pub fn fault(plan: impl Into<String>) -> Self {
        Self {
            fault: plan.into(),
            store: None,
            sim: None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        if !self.fault.is_empty() {
            FaultPlan::parse(&self.fault).map_err(|err| anyhow!("FAULT: {err}"))?;
        }
        Ok(())
    }
}

/// Clears faults and brings Postgres back if a test leaves the stack mid-fault.
pub struct Restore<'a> {
    compose: &'a mut crate::compose::Compose,
    armed: bool,
}

impl<'a> Restore<'a> {
    pub fn arm(compose: &'a mut crate::compose::Compose) -> Self {
        Self {
            compose,
            armed: true,
        }
    }

    pub fn compose(&mut self) -> &mut crate::compose::Compose {
        self.compose
    }

    pub fn disarm(&mut self) -> Result<()> {
        if self.armed {
            self.compose.apply(FaultSpec::none())?;
            self.compose.start_postgres()?;
            self.armed = false;
        }
        Ok(())
    }
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.compose.apply(FaultSpec::none());
            let _ = self.compose.start_postgres();
            // Local mode: ensure host binaries are stopped when the test ends.
            if self.compose.is_local() {
                // apply(none) already restarted clean; leave them up for the next test
                // under compose_lock. Nothing else to do.
            }
        }
    }
}
