#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::OnceLock;
use std::time::Duration;

/// Builds the closed fault-point registry. Invoke only in this crate.
/// Adding a point is a contract change.
macro_rules! fault_points {
    ($($variant:ident => $name:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum FaultPoint {
            $($variant),+
        }

        impl FaultPoint {
            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name),+
                }
            }

            pub fn all() -> &'static [FaultPoint] {
                &[$(FaultPoint::$variant),+]
            }

            pub fn parse(name: &str) -> Option<FaultPoint> {
                match name {
                    $($name => Some(FaultPoint::$variant),)+
                    _ => None,
                }
            }
        }

        impl std::fmt::Display for FaultPoint {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

fault_points! {
    AfterPurchaseCreated => "after:purchase_created",
    AfterCartProposed => "after:cart_proposed",
    AfterMandateSigned => "after:mandate_signed",
    StoreLockCart => "store:lock_cart",
    AfterLockConfirmed => "after:lock_confirmed",
    AfterCardRequested => "after:card_requested",
    IssuerCreateCard => "issuer:create_card",
    AfterCardIssued => "after:card_issued",
    RunnerBeforeCheckout => "runner:before_checkout",
    AfterStoreCheckoutSent => "after:store_checkout_sent",
    StoreBeforeCharge => "store:before_charge",
    GatewayDbQuery => "gateway:db_query",
    GatewayBeforeReply => "gateway:before_reply",
    AfterReceiptPosted => "after:receipt_posted",
    GatewayWebhookInbox => "gateway:webhook_inbox",
    AfterCardCanceled => "after:card_canceled",
    AfterSweepClaimed => "after:sweep_claimed",
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultAction {
    Crash,
    Delay { ms: u64 },
    Drop,
}

impl FaultAction {
    pub fn as_str(self) -> String {
        match self {
            Self::Crash => "crash".into(),
            Self::Drop => "drop".into(),
            Self::Delay { ms } => format!("delay:{ms}"),
        }
    }
}

impl std::fmt::Display for FaultAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaultPlan {
    actions: BTreeMap<FaultPoint, FaultAction>,
}

impl FaultPlan {
    pub fn parse(raw: &str) -> Result<Self, FaultConfigError> {
        let raw = raw.trim();
        let mut actions = BTreeMap::new();
        if raw.is_empty() {
            return Ok(Self { actions });
        }
        for part in raw.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return Err(FaultConfigError::EmptyAssignment);
            }
            let (name, action) = part
                .split_once('=')
                .ok_or(FaultConfigError::MissingEquals)?;
            let name = name.trim();
            let action = parse_action(action.trim())?;
            let point = FaultPoint::parse(name).ok_or_else(|| FaultConfigError::UnknownPoint {
                name: name.to_string(),
                known: known_points(),
            })?;
            if actions.insert(point, action).is_some() {
                return Err(FaultConfigError::Duplicate(name.to_string()));
            }
        }
        Ok(Self { actions })
    }

    pub fn action(&self, point: FaultPoint) -> Option<FaultAction> {
        self.actions.get(&point).copied()
    }

    pub fn describe(&self) -> String {
        if self.actions.is_empty() {
            return "none".into();
        }
        self.actions
            .iter()
            .map(|(point, action)| format!("{point}={action}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn parse_action(raw: &str) -> Result<FaultAction, FaultConfigError> {
    match raw {
        "crash" => Ok(FaultAction::Crash),
        "drop" => Ok(FaultAction::Drop),
        other => {
            let Some(ms) = other.strip_prefix("delay:") else {
                return Err(FaultConfigError::BadAction(other.to_string()));
            };
            if ms.is_empty() || !ms.bytes().all(|b| b.is_ascii_digit()) {
                return Err(FaultConfigError::BadAction(other.to_string()));
            }
            let ms = ms
                .parse::<u64>()
                .map_err(|_| FaultConfigError::BadAction(other.to_string()))?;
            Ok(FaultAction::Delay { ms })
        }
    }
}

fn known_points() -> String {
    FaultPoint::all()
        .iter()
        .map(|point| point.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Debug, thiserror::Error)]
pub enum FaultConfigError {
    #[error("empty FAULT assignment")]
    EmptyAssignment,
    #[error("FAULT entry is missing '='")]
    MissingEquals,
    #[error("duplicate FAULT point {0}")]
    Duplicate(String),
    #[error("unknown FAULT point {name}; known: {known}")]
    UnknownPoint { name: String, known: String },
    #[error("bad FAULT action {0}")]
    BadAction(String),
    #[error("fault plan is already installed")]
    AlreadyInstalled,
}

#[derive(Debug)]
pub struct Dropped {
    pub point: FaultPoint,
}

impl std::fmt::Display for Dropped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "fault drop: {}", self.point)
    }
}

impl std::error::Error for Dropped {}

static PLAN: OnceLock<FaultPlan> = OnceLock::new();

/// Read `FAULT` once. Unset or empty arms nothing. Invalid syntax is an error.
pub fn install_from_env() -> Result<(), FaultConfigError> {
    let raw = std::env::var("FAULT").unwrap_or_default();
    let plan = FaultPlan::parse(&raw)?;
    PLAN.set(plan)
        .map_err(|_| FaultConfigError::AlreadyInstalled)
}

pub fn installed() -> Option<&'static FaultPlan> {
    PLAN.get()
}

/// Apply the armed action.
///
/// `crash` exits the process with status 75 so the compose supervisor restarts it.
/// `delay:<ms>` waits and then returns ok. `drop` fails the call.
/// If `install_from_env` was not called, this is a no-op.
pub async fn hit(point: FaultPoint) -> Result<(), Dropped> {
    let Some(plan) = PLAN.get() else {
        return Ok(());
    };
    match plan.action(point) {
        None => Ok(()),
        Some(FaultAction::Drop) => Err(Dropped { point }),
        Some(FaultAction::Delay { ms }) => {
            if ms > 0 {
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
            Ok(())
        }
        Some(FaultAction::Crash) => {
            eprintln!("FAULT crash at {point}");
            std::process::exit(75);
        }
    }
}

/// Process exit for `--parse-faults`. Prints the plan or the error.
pub fn parse_faults_and_exit() -> ExitCode {
    let raw = std::env::var("FAULT").unwrap_or_default();
    match FaultPlan::parse(&raw) {
        Ok(plan) => {
            println!("{}", plan.describe());
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(2)
        }
    }
}
