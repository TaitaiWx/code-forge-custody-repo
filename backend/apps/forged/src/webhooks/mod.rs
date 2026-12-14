mod proxy;
mod transform;

use std::time::Duration;

use anyhow::{Context, Result};
use forged_store::{DeliveryWebhook, Store, WebhookDelivery};
use hmac::{Hmac, Mac};
use jiff::{SignedDuration, Timestamp};
use reqwest::{Client, ClientBuilder, header::HeaderValue, redirect::Policy};
use sha2::Sha256;
use tokio::{
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval_at, timeout},
};
use tokio_util::sync::CancellationToken;

const CONCURRENT_DELIVERIES: usize = 32;
const POLL_INTERVAL: Duration = Duration::from_secs(2);
const PRUNE_INTERVAL: Duration = Duration::from_secs(3600);
const DATABASE_TIMEOUT: Duration = Duration::from_secs(3);
const RETRY_DELAYS_SECONDS: [i64; 5] = [5, 30, 120, 600, 3600];

#[derive(Clone)]
pub(crate) struct Dispatcher {
    store: Store,
    client_with_internal_access: Option<Client>,
}

impl Dispatcher {
    pub(crate) fn new(store: Store, public_only: bool) -> Result<Self> {
        let client_with_internal_access = if public_only {
            None
        } else {
            Some(
                with_configured_proxy(Self::client_builder())
                    .build()
                    .context("configure webhook HTTP client")?,
            )
        };
        Ok(Self {
            store,
            client_with_internal_access,
        })
    }

    fn client_builder() -> ClientBuilder {
        Client::builder()
            .timeout(Duration::from_secs(10))
            .retry(reqwest::retry::never())
            .redirect(Policy::custom(|attempt| {
                if attempt.previous().len() >= 10 {
                    return attempt.error("too many webhook redirects");
                }
                if attempt
                    .previous()
                    .first()
                    .is_some_and(|original| original.origin() != attempt.url().origin())
                {
                    // The configured origin alone can receive the signed payload.
                    return attempt.stop();
                }
                attempt.follow()
            }))
    }

    pub(crate) async fn run(self, shutdown: CancellationToken) {
        let mut tasks = JoinSet::new();
        let mut poll = interval_at(Instant::now() + POLL_INTERVAL, POLL_INTERVAL);
        let mut prune = interval_at(Instant::now() + PRUNE_INTERVAL, PRUNE_INTERVAL);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        prune.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.cancelled() => break,
                Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = result {
                        eprintln!("could not join webhook delivery: {error}");
                    }
                }
                _ = poll.tick() => {
                    let free = CONCURRENT_DELIVERIES - tasks.len();
                    if free != 0 {
                        match timeout(DATABASE_TIMEOUT, self.store.claim_webhook_deliveries(Timestamp::now(), free as i64)).await {
                            Ok(Ok(deliveries)) => {
                                if shutdown.is_cancelled() {
                                    break;
                                }
                                for delivery in deliveries {
                                    let worker = self.clone();
                                    tasks.spawn(async move {
                                        let id = delivery.id;
                                        if let Err(error) = worker.dispatch(delivery).await {
                                            eprintln!("webhook delivery {id} could not be recorded: {error:#}");
                                        }
                                    });
                                }
                            }
                            Ok(Err(error)) => eprintln!("could not claim pending webhooks: {error:#}"),
                            Err(_) => eprintln!("timed out claiming pending webhooks"),
                        }
                    }
                }
                _ = prune.tick() => {
                    if let Ok(Err(error)) = timeout(DATABASE_TIMEOUT, self.store.prune_webhook_deliveries(Timestamp::now() - SignedDuration::from_hours(24 * 30))).await {
                        eprintln!("could not prune completed webhooks: {error:#}");
                    }
                }
            }
        }
        // A response may already be in flight. Finish bounded operations so
        // the result can be saved while this worker still owns the lease.
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
                eprintln!("could not join webhook delivery: {error}");
            }
        }
    }

    async fn dispatch(&self, delivery: WebhookDelivery) -> Result<()> {
        let hook = timeout(
            DATABASE_TIMEOUT,
            self.store.lookup_delivery_webhook(&delivery),
        )
        .await
        .context("timed out loading webhook")??;

        let (status, message, retry) = match hook {
            Some(hook) if hook.active => match self.send(&hook, &delivery).await {
                Ok(status) if (200..300).contains(&status) => (status, String::new(), false),
                Ok(status) => (status, format!("HTTP {status}"), true),
                Err(error) => (0, format!("{error:#}"), true),
            },
            Some(_) => (0, "webhook disabled".into(), false),
            None => (0, "webhook unavailable".into(), false),
        };
        let retry_at =
            (retry && delivery.attempts.saturating_add(1) < delivery.attempt_max).then(|| {
                let index = delivery
                    .attempts
                    .clamp(0, RETRY_DELAYS_SECONDS.len() as i64 - 1)
                    as usize;
                Timestamp::now() + SignedDuration::from_secs(RETRY_DELAYS_SECONDS[index])
            });
        timeout(
            DATABASE_TIMEOUT,
            self.store
                .complete_webhook_delivery(&delivery, status, &message, retry_at),
        )
        .await
        .context("timed out saving webhook result")??;
        Ok(())
    }

    async fn send(&self, hook: &DeliveryWebhook, delivery: &WebhookDelivery) -> Result<i64> {
        let destination = url::Url::parse(&hook.url).context("invalid webhook URL")?;
        let client = match &self.client_with_internal_access {
            Some(client) => client.clone(),
            None => crate::outbound::pin_public_destination(Self::client_builder(), &destination)
                .await?
                .build()
                .context("configure public webhook HTTP client")?,
        };
        let body = transform::body(&hook.transformer, &delivery.event, &delivery.payload);
        let mut request = client
            .post(destination)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::USER_AGENT, "forged/1.0")
            .header("X-Forged-Event", &delivery.event)
            .header("X-Forged-Delivery", delivery.id.to_string())
            .body(body.into_owned());
        if !hook.secret.is_empty() {
            let mut mac = Hmac::<Sha256>::new_from_slice(hook.secret.as_bytes())
                .expect("HMAC supports any key length");
            mac.update(delivery.payload.as_bytes());
            let mut signature = HeaderValue::from_str(&format!(
                "sha256={}",
                hex::encode(mac.finalize().into_bytes())
            ))?;
            signature.set_sensitive(true);
            request = request.header("X-Forged-Signature", signature);
        }
        let response = request.send().await.map_err(reqwest::Error::without_url)?;
        Ok(i64::from(response.status().as_u16()))
    }
}

pub(crate) fn with_configured_proxy(builder: ClientBuilder) -> ClientBuilder {
    builder.no_proxy().proxy(proxy::from_environment())
}
