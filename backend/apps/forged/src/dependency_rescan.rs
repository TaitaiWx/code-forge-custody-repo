use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{TimeDelta, Utc};
use forged_store::{DEPENDENCY_RESCAN_TIMEOUT, DependencyRescanPackage, Store};
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_util::sync::CancellationToken;

use crate::Config;

mod osv;

pub(crate) use osv::Client;

pub(crate) fn source(config: &Config) -> Result<Option<String>> {
    Ok(osv::Endpoint::configured(&config.osv_rescan_url)?.map(|endpoint| endpoint.source))
}

pub(crate) async fn run(
    store: Store,
    client: Option<Client>,
    rescan_interval: Duration,
    shutdown: CancellationToken,
) {
    let Some(client) = client else {
        return;
    };
    let mut events = interval(Duration::from_secs(2));
    events.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = events.tick() => {}
        }
        if let Err(error) = process(&store, &client, rescan_interval, &shutdown).await {
            eprintln!("dependency advisory rescan: {error:#}");
        }
    }
}

async fn process(
    store: &Store,
    client: &Client,
    interval: Duration,
    shutdown: &CancellationToken,
) -> Result<()> {
    let source = client.source();
    let Some(claim) = store
        .claim_dependency_rescan(source, Utc::now(), interval)
        .await?
    else {
        return Ok(());
    };
    let scan = async {
        let inventory: Vec<DependencyRescanPackage> =
            serde_json::from_str(&claim.inventory).context("invalid saved dependency inventory")?;
        client.recheck(&inventory).await
    };
    let result = tokio::select! {
        biased;
        _ = shutdown.cancelled() => {
            return timeout(Duration::from_secs(2), store.release_dependency_rescan(&claim))
                .await.context("release dependency rescan on shutdown")?;
        }
        result = timeout(DEPENDENCY_RESCAN_TIMEOUT, scan) => result,
    };
    let now = Utc::now();
    match result {
        Ok(Ok(report)) => {
            let next = now
                .checked_add_signed(TimeDelta::from_std(interval)?)
                .context("dependency rescan interval is too large")?;
            store
                .complete_dependency_rescan(&claim, source, now, next, &report)
                .await
        }
        _ => {
            store
                .fail_dependency_rescan(&claim, source, now, now + TimeDelta::minutes(1))
                .await
        }
    }
}
