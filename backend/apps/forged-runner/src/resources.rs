use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use forged_concurrency::{Stalls, aimd, sustained};
use tokio::time::{Instant, Interval, MissedTickBehavior};

pub(super) struct Admission {
    minimum: usize,
    maximum: usize,
    timer: Interval,
    group: Option<PathBuf>,
    previous: Option<(Instant, Stalls, Option<Stalls>)>,
    signal: Option<bool>,
}

const SAMPLE_PERIOD: Duration = Duration::from_secs(2);

fn sample_offset(owner: &str) -> Result<Duration> {
    let identity = u128::from_str_radix(owner, 16).context("invalid Runner identity")?;
    Ok(Duration::from_millis(
        (identity % SAMPLE_PERIOD.as_millis()) as u64,
    ))
}

impl Admission {
    pub fn new(maximum: usize, docker: bool, owner: &str, group: Option<PathBuf>) -> Result<Self> {
        let minimum = if cfg!(target_os = "linux") && docker && maximum > 1 {
            match std::env::var("FORGED_RUNNER_MIN_CONCURRENCY") {
                Ok(value) => value
                    .parse()
                    .context("invalid FORGED_RUNNER_MIN_CONCURRENCY")?,
                Err(std::env::VarError::NotPresent) => maximum.div_ceil(2),
                Err(error) => return Err(error.into()),
            }
        } else {
            maximum
        };
        ensure!(
            (1..=maximum).contains(&minimum),
            "Runner minimum concurrency must be between 1 and {maximum}"
        );
        let offset = if minimum < maximum {
            sample_offset(owner)?
        } else {
            Duration::ZERO
        };
        let mut timer = tokio::time::interval_at(Instant::now() + offset, SAMPLE_PERIOD);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        Ok(Self {
            minimum,
            maximum,
            timer,
            group,
            previous: None,
            signal: None,
        })
    }

    pub fn enabled(&self) -> bool {
        self.minimum < self.maximum
    }

    pub async fn tick(&mut self) {
        self.timer.tick().await;
    }

    pub async fn sample(&mut self, limit: usize) -> Option<(usize, &'static str)> {
        let group = self.group.clone();
        let (host, pool) = tokio::task::spawn_blocking(move || {
            (
                Stalls::read(None),
                group.as_deref().map(|path| Stalls::read(Some(path))),
            )
        })
        .await
        .ok()?;
        let now = Instant::now();
        let (then, previous, last_pool) = self.previous.replace((now, host, pool))?;
        let (_, current, pool) = self.previous.as_ref()?;
        if pool.as_ref().is_none_or(Stalls::unavailable) && current.unavailable() {
            self.minimum = self.maximum;
            return (limit != self.maximum).then_some((self.maximum, "unavailable"));
        }
        let elapsed = now.duration_since(then);
        let host_busy = current.congested(&previous, elapsed, 85);
        let pool_busy = pool
            .as_ref()
            .zip(last_pool)
            .is_some_and(|(sample, last)| sample.congested(&last, elapsed, 25));
        let next = self.adjust(limit, host_busy || pool_busy)?;
        let reason = match (host_busy, pool_busy) {
            (true, true) => "host_and_pool_pressure",
            (true, false) => "host_pressure",
            (false, true) => "pool_pressure",
            (false, false) => "recovery",
        };
        Some((next, reason))
    }

    fn adjust(&mut self, limit: usize, congested: bool) -> Option<usize> {
        let congested = sustained(&mut self.signal, congested)?;
        let next = aimd(limit, self.minimum, self.maximum, congested);
        (next != limit).then_some(next)
    }
}

#[tokio::test]
async fn sustained_pressure_drains_slots_and_recovery_is_gradual() {
    let mut budget = Admission::new(8, false, "", None).unwrap();
    budget.minimum = 2;
    assert_eq!(budget.adjust(8, true), None);
    assert_eq!(budget.adjust(8, false), None);
    assert_eq!(budget.adjust(8, true), None);
    assert_eq!(budget.adjust(8, true), Some(4));
    assert_eq!(budget.adjust(4, true), Some(2));
    assert_eq!(budget.adjust(2, true), None);
    assert_eq!(budget.adjust(2, false), None);
    assert_eq!(budget.adjust(2, false), Some(3));
    assert_eq!(budget.adjust(8, false), None);
}

#[test]
fn sampling_is_staggered_within_one_period() {
    let owner = crate::random_hex().unwrap();
    let offset = sample_offset(&owner).unwrap();
    let next = u128::from_str_radix(&owner, 16).unwrap().wrapping_add(1);
    assert!(offset < SAMPLE_PERIOD);
    assert_eq!(offset, sample_offset(&owner).unwrap());
    assert_ne!(offset, sample_offset(&format!("{next:x}")).unwrap());
}
