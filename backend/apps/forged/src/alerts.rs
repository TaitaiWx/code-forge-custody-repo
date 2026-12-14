use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use forged_store::{AlertDelivery, AlertDeliveryPayload, AlertRule, Store};
use jiff::{SignedDuration, Timestamp};
use reqwest::redirect::Policy;
use serde_json::json;
use tokio::{
    sync::{Semaphore, oneshot},
    task::JoinSet,
    time::{Instant, MissedTickBehavior, interval_at, timeout},
};
use tokio_util::sync::CancellationToken;
use url::Url;

const EVALUATE_EVERY: Duration = Duration::from_secs(30);
const POLL_EVERY: Duration = Duration::from_secs(2);
const DATABASE_TIMEOUT: Duration = Duration::from_secs(3);
const CONCURRENT_DELIVERIES: usize = 8;
const RETRY_DELAYS: [i64; 4] = [5, 30, 120, 600];
static DISK_SAMPLE: Semaphore = Semaphore::const_new(1);

pub(crate) async fn run(
    store: Store,
    data_dir: PathBuf,
    public_only: bool,
    stop: CancellationToken,
) {
    tokio::join!(
        evaluate(&store, data_dir, &stop),
        deliver(&store, public_only, &stop),
    );
}

async fn evaluate(store: &Store, data_dir: PathBuf, stop: &CancellationToken) {
    let mut random = [0u8; 16];
    if let Err(error) = getrandom::fill(&mut random) {
        eprintln!("could not create alert evaluator lease token: {error}");
        return;
    }
    let evaluator = hex::encode(random);
    let mut schedule = interval_at(Instant::now(), EVALUATE_EVERY);
    schedule.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = schedule.tick() => {}
        }
        match timeout(
            DATABASE_TIMEOUT,
            store.acquire_alert_evaluator(&evaluator, Timestamp::now()),
        )
        .await
        {
            Ok(Ok(true)) => {
                if let Err(error) = evaluate_once(store, &evaluator, &data_dir, stop).await {
                    eprintln!("alert evaluation failed: {error:#}");
                }
            }
            Ok(Ok(false)) => (),
            Ok(Err(error)) => eprintln!("could not claim alert evaluation: {error:#}"),
            Err(_) => eprintln!("claiming alert evaluation timed out"),
        }
    }
    if let Ok(Err(error)) =
        timeout(DATABASE_TIMEOUT, store.release_alert_evaluator(&evaluator)).await
    {
        eprintln!("could not release alert evaluator: {error:#}");
    }
}

async fn evaluate_once(
    store: &Store,
    evaluator: &str,
    data_dir: &std::path::Path,
    stop: &CancellationToken,
) -> Result<()> {
    let rules = timeout(DATABASE_TIMEOUT, store.enabled_alert_rules()).await??;
    if rules.is_empty() {
        return Ok(());
    }
    let disk = async {
        if rules.iter().any(|rule| rule.metric == "disk_pct") {
            return sample_disk(data_dir.to_owned()).await;
        }
        None
    };
    let samples = async {
        if !rules.iter().any(|rule| rule.metric != "disk_pct") {
            return None;
        }
        match timeout(DATABASE_TIMEOUT, store.alert_metrics()).await {
            Ok(Ok(metrics)) => Some(metrics),
            Ok(Err(error)) => {
                eprintln!("alert metrics unavailable: {error:#}");
                None
            }
            Err(_) => {
                eprintln!("alert metrics timed out");
                None
            }
        }
    };
    let (disk, samples) = tokio::join!(disk, samples);
    let at = Timestamp::now();
    for rule in rules {
        if stop.is_cancelled() {
            break;
        }
        let value = match rule.metric.as_str() {
            "disk_pct" => disk,
            metric => samples.as_ref().and_then(|metrics| metrics.value(metric)),
        };
        if let Some(value) = value {
            match timeout(
                DATABASE_TIMEOUT,
                store.evaluate_alert(evaluator, &rule, value, at),
            )
            .await
            {
                Ok(Ok(())) => (),
                Ok(Err(error)) => eprintln!("could not evaluate alert {}: {error:#}", rule.id),
                Err(_) => eprintln!("evaluation of alert {} timed out", rule.id),
            }
        }
    }
    Ok(())
}

async fn sample_disk(data_dir: PathBuf) -> Option<f64> {
    let slot = DISK_SAMPLE.try_acquire().ok()?;
    let (result, receive) = oneshot::channel();
    // A stuck filesystem syscall must not hold the async worker or shutdown.
    std::thread::Builder::new()
        .name("forged-alert-disk".into())
        .spawn(move || {
            let _slot = slot;
            let _ = result.send(crate::system_observability::disk_usage_percent(&data_dir));
        })
        .ok()?;
    timeout(DATABASE_TIMEOUT, receive).await.ok()?.ok()?
}

async fn deliver(store: &Store, public_only: bool, stop: &CancellationToken) {
    let mut schedule = interval_at(Instant::now() + POLL_EVERY, POLL_EVERY);
    schedule.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            Some(task) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(error) = task {
                    eprintln!("could not join alert delivery: {error}");
                }
            }
            _ = schedule.tick(), if tasks.len() < CONCURRENT_DELIVERIES => {
                let free = (CONCURRENT_DELIVERIES - tasks.len()) as i64;
                match timeout(DATABASE_TIMEOUT, store.claim_alert_deliveries(Timestamp::now(), free)).await {
                    Ok(Ok(deliveries)) => {
                        for delivery in deliveries {
                            let store = store.clone();
                            tasks.spawn(async move {
                                let id = delivery.id;
                                if let Err(error) = dispatch(&store, public_only, delivery).await {
                                    eprintln!("alert delivery {id} unavailable: {error:#}");
                                }
                            });
                        }
                    }
                    Ok(Err(error)) => eprintln!("could not claim alert deliveries: {error:#}"),
                    Err(_) => eprintln!("claiming alert deliveries timed out"),
                }
            }
        }
    }
    while let Some(task) = tasks.join_next().await {
        if let Err(error) = task {
            eprintln!("could not join final alert delivery: {error}");
        }
    }
}

async fn dispatch(store: &Store, public_only: bool, delivery: AlertDelivery) -> Result<()> {
    let payload = timeout(DATABASE_TIMEOUT, store.alert_delivery_payload(&delivery)).await??;
    let retry_at = if delivery.attempts > RETRY_DELAYS.len() as i64 + 1 {
        eprintln!("alert delivery {} exhausted its leases", delivery.id);
        None
    } else if let Some(payload) = payload {
        if let Err(error) = send(public_only, &payload, Some((store, &delivery))).await {
            let retry_at = RETRY_DELAYS
                .get((delivery.attempts - 1) as usize)
                .map(|delay| Timestamp::now() + SignedDuration::from_secs(*delay));
            if retry_at.is_none() {
                eprintln!(
                    "alert delivery {} exhausted retries: {error:#}",
                    delivery.id
                );
            }
            retry_at
        } else {
            None
        }
    } else {
        None
    };
    timeout(
        DATABASE_TIMEOUT,
        store.complete_alert_delivery(&delivery, retry_at),
    )
    .await??;
    Ok(())
}

pub(crate) fn webhook_url(raw: &str) -> Result<Url> {
    let destination = Url::parse(raw).context("invalid alert webhook URL")?;
    ensure!(
        matches!(destination.scheme(), "http" | "https")
            && destination.has_host()
            && destination.username().is_empty()
            && destination.password().is_none(),
        "alert webhook must be an HTTP or HTTPS URL without user information"
    );
    Ok(destination)
}

pub(crate) async fn send_test(public_only: bool, rule: AlertRule) -> Result<()> {
    send(
        public_only,
        &AlertDeliveryPayload {
            name: rule.name,
            metric: rule.metric,
            op: rule.op,
            threshold: rule.threshold,
            webhook_url: rule.webhook_url,
            transformer: rule.transformer,
            state: "test".into(),
            value: rule.last_value,
            fired_at: format!("{:.0}", Timestamp::now()),
        },
        None,
    )
    .await
}

async fn send(
    public_only: bool,
    event: &AlertDeliveryPayload,
    delivery: Option<(&Store, &AlertDelivery)>,
) -> Result<()> {
    let destination = webhook_url(&event.webhook_url)?;
    let builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .retry(reqwest::retry::never())
        .redirect(Policy::none());
    let builder = if public_only {
        crate::outbound::pin_public_destination(builder, &destination).await?
    } else {
        crate::webhooks::with_configured_proxy(builder)
    };
    let body = if event.transformer == "slack" {
        let (emoji, verb) = match event.state.as_str() {
            "firing" => (":fire:", "FIRING"),
            "test" => (":test_tube:", "TEST"),
            _ => (":white_check_mark:", "recovered"),
        };
        json!({"text": format!(
            "{emoji} *{}* {verb} — {} {} {:.2} (current: {:.2})",
            event.name, event.metric, event.op, event.threshold, event.value
        )})
    } else {
        json!({
            "alert": event.name, "metric": event.metric, "op": event.op,
            "threshold": event.threshold, "value": event.value,
            "state": event.state, "fired_at": event.fired_at,
        })
    };
    let mut request = builder
        .build()?
        .post(destination)
        .header(reqwest::header::USER_AGENT, "forged-alerts/1")
        .json(&body);
    if let Some((store, ticket)) = delivery {
        if !timeout(DATABASE_TIMEOUT, store.alert_delivery_current(ticket)).await?? {
            return Ok(());
        }
        request = request.header("X-Forged-Delivery", format!("alert-{}", ticket.id));
    }
    let response = request.send().await.map_err(reqwest::Error::without_url)?;
    ensure!(
        response.status().is_success(),
        "alert webhook returned HTTP {}",
        response.status().as_u16()
    );
    Ok(())
}
