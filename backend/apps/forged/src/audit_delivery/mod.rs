mod transport;

use std::time::Duration;

use anyhow::{Context, Result};
use forged_store::{AuditDelivery, AuditDeliveryOutcome, Store};
use jiff::Timestamp;
use tokio::{
    task::JoinSet,
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_util::sync::CancellationToken;

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const DATABASE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_IN_FLIGHT: usize = 8;

pub(crate) struct Dispatcher {
    store: Store,
    transport: transport::Transport,
}

impl Dispatcher {
    pub(crate) fn new(store: Store) -> Result<Self> {
        Ok(Self {
            store,
            transport: transport::Transport::new()?,
        })
    }

    pub(crate) async fn run(self, stop: CancellationToken) {
        let mut ticker = interval(POLL_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut jobs = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                Some(result) = jobs.join_next() => report_result(result),
                _ = ticker.tick() => {
                    let free = MAX_IN_FLIGHT - jobs.len();
                    if free == 0 {
                        continue;
                    }
                    match timeout(DATABASE_TIMEOUT, self.claim(free as i64)).await {
                        Ok(Ok(deliveries)) => {
                            for delivery in deliveries {
                                let store = self.store.clone();
                                let transport = self.transport.clone();
                                jobs.spawn(deliver(store, transport, delivery));
                            }
                        }
                        Ok(Err(error)) => eprintln!("could not claim audit deliveries: {error:#}"),
                        Err(_) => eprintln!("timed out claiming audit deliveries"),
                    }
                }
            }
        }
        while let Some(result) = jobs.join_next().await {
            report_result(result);
        }
    }

    async fn claim(&self, limit: i64) -> Result<Vec<AuditDelivery>> {
        // Browser setup may enable the durable dispatcher after the listener
        // starts. Avoid issuing an UPDATE on each tick when inactive, especially on SQLite.
        if self.store.audit_delivery_engine().await? != "rust" {
            return Ok(Vec::new());
        }
        self.store
            .claim_audit_deliveries(Timestamp::now(), limit)
            .await
    }
}

fn report_result(result: Result<Result<()>, tokio::task::JoinError>) {
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => eprintln!("audit delivery state could not be recorded: {error:#}"),
        Err(error) => eprintln!("could not join audit delivery: {error}"),
    }
}

async fn deliver(
    store: Store,
    transport: transport::Transport,
    delivery: AuditDelivery,
) -> Result<()> {
    let payload = timeout(DATABASE_TIMEOUT, store.audit_delivery_payload(&delivery))
        .await
        .context("timed out loading audit delivery")??;
    let result = match payload {
        Some(payload) if payload.config.accepts(&payload.event.event.action) => {
            Some(if delivery.attempts_exhausted() {
                Err(transport::Failure::Rejected(
                    "audit delivery retry limit reached".into(),
                ))
            } else {
                transport.send(payload).await
            })
        }
        _ => None,
    };
    let outcome = match &result {
        None => AuditDeliveryOutcome::Skipped,
        Some(Ok(())) => AuditDeliveryOutcome::Delivered,
        Some(Err(transport::Failure::Rejected(message))) => AuditDeliveryOutcome::Rejected(message),
        Some(Err(transport::Failure::Retry(message))) => AuditDeliveryOutcome::Retry(message),
    };
    if result.as_ref().is_some_and(Result::is_err) {
        eprintln!(
            "audit delivery {} to sink {} failed",
            delivery.id, delivery.sink_id
        );
    }
    timeout(
        DATABASE_TIMEOUT,
        store.complete_audit_delivery(delivery, outcome),
    )
    .await
    .context("timed out recording audit delivery")?
}
