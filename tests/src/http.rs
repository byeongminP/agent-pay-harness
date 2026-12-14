//! Small HTTP/1.1 client for the public stub endpoints.

use anyhow::{anyhow, Context, Result};
use serde::Serialize;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct Response {
    pub status: u16,
    pub body: String,
}

pub async fn get(addr: SocketAddr, path: &str) -> Result<Response> {
    exchange(addr, "GET", path, None, None, &[]).await
}

pub async fn get_with_headers(
    addr: SocketAddr,
    path: &str,
    headers: &[(&str, &str)],
) -> Result<Response> {
    exchange(addr, "GET", path, None, None, headers).await
}

pub async fn post_json(addr: SocketAddr, path: &str, body: &impl Serialize) -> Result<Response> {
    let bytes = serde_json::to_vec(body)?;
    exchange(
        addr,
        "POST",
        path,
        Some("application/json"),
        Some(&bytes),
        &[],
    )
    .await
}

pub async fn post_bytes(addr: SocketAddr, path: &str, body: &[u8]) -> Result<Response> {
    exchange(
        addr,
        "POST",
        path,
        Some("application/json"),
        Some(body),
        &[],
    )
    .await
}

async fn exchange(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: Option<&str>,
    body: Option<&[u8]>,
    headers: &[(&str, &str)],
) -> Result<Response> {
    let work = async {
        let mut stream = TcpStream::connect(addr)
            .await
            .with_context(|| format!("connect {addr}"))?;
        let body = body.unwrap_or(b"");
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
            body.len()
        );
        if let Some(content_type) = content_type {
            request.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;
        if !body.is_empty() {
            stream.write_all(body).await?;
        }
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await?;
        parse(&buf)
    };
    tokio::time::timeout(Duration::from_secs(5), work)
        .await
        .with_context(|| format!("{method} {path} on {addr} timed out"))?
}

fn parse(bytes: &[u8]) -> Result<Response> {
    let text = String::from_utf8_lossy(bytes);
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow!("HTTP response has no header terminator: {text}"))?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| anyhow!("HTTP status line missing: {head}"))?
        .parse::<u16>()
        .context("HTTP status code")?;
    Ok(Response {
        status,
        body: body.to_string(),
    })
}

pub fn expect_ok(response: &Response, what: &str) -> Result<()> {
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(anyhow!(
            "{what} returned HTTP {}: {}",
            response.status,
            response.body
        ))
    }
}

/// Read an SSE stream for up to `limit`, then close. Used to prove
/// `Last-Event-ID` resume without holding the connection forever.
pub async fn read_sse(
    addr: SocketAddr,
    path: &str,
    last_event_id: Option<&str>,
    limit: Duration,
) -> Result<Response> {
    let mut last_err = None;
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        match read_sse_once(addr, path, last_event_id, limit).await {
            Ok(response) => return Ok(response),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| anyhow!("sse read failed")))
}

async fn read_sse_once(
    addr: SocketAddr,
    path: &str,
    last_event_id: Option<&str>,
    limit: Duration,
) -> Result<Response> {
    let mut stream = TcpStream::connect(addr)
        .await
        .with_context(|| format!("connect {addr}"))?;
    let mut request = format!(
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\nConnection: close\r\n"
    );
    if let Some(id) = last_event_id {
        request.push_str(&format!("Last-Event-ID: {id}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await?;
    let mut buf = Vec::new();
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut chunk = [0u8; 2048];
        match tokio::time::timeout(remaining, stream.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => {
                buf.extend_from_slice(&chunk[..n]);
                // Headers + at least one SSE event frame is enough for the probe.
                if buf.windows(4).any(|w| w == b"\r\n\r\n")
                    && (buf.windows(2).any(|w| w == b"\n\n") || buf.len() > 8_192)
                {
                    break;
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    if buf.is_empty() {
        return Err(anyhow!("empty sse response from {addr}{path}"));
    }
    parse(&buf)
}
