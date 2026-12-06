use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::DateTime;
use forged_store::{AdminAuditEvent, AuditDeliveryPayload, AuditDestination};
use hmac::{Hmac, Mac};
use reqwest::{Client, StatusCode, header};
use sha2::Sha256;
use tokio::{net::UdpSocket, time::timeout};
use url::Url;

const FILE_ROTATE_BYTES: u64 = 10 * 1024 * 1024;
const FILE_GENERATIONS: u8 = 5;

pub(super) enum Failure {
    Rejected(String),
    Retry(String),
}

#[derive(Clone)]
pub(super) struct Transport {
    http: Client,
}

impl Transport {
    pub(super) fn new() -> Result<Self> {
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .user_agent("forged-audit-emitter")
            .build()
            .context("configure audit webhook client")?;
        Ok(Self { http })
    }

    pub(super) async fn send(&self, payload: AuditDeliveryPayload) -> Result<(), Failure> {
        let destination = payload
            .config
            .destination()
            .map_err(|_| Failure::Rejected("invalid audit destination".into()))?;
        match destination {
            AuditDestination::File(path) => {
                let mut body = json_body(&payload.event)?;
                body.push(b'\n');
                tokio::task::spawn_blocking(move || append_file(&path, &body))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .ok_or_else(|| Failure::Retry("could not append audit file".into()))
            }
            AuditDestination::Syslog { host, port } => {
                let line = syslog_line(&payload.event, &payload.config.secret)
                    .map_err(|_| Failure::Rejected("invalid syslog event".into()))?;
                timeout(Duration::from_secs(5), send_syslog(host, port, line))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .ok_or_else(|| Failure::Retry("could not send audit syslog message".into()))
            }
            AuditDestination::Webhook(url) => {
                self.post(url, &payload.event, &payload.config.secret).await
            }
        }
    }

    async fn post(&self, url: Url, event: &AdminAuditEvent, secret: &str) -> Result<(), Failure> {
        let body = json_body(event)?;
        let mut request = self
            .http
            .post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-Forged-Audit-Event-ID", event.event.id.to_string());
        if !secret.is_empty() {
            let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
                .map_err(|_| Failure::Rejected("invalid audit webhook signing key".into()))?;
            mac.update(&body);
            request = request.header(
                "X-Forged-Audit-Signature",
                format!("sha256={}", hex::encode(mac.finalize().into_bytes())),
            );
        }
        let response = request
            .body(body)
            .send()
            .await
            .map_err(|_| Failure::Retry("could not reach audit webhook".into()))?;
        let status = response.status();
        if status.is_success() {
            return Ok(());
        }
        let message = format!("audit webhook returned HTTP {}", status.as_u16());
        if status.is_server_error()
            || matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
            )
        {
            Err(Failure::Retry(message))
        } else {
            Err(Failure::Rejected(message))
        }
    }
}

fn json_body(event: &AdminAuditEvent) -> Result<Vec<u8>, Failure> {
    serde_json::to_vec(event).map_err(|_| Failure::Rejected("could not encode audit event".into()))
}

fn syslog_line(event: &AdminAuditEvent, tag: &str) -> Result<String> {
    let event = &event.event;
    let timestamp = DateTime::parse_from_rfc3339(&event.ts)?.format("%b %e %H:%M:%S");
    let tag = if tag.is_empty() { "forged" } else { tag };
    let line = format!(
        "<134>{timestamp} {} {tag}[{}]: action={} actor={} target={}/{} ip={} detail={}",
        hostname(),
        std::process::id(),
        event.action,
        event.actor_name,
        event.target_type,
        event.target_id,
        event.ip,
        event.detail
    );
    Ok(line
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect())
}

fn hostname() -> String {
    #[cfg(unix)]
    {
        let mut name = [0_u8; 256];
        let len = name.len() - 1;
        if unsafe { libc::gethostname(name.as_mut_ptr().cast(), len) } == 0 {
            let end = name.iter().position(|byte| *byte == 0).unwrap_or(len);
            return String::from_utf8_lossy(&name[..end]).into_owned();
        }
    }
    "forged".into()
}

async fn send_syslog(host: String, port: u16, line: String) -> Result<()> {
    let addresses = tokio::net::lookup_host((host.as_str(), port)).await?;
    for address in addresses {
        let bind = if address.is_ipv4() {
            "0.0.0.0:0"
        } else {
            "[::]:0"
        };
        if let Ok(socket) = UdpSocket::bind(bind).await
            && socket
                .send_to(line.as_bytes(), address)
                .await
                .is_ok_and(|sent| sent == line.len())
        {
            return Ok(());
        }
    }
    anyhow::bail!("no reachable syslog destination")
}

fn append_file(path: &Path, body: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o750);
    }
    builder.create(parent)?;
    let lock = open_append(&with_suffix(path, ".forged-audit.lock"))?;
    lock.lock()?;
    if file_size(path)?.is_some_and(|size| size > FILE_ROTATE_BYTES) {
        rotate(path)?;
    }
    let mut file = open_append(path)?;
    file.write_all(body)?;
    file.sync_data()?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

fn rotate(path: &Path) -> Result<()> {
    for generation in (1..=FILE_GENERATIONS).rev() {
        let older = with_suffix(path, &format!(".{generation}"));
        file_size(&older)?;
    }
    for generation in (1..FILE_GENERATIONS).rev() {
        let older = with_suffix(path, &format!(".{generation}"));
        let archive = with_suffix(path, &format!(".{}", generation + 1));
        match fs::rename(older, archive) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    fs::rename(path, with_suffix(path, ".1"))?;
    Ok(())
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn file_size(path: &Path) -> Result<Option<u64>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(metadata.is_file(), "audit sink path must be a regular file");
            Ok(Some(metadata.len()))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn open_append(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o640)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    ensure!(
        file.metadata()?.is_file(),
        "audit sink path must be a regular file"
    );
    Ok(file)
}
