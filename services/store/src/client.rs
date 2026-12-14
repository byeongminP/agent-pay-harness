use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

pub async fn get(addr: SocketAddr, path: &str) -> Result<HttpResponse, String> {
    let request = format!(
        "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        addr.ip()
    );
    let exchange = async {
        let mut stream = TcpStream::connect(addr)
            .await
            .map_err(|err| err.to_string())?;
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|err| err.to_string())?;
        let mut buf = Vec::new();
        stream
            .read_to_end(&mut buf)
            .await
            .map_err(|err| err.to_string())?;
        Ok::<Vec<u8>, String>(buf)
    };
    let buf = tokio::time::timeout(Duration::from_secs(10), exchange)
        .await
        .map_err(|_| "http timed out".to_string())??;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| format!("no http body: {}", snippet(&text)))?;
    let status = head
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| format!("no status: {}", snippet(head)))?
        .parse::<u16>()
        .map_err(|err| err.to_string())?;
    Ok(HttpResponse {
        status,
        body: body.to_string(),
    })
}

pub fn snippet(text: &str) -> String {
    let flat = text.replace('\n', " ");
    if flat.len() > 400 {
        format!("{}…", &flat[..400])
    } else {
        flat
    }
}
