use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, StatusCode, header, redirect::Policy};
use serde::Deserialize;
use tokio::{net::TcpListener, time::timeout};
use tokio_util::sync::CancellationToken;

use crate::{
    Config,
    infrastructure::{HttpControl, serve_application},
};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) async fn run() -> Result<()> {
    let data = tempfile::Builder::new()
        .prefix("forged-self-test-")
        .tempdir()
        .context("create temporary Forge data directory")?;
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .context("bind temporary Forge HTTP listener")?;
    let address = listener.local_addr()?;
    let config = Config {
        data_dir: data.path().into(),
        http_addr: address.to_string(),
        ssh_addr: "127.0.0.1:0".into(),
        db_driver: "sqlite".into(),
        ci_require_external_runner: true,
        backup_schedule_hours: 0,
        ..Config::default()
    };
    let stop = CancellationToken::new();
    let serve = serve_application(
        &config,
        true,
        true,
        HttpControl {
            listener: Some(listener),
            shutdown: stop.clone(),
        },
    );
    tokio::pin!(serve);

    // Bind before migrating so the loopback request can wait for the real
    // application without choosing and releasing an ephemeral port.
    let probe = tokio::select! {
        result = &mut serve => {
            result.context("start temporary Forge instance")?;
            bail!("temporary Forge instance exited before the readiness check");
        }
        result = timeout(STARTUP_TIMEOUT, check_application(address)) => result,
    };
    stop.cancel();
    let shutdown = timeout(SHUTDOWN_TIMEOUT, &mut serve).await;
    probe.context("temporary Forge instance did not become ready within 30 seconds")??;
    shutdown.context("temporary Forge instance did not stop within 10 seconds")??;
    data.close()
        .context("remove temporary Forge data directory")?;
    println!("forged self-test OK: SQLite schema, HTTP and SSH startup, and metrics");
    Ok(())
}

#[derive(Deserialize)]
struct SetupStatus {
    needs_setup: bool,
}

async fn check_application(address: SocketAddr) -> Result<()> {
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .build()
        .context("create loopback HTTP client")?;
    let base = format!("http://{address}");
    let ready = client
        .get(format!("{base}/readyz"))
        .send()
        .await
        .context("request Forge readiness")?;
    if ready.status() != StatusCode::OK {
        let status = ready.status();
        let details = ready.text().await.context("read Forge readiness details")?;
        bail!("Forge readiness returned {status}: {details}");
    }
    let setup = client
        .get(format!("{base}/api/setup/status"))
        .send()
        .await
        .context("request Forge setup status")?
        .error_for_status()?
        .bytes()
        .await?;
    let setup: SetupStatus = serde_json::from_slice(&setup).context("decode Forge setup status")?;
    ensure!(
        setup.needs_setup,
        "temporary Forge database is already initialized"
    );

    let web = client
        .head(format!("{base}/"))
        .send()
        .await
        .context("request Forge web frontend")?;
    if crate::http::web_root().is_none() {
        ensure!(
            web.status() == StatusCode::NOT_FOUND,
            "unexpected Web page in API-only mode"
        );
    } else {
        ensure!(
            web.status() == StatusCode::OK
                && web
                    .headers()
                    .get(header::CONTENT_TYPE)
                    .is_some_and(|value| { value.as_bytes().starts_with(b"text/html") }),
            "Forge did not serve the web frontend"
        );
    }
    let metrics = client
        .get(format!("{base}/metrics"))
        .send()
        .await
        .context("scrape Forge metrics")?
        .error_for_status()?
        .text()
        .await?;
    ensure!(
        metrics
            .lines()
            .any(|line| line == "forged_ci_local_queued_jobs 0"),
        "Forge did not export the local CI queue metric"
    );
    Ok(())
}
