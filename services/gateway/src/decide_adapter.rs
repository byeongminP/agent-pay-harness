//! The gateway calls [`decide::Policy`]. The 1.5s deadline and the database
//! read stay in this process.

use core_types::{DecideInput, Decision};

pub fn decide(input: &DecideInput) -> Decision {
    decide::decide(input)
}
