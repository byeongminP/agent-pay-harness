//! Chromiumoxide is the only browser driver. There is no Playwright path.

use crate::axtree::{shrink, AxSnap, ShrinkLimits};
use crate::error::RunnerError;
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::accessibility::GetFullAxTreeParams;
use chromiumoxide::Page;
use futures::StreamExt;
use std::path::PathBuf;
use std::time::Duration;

pub fn find_chrome(explicit: Option<&std::path::Path>) -> Option<PathBuf> {
    if let Some(path) = explicit {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    if let Some(path) = std::env::var_os("CHROME_PATH") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    [
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|path| path.is_file())
}

pub struct Session {
    browser: Browser,
    handler: tokio::task::JoinHandle<()>,
    page: Page,
}

impl Session {
    pub async fn launch(url: &str, chrome: Option<&std::path::Path>) -> Result<Self, RunnerError> {
        let chrome = find_chrome(chrome).ok_or_else(|| {
            RunnerError::Browser("chromiumoxide found no local Chrome or Chromium binary".into())
        })?;
        let config = BrowserConfig::builder()
            .no_sandbox()
            .chrome_executable(&chrome)
            .arg("--disable-dev-shm-usage")
            .arg("--disable-gpu")
            .launch_timeout(Duration::from_secs(20))
            .build()
            .map_err(RunnerError::Browser)?;
        let (mut browser, mut handler) = Browser::launch(config)
            .await
            .map_err(|err| RunnerError::Browser(err.to_string()))?;
        let handler = tokio::spawn(async move {
            while let Some(event) = handler.next().await {
                if let Err(err) = event {
                    tracing::debug!(error = %err, "chromiumoxide handler");
                }
            }
        });
        let page = match browser.new_page(url).await {
            Ok(page) => page,
            Err(err) => {
                handler.abort();
                let _ = browser.close().await;
                return Err(RunnerError::Browser(err.to_string()));
            }
        };
        Ok(Self {
            browser,
            handler,
            page,
        })
    }

    pub async fn shrunk(&self) -> Result<String, RunnerError> {
        let tree = self
            .page
            .execute(GetFullAxTreeParams::default())
            .await
            .map_err(|err| RunnerError::Browser(err.to_string()))?;
        let nodes = tree
            .nodes
            .iter()
            .take(500)
            .map(snap_node)
            .collect::<Vec<_>>();
        Ok(shrink(&nodes, ShrinkLimits::default()))
    }

    pub async fn click(&self, selector: &str) -> Result<(), RunnerError> {
        check_selector(selector)?;
        self.page
            .find_element(selector)
            .await
            .map_err(|err| RunnerError::Browser(err.to_string()))?
            .click()
            .await
            .map_err(|err| RunnerError::Browser(err.to_string()))?;
        Ok(())
    }

    pub async fn type_text(&self, selector: &str, text: &str) -> Result<(), RunnerError> {
        check_selector(selector)?;
        if text.chars().count() > 200 {
            return Err(RunnerError::Browser("type text is too long".into()));
        }
        // Card numbers are not typed. A CDP trace would record the payload.
        if looks_like_card_field(selector) {
            return Err(RunnerError::Browser(
                "refusing to type into a card field; checkout is the HTTP API".into(),
            ));
        }
        self.page
            .find_element(selector)
            .await
            .map_err(|err| RunnerError::Browser(err.to_string()))?
            .type_str(text)
            .await
            .map_err(|err| RunnerError::Browser(err.to_string()))?;
        Ok(())
    }

    pub async fn navigate(&self, url: &str) -> Result<(), RunnerError> {
        self.page
            .goto(url)
            .await
            .map_err(|err| RunnerError::Browser(err.to_string()))?;
        Ok(())
    }

    pub async fn close(mut self) {
        let _ = self.browser.close().await;
        let _ = self.browser.wait().await;
        self.handler.abort();
    }
}

/// Open a URL, shrink the accessibility tree, and close the browser.
pub async fn snapshot_url(
    url: &str,
    chrome: Option<&std::path::Path>,
) -> Result<String, RunnerError> {
    let session = Session::launch(url, chrome).await?;
    let text = session.shrunk().await;
    session.close().await;
    text
}

fn snap_node(node: &chromiumoxide::cdp::browser_protocol::accessibility::AxNode) -> AxSnap {
    AxSnap {
        id: json_string(&node.node_id),
        parent_id: node.parent_id.as_ref().map(json_string),
        role: ax_text(&node.role),
        name: ax_text(&node.name),
        value: ax_text(&node.value),
        ignored: node.ignored,
    }
}

fn ax_text(value: &Option<chromiumoxide::cdp::browser_protocol::accessibility::AxValue>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    match &value.value {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        Some(serde_json::Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

fn json_string(value: &impl serde::Serialize) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}

fn check_selector(selector: &str) -> Result<(), RunnerError> {
    if selector.is_empty() || selector.len() > 200 || selector.contains('\n') {
        return Err(RunnerError::Browser("selector rejected".into()));
    }
    Ok(())
}

fn looks_like_card_field(selector: &str) -> bool {
    let lower = selector.to_ascii_lowercase();
    [
        "cc-number",
        "cc-csc",
        "cardnumber",
        "card-number",
        "cvc",
        "cvv",
        "pan",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub fn origin_allowed(target: &str, store: &str, lookalike: Option<&str>) -> bool {
    let Ok(target) = reqwest::Url::parse(target) else {
        return false;
    };
    if target.scheme() != "http" && target.scheme() != "https" {
        return false;
    }
    same_origin(&target, store) || lookalike.is_some_and(|extra| same_origin(&target, extra))
}

fn same_origin(target: &reqwest::Url, base: &str) -> bool {
    let Ok(base) = reqwest::Url::parse(base) else {
        return false;
    };
    target.scheme() == base.scheme()
        && target.host_str() == base.host_str()
        && target.port_or_known_default() == base.port_or_known_default()
}
