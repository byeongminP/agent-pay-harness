use std::fmt;
use zeroize::Zeroize;

/// PAN and CVC for the one checkout that is in flight.
/// `Debug` redacts both. Neither value is written to a log, trace, or event.
pub struct HeldCard {
    pub card_id: String,
    pub last4: String,
    pan: String,
    cvc: String,
    pub exp_month: u32,
    pub exp_year: u32,
}

impl HeldCard {
    pub fn new(
        card_id: String,
        last4: String,
        pan: String,
        cvc: String,
        exp_month: u32,
        exp_year: u32,
    ) -> Self {
        Self {
            card_id,
            last4,
            pan,
            cvc,
            exp_month,
            exp_year,
        }
    }

    /// The number is present in memory. Callers must not print it.
    pub fn pan_present(&self) -> bool {
        self.pan.chars().count() >= 12 && !self.cvc.is_empty()
    }

    /// Digits for the checkout body. The caller must not log the result.
    pub fn pan(&self) -> &str {
        &self.pan
    }

    /// Digits for the checkout body. The caller must not log the result.
    pub fn cvc(&self) -> &str {
        &self.cvc
    }
}

impl Drop for HeldCard {
    fn drop(&mut self) {
        self.pan.zeroize();
        self.cvc.zeroize();
    }
}

impl fmt::Debug for HeldCard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HeldCard")
            .field("card_id", &self.card_id)
            .field("last4", &self.last4)
            .field("pan", &"[redacted]")
            .field("cvc", &"[redacted]")
            .field("exp_month", &self.exp_month)
            .field("exp_year", &self.exp_year)
            .finish()
    }
}
