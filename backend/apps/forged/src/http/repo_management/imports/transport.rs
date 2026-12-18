use std::{net::Ipv4Addr, path::Path, process::Stdio, time::Duration};

use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use tokio::{io::AsyncReadExt, net::TcpListener, process::Command};
use tokio_util::sync::CancellationToken;
use url::Url;

const MAX_NEGOTIATION_BYTES: usize = 16 * 1024 * 1024;
const DISCOVERY_TYPE: &str = "application/x-git-upload-pack-advertisement";
const REQUEST_TYPE: &str = "application/x-git-upload-pack-request";
const RESULT_TYPE: &str = "application/x-git-upload-pack-result";
const RELAY_CAPABILITY_HEADER: &str = "x-forged-import-relay";

pub(super) struct CloneMetadata {
    pub(super) default_branch: String,
    pub(super) branch_count: usize,
}

/// Give Git only the two smart HTTP endpoints. The relay pins DNS, handles
/// upstream credentials and rejects redirects before any content reaches Git.
pub(super) async fn clone(
    source: &Url,
    token: Option<&str>,
    staged: &Path,
) -> Result<CloneMetadata, &'static str> {
    let client = client_for(source).await.map_err(|_| {
        "cannot verify a public import destination; check DNS and the server's outbound network"
    })?;
    clone_pinned(client, source, token, staged)
        .await
        .map_err(|_| "Git smart HTTP clone failed; check connectivity, URL and repository access")
}

async fn clone_pinned(
    client: reqwest::Client,
    source: &Url,
    token: Option<&str>,
    staged: &Path,
) -> Result<CloneMetadata> {
    let mut capability = [0; 24];
    getrandom::fill(&mut capability)
        .map_err(|_| anyhow::anyhow!("secure randomness unavailable"))?;
    let capability = hex::encode(capability);
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let relay_stop = CancellationToken::new();
    let relay_guard = relay_stop.clone().drop_guard();
    let relay = Relay {
        client,
        source: source.clone(),
        capability: capability.clone(),
        stop: relay_stop,
        authorization: token
            .map(|token| {
                use base64::{Engine, engine::general_purpose::STANDARD};
                use zeroize::Zeroizing;

                let credentials = Zeroizing::new(format!("x-access-token:{token}"));
                let encoded = Zeroizing::new(STANDARD.encode(credentials.as_bytes()));
                let value = Zeroizing::new(format!("Basic {}", encoded.as_str()));
                let mut header = header::HeaderValue::from_str(&value)?;
                header.set_sensitive(true);
                Ok::<_, header::InvalidHeaderValue>(header)
            })
            .transpose()?,
    };
    let bridge_url = format!("http://{}", listener.local_addr()?);
    let routes = Router::new()
        .route("/info/refs", get(forward))
        .route("/git-upload-pack", post(forward))
        .with_state(relay);
    let parent = staged
        .parent()
        .context("missing import staging directory")?;
    // Older supported Git versions also read a private HOME/.gitconfig.
    // The temporary file contains the loopback capability, never the upstream token.
    let home = tempfile::tempdir_in(parent)?;
    let config = home.path().join(".gitconfig");
    tokio::fs::write(
        &config,
        format!("[http]\n\textraHeader = {RELAY_CAPABILITY_HEADER}: {capability}\n"),
    )
    .await?;
    let mut git = command();
    git.current_dir(parent)
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("GIT_CONFIG_GLOBAL", &config)
        .args([
            "-c",
            "protocol.version=0",
            "-c",
            "http.followRedirects=false",
            "-c",
            "fetch.fsckObjects=true",
            "-c",
            "fetch.unpackLimit=1",
            "-c",
            "init.defaultBranch=main",
            "clone",
            "--bare",
            "--quiet",
            "--template=",
            "--",
            &bridge_url,
        ])
        .arg(staged)
        .stdout(Stdio::null());
    tokio::select! {
        status = git.status() => ensure!(status?.success(), "source clone failed"),
        server = async { axum::serve(listener, routes).await } => {
            server?;
            anyhow::bail!("import transport stopped");
        }
    }
    drop(relay_guard);
    drop(home);

    let stats = read_metadata(staged).await?;
    let status = command()
        .arg("--git-dir")
        .arg(staged)
        .args(["config", "--local", "remote.origin.url", source.as_str()])
        .stdout(Stdio::null())
        .status()
        .await?;
    ensure!(status.success(), "could not record clone origin");
    Ok(stats)
}

fn command() -> Command {
    let mut command = Command::new(forged_git::git_executable());
    command
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ALLOW_PROTOCOL", "http")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    command
}

async fn read_metadata(staged: &Path) -> Result<CloneMetadata> {
    let mut git = command();
    git.arg("--git-dir").arg(staged);
    let format = git
        .args(["rev-parse", "--show-object-format"])
        .output()
        .await?;
    ensure!(
        format.status.success() && format.stdout == b"sha1\n",
        "only SHA-1 repositories can be imported"
    );
    let head = tokio::fs::read_to_string(staged.join("HEAD")).await?;
    let default_branch = head
        .trim_end()
        .strip_prefix("ref: refs/heads/")
        .context("unsupported default branch")?;
    ensure!(
        !default_branch.is_empty() && default_branch.len() <= 255,
        "unsupported default branch"
    );
    let mut child = command()
        .arg("--git-dir")
        .arg(staged)
        .args(["for-each-ref", "--format=.", "refs/heads/"])
        .stdout(Stdio::piped())
        .spawn()?;
    let mut output = child
        .stdout
        .take()
        .context("missing Git ref count output")?;
    let mut buffer = [0; 4096];
    let mut branch_count = 0;
    loop {
        let size = output.read(&mut buffer).await?;
        if size == 0 {
            break;
        }
        branch_count += buffer[..size].iter().filter(|byte| **byte == b'\n').count();
    }
    ensure!(
        child.wait().await?.success(),
        "could not count imported branches"
    );
    Ok(CloneMetadata {
        default_branch: default_branch.into(),
        branch_count,
    })
}

async fn client_for(url: &Url) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10));
    Ok(crate::outbound::pin_public_destination(builder, url)
        .await?
        .build()?)
}

#[derive(Clone)]
struct Relay {
    client: reqwest::Client,
    source: Url,
    capability: String,
    stop: CancellationToken,
    authorization: Option<header::HeaderValue>,
}

async fn forward(State(relay): State<Relay>, request: Request) -> Result<Response, StatusCode> {
    let (parts, body) = request.into_parts();
    if parts
        .headers
        .get(RELAY_CAPABILITY_HEADER)
        .is_none_or(|value| value.as_bytes() != relay.capability.as_bytes())
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let mut upstream = relay.source;
    let response_type = match parts.method {
        Method::GET if parts.uri.query() == Some("service=git-upload-pack") => {
            append_path(&mut upstream, &["info", "refs"])?;
            upstream.set_query(Some("service=git-upload-pack"));
            DISCOVERY_TYPE
        }
        Method::POST
            if parts.uri.query().is_none() && content_type(&parts.headers, REQUEST_TYPE) =>
        {
            append_path(&mut upstream, &["git-upload-pack"])?;
            RESULT_TYPE
        }
        _ => return Err(StatusCode::NOT_FOUND),
    };
    let mut request = relay
        .client
        .request(parts.method.clone(), upstream)
        .header(header::ACCEPT, response_type);
    if let Some(authorization) = relay.authorization {
        request = request.header(header::AUTHORIZATION, authorization);
    }
    if parts.method == Method::POST {
        let bytes = tokio::select! {
            _ = relay.stop.cancelled() => return Err(StatusCode::SERVICE_UNAVAILABLE),
            result = to_bytes(body, MAX_NEGOTIATION_BYTES) => result.map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?,
        };
        request = request
            .header(header::CONTENT_TYPE, REQUEST_TYPE)
            .body(bytes);
        if let Some(encoding) = parts.headers.get(header::CONTENT_ENCODING) {
            request = request.header(header::CONTENT_ENCODING, encoding);
        }
    }
    let response = tokio::select! {
        _ = relay.stop.cancelled() => return Err(StatusCode::SERVICE_UNAVAILABLE),
        result = request.send() => result.map_err(|_| StatusCode::BAD_GATEWAY)?,
    };
    if response.status() != StatusCode::OK || !content_type(response.headers(), response_type) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let encoding = response.headers().get(header::CONTENT_ENCODING).cloned();
    let stream = futures_util::stream::try_unfold(
        (response, relay.stop),
        |(mut response, stop)| async move {
            let chunk = tokio::select! {
                _ = stop.cancelled() => anyhow::bail!("import relay stopped"),
                result = response.chunk() => result?,
            };
            Ok(chunk.map(|bytes| (bytes, (response, stop))))
        },
    );
    let mut response = Body::from_stream(stream).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(response_type),
    );
    if let Some(encoding) = encoding {
        response
            .headers_mut()
            .insert(header::CONTENT_ENCODING, encoding);
    }
    Ok(response)
}

fn append_path(url: &mut Url, segments: &[&str]) -> Result<(), StatusCode> {
    url.path_segments_mut()
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .pop_if_empty()
        .extend(segments);
    Ok(())
}

fn content_type(headers: &header::HeaderMap, expected: &str) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case(expected)
        })
}
