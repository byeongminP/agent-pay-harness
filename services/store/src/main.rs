//! Fake store for chunk B. Spec §4, §5 (schema `store`), §6, §8, §9, §10, §13, §14.
#![forbid(unsafe_code)]

mod app;
mod catalog;
mod checkout;
mod client;
mod db;
mod error;
mod faultmode;
mod html;
mod http;
mod keys;
mod lock;
mod issuer_charge;
mod serve;
mod session;
mod sign;
mod smoke;

use std::process::ExitCode;

#[tokio::main]
async fn main() -> ExitCode {
    if flag("--parse-faults") {
        return faults::parse_faults_and_exit();
    }
    let addrs = serve::addrs(50054, 8084);
    if flag("--healthcheck") {
        return serve::health_exit(addrs.grpc).await;
    }
    if flag("--probe") {
        return serve::probe_exit(addrs).await;
    }
    let fault = match faultmode::StoreFault::from_env() {
        Ok(fault) => fault,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(2);
        }
    };
    if let Err(err) = faults::install_from_env() {
        eprintln!("{err}");
        return ExitCode::from(2);
    }
    let _guard = telemetry::init("store");
    if flag("--check-config") {
        return match keys::KeyRing::from_env() {
            Ok(keys) => {
                println!("{}", keys.public_report());
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("{err}");
                ExitCode::from(1)
            }
        };
    }
    let app = match app::App::connect(fault).await {
        Ok(app) => app,
        Err(err) => {
            eprintln!("{err}");
            return ExitCode::from(1);
        }
    };
    if flag("--smoke") {
        return smoke::run(app).await;
    }
    if flag("--smoke-lock-drop") {
        return smoke::lock_drop(app).await;
    }
    if flag("--smoke-lock-crash") {
        return smoke::lock_crash(app).await;
    }
    if flag("--smoke-before-charge-drop") {
        let Some(path) = arg_value("--smoke-before-charge-drop") else {
            eprintln!("missing path");
            return ExitCode::from(1);
        };
        return smoke::before_charge_drop(app, &path).await;
    }
    if flag("--smoke-before-charge-recover") {
        let Some(path) = arg_value("--smoke-before-charge-recover") else {
            eprintln!("missing path");
            return ExitCode::from(1);
        };
        return smoke::before_charge_recover(app, &path).await;
    }
    if flag("--smoke-checkout-drop") {
        return smoke::checkout_drop(app).await;
    }
    match serve::serve(app, addrs).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}

fn flag(name: &str) -> bool {
    std::env::args().any(|arg| arg == name)
}

fn arg_value(name: &str) -> Option<String> {
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if arg == name {
            return args.next();
        }
    }
    None
}
