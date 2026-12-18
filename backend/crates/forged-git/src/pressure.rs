use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tokio::{fs, sync::watch};

use crate::limits::{AdmissionStats, Budget, packing};
use forged_concurrency::{Stalls, aimd as target, sustained};

static IO_PRESSURE_SAMPLES: AtomicU64 = AtomicU64::new(0);

pub fn io_pressure_samples() -> u64 {
    IO_PRESSURE_SAMPLES.load(Ordering::Relaxed)
}

static STREAM_BYTES: AtomicU64 = AtomicU64::new(0);

pub fn record_shared_pack_bytes(bytes: usize) {
    STREAM_BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
}

pub fn shared_pack_bytes() -> u64 {
    STREAM_BYTES.load(Ordering::Relaxed)
}

impl AdmissionStats {
    fn delayed_since(&self, last: &Self, wait: Duration, delayed: bool) -> bool {
        if self.waiting == 0 {
            return false;
        }
        let count = self.attempts.wrapping_sub(last.attempts);
        if count == 0 {
            return delayed;
        }
        u128::from(self.elapsed_us.wrapping_sub(last.elapsed_us)) * 2
            >= wait.as_micros() * u128::from(count)
    }
}

#[derive(Default)]
struct StreamRate {
    baseline: Option<u128>,
    congested: bool,
}

impl StreamRate {
    fn slowing(&mut self, queued: bool, bytes: u64, elapsed: Duration) -> bool {
        if !queued || elapsed.is_zero() {
            *self = Self::default();
            return false;
        }
        let rate = u128::from(bytes) * 1_000_000 / elapsed.as_micros().max(1);
        let baseline = self.baseline.get_or_insert(rate);
        let low = rate * 4 < *baseline * 3;
        let sustained = low && self.congested;
        self.congested = low;
        *baseline = (*baseline * 3 + rate) / 4;
        sustained
    }
}

#[derive(Default, Clone, Copy)]
struct Pressure {
    usage: u64,
    periods: u64,
    throttled: u64,
    memory: u64,
    stalls: Stalls,
}

impl Pressure {
    async fn current(root: &Path) -> Result<Self> {
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || Self::read(&root)).await?
    }

    fn read(root: &Path) -> Result<Self> {
        let cpu = std::fs::read_to_string(root.join("cpu.stat"))?;
        let mem = std::fs::read_to_string(root.join("memory.events"))?;
        let value = |text: &str, field: &str| -> Result<u64> {
            text.lines()
                .filter_map(|line| line.split_once(' '))
                .find(|(key, _)| *key == field)
                .and_then(|(_, n)| n.trim().parse().ok())
                .with_context(|| format!("missing cgroup statistic {field}"))
        };
        Ok(Self {
            stalls: Stalls::read(Some(root)),
            usage: value(&cpu, "usage_usec")?,
            periods: value(&cpu, "nr_periods")?,
            throttled: value(&cpu, "nr_throttled")?,
            memory: value(&mem, "high")?.saturating_add(value(&mem, "max")?),
        })
    }

    fn throttled_since(self, last: Self) -> bool {
        let periods = self.periods.saturating_sub(last.periods);
        let throttled = self.throttled.saturating_sub(last.throttled);
        periods >= 5 && throttled.saturating_mul(4) >= periods
    }

    fn memory_pressure(self, last: Self, elapsed: Duration) -> bool {
        self.memory > last.memory || self.stalls.memory_busy(&last.stalls, elapsed)
    }

    fn feedback(self, last: Self, elapsed: Duration, cpus: usize) -> Feedback {
        if self.memory_pressure(last, elapsed) || self.throttled_since(last) {
            return Feedback::Reduce;
        }
        if !self.stalls.cpu_busy(&last.stalls, elapsed, 25) {
            return Feedback::Recover;
        }
        let usage = u128::from(self.usage.saturating_sub(last.usage));
        if !self.stalls.cpu_busy(&last.stalls, elapsed, 50)
            && usage * 4 < elapsed.as_micros() * cpus as u128 * 3
        {
            Feedback::Contended(cpus)
        } else {
            Feedback::Reduce
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feedback {
    Reduce,
    PreserveStreams,
    Hold,
    Contended(usize),
    Recover,
}

impl Feedback {
    fn storage(self, io_busy: Option<bool>) -> Self {
        match io_busy {
            Some(true) => Self::Reduce,
            None if self == Self::Recover => Self::Hold,
            _ => self,
        }
    }

    fn protect_waiters(self, delayed: bool, constrained: bool) -> Self {
        if self == Self::Reduce && delayed && !constrained {
            Self::PreserveStreams
        } else {
            self
        }
    }

    fn stream(self, memory_pressure: bool, backlog: bool, waiting: usize, limit: usize) -> Self {
        if memory_pressure || (backlog && (self != Self::Recover || waiting >= 2 * limit)) {
            Self::Reduce
        } else {
            Self::Recover
        }
    }

    fn receive(self, backlog: bool, busy: bool, saturated: bool) -> Self {
        match self {
            _ if busy && saturated => Self::Reduce,
            Self::Contended(_) if busy || !backlog => Self::Reduce,
            _ => self,
        }
    }

    fn desired(self, budget: &Budget, limit: usize) -> usize {
        if self == Self::Hold {
            return limit;
        }
        if self == Self::PreserveStreams {
            let floor = (budget.maximum * 2).div_ceil(3).max(budget.minimum);
            return target(limit, floor, floor, limit > floor);
        }
        if let Self::Contended(cpus) = self {
            let floor = cpus.min(budget.maximum.div_ceil(2)).max(budget.minimum);
            if limit <= floor {
                return target(limit, budget.minimum, floor, false);
            }
            return target(limit, floor, budget.maximum, true);
        }
        target(limit, budget.minimum, budget.maximum, self == Self::Reduce)
    }
}

fn group_root(cgroup: &str) -> Result<PathBuf> {
    let relative = cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))
        .context("need Linux cgroup v2")?;
    let path = Path::new(relative);
    ensure!(
        path.components()
            .all(|p| matches!(p, std::path::Component::Normal(_))),
        "unexpected cgroup path"
    );
    Ok(Path::new("/sys/fs/cgroup").join(path))
}

pub fn git_concurrency() -> Option<[crate::AdmissionStats; 3]> {
    packing()
        .ok()
        .map(|p| [p.packs.stats(), p.receives.stats(), p.streams.stats()])
}

struct Adjustment<'a>(&'a Budget);

impl Drop for Adjustment<'_> {
    fn drop(&mut self) {
        self.0.set_limit(self.0.maximum);
    }
}

async fn regulate(budget: &Budget, mut changes: watch::Receiver<Feedback>) -> Result<()> {
    let _guard = Adjustment(budget);
    let mut held = budget.slots.acquire_many(0).await?;
    while changes.changed().await.is_ok() {
        let limit = budget.maximum - held.num_permits();
        let desired = changes.borrow_and_update().desired(budget, limit);
        if desired < limit {
            let reduction = u32::try_from(limit - desired)?;
            tokio::select! {
                biased;
                recovered = changes.wait_for(|next| next.desired(budget, limit) > desired) => {
                    if recovered.is_err() {
                        break;
                    }
                }
                permits = budget.slots.acquire_many(reduction) => held.merge(permits?),
            }
        } else if desired > limit {
            drop(held.split(desired - limit));
        }
        budget.set_limit(budget.maximum - held.num_permits());
    }
    Ok(())
}

pub async fn adapt_git_concurrency(database_busy: impl Fn() -> bool) -> Result<()> {
    let config = packing()?;
    if [&config.packs, &config.receives, &config.streams]
        .iter()
        .all(|b| b.minimum == b.maximum)
    {
        return Ok(());
    }
    let root = group_root(&fs::read_to_string("/proc/self/cgroup").await?)?;
    let (packs, pack_pressure) = watch::channel(Feedback::Recover);
    let (pushes, receive_pressure) = watch::channel(Feedback::Recover);
    let (streams, stream_pressure) = watch::channel(Feedback::Recover);
    let sample = async {
        let mut last = Pressure::current(&root).await?;
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let mut io = Some(false);
        let mut saturated = database_busy();
        let mut backlog = false;
        let mut full = false;
        let mut rate = StreamRate::default();
        let mut admissions = config.streams.stats();
        let mut delayed = false;
        let mut sent = shared_pack_bytes();
        let mut at = tokio::time::Instant::now();
        while !packs.is_closed() || !pushes.is_closed() || !streams.is_closed() {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let current = Pressure::current(&root).await?;
            let elapsed = at.elapsed();
            let feedback = current.feedback(last, elapsed, cpus);
            let receives = config.receives.stats();
            let queued = receives.waiting >= receives.limit;
            let busy = database_busy();
            let io_busy = sustained(&mut io, current.stalls.io_busy(&last.stalls, elapsed));
            if io_busy == Some(true) {
                IO_PRESSURE_SAMPLES.fetch_add(1, Ordering::Relaxed);
            }
            let memory = current.memory_pressure(last, elapsed);
            packs.send_replace(match feedback.storage(io_busy) {
                Feedback::Contended(_) => Feedback::Reduce,
                other => other,
            });
            pushes.send_replace(
                feedback
                    .receive(queued && backlog, busy, saturated)
                    .storage(io_busy),
            );
            let occupied = queued && config.receives.slots.available_permits() == 0;
            let bytes = shared_pack_bytes();
            let pending = config.streams.stats();
            delayed = pending.delayed_since(&admissions, config.wait, delayed);
            admissions = pending;
            let slowing = rate.slowing(
                admissions.waiting > 0 && config.streams.slots.available_permits() == 0,
                bytes.wrapping_sub(sent),
                elapsed,
            );
            sent = bytes;
            streams.send_replace(
                feedback
                    .stream(
                        memory,
                        (full && occupied) || slowing,
                        receives.waiting,
                        receives.limit,
                    )
                    .protect_waiters(delayed, memory || current.throttled_since(last)),
            );
            full = occupied;
            backlog = queued;
            saturated = busy;
            at = tokio::time::Instant::now();
            last = current;
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(
        sample,
        regulate(&config.packs, pack_pressure),
        regulate(&config.receives, receive_pressure),
        regulate(&config.streams, stream_pressure)
    )?;
    Ok(())
}

#[tokio::test]
async fn stream_pressure_yields_to_pushes_without_preempting_active_readers() -> Result<()> {
    use crate::read_process::acquire_transfer;
    use tokio::sync::Semaphore;
    let budget = Budget::new(3, 4);
    let turn = Semaphore::new(1);
    let mut active = budget.slots.acquire_many(4).await?;
    let (changes, receiver) = watch::channel(Feedback::Recover);
    let mut control = std::pin::pin!(regulate(&budget, receiver));
    let mut first = std::pin::pin!(acquire_transfer(&turn, &budget.slots));
    let mut next = std::pin::pin!(acquire_transfer(&turn, &budget.slots));
    assert!(futures_util::poll!(&mut first).is_pending());
    assert!(futures_util::poll!(&mut next).is_pending());
    changes.send(Feedback::Reduce)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert_eq!(budget.stats().reductions, 0);
    drop(active.split(2));
    let _first = first.await?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert!(futures_util::poll!(&mut next).is_pending());
    assert_eq!(budget.stats().limit, 3);
    assert_eq!(budget.stats().reductions, 1);
    changes.send(Feedback::Recover)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert!(futures_util::poll!(&mut next).is_ready());
    assert_eq!(budget.stats().limit, 4);
    drop(changes);
    control.await
}

#[test]
fn slow_admissions_preserve_streams_only_while_queued_and_unconstrained() {
    let budget = Budget::new(24, 48);
    let wait = Duration::from_secs(30);
    let start = budget.stats();
    let mut sample = budget.stats();
    sample.waiting = 1;
    sample.attempts = 2;
    sample.elapsed_us = 29_999_999;
    assert!(!sample.delayed_since(&start, wait, true));
    sample.elapsed_us += 1;
    assert!(sample.delayed_since(&start, wait, false));
    assert!(sample.delayed_since(&sample, wait, true));
    sample.waiting = 0;
    assert!(!sample.delayed_since(&start, wait, true));
    let protect = Feedback::Reduce.protect_waiters(true, false);
    assert_eq!(protect.desired(&budget, 48), 32);
    assert_eq!(protect.desired(&budget, 24), 25);
    assert_eq!(protect.desired(&Budget::new(44, 48), 48), 44);
    assert_eq!(
        Feedback::Reduce.protect_waiters(true, true),
        Feedback::Reduce
    );
    assert_eq!(
        Feedback::Recover.protect_waiters(true, false),
        Feedback::Recover
    );
}

#[test]
fn stream_rate_requires_sustained_congestion_in_one_backlog() {
    let mut sample = StreamRate::default();
    let mut slow = |queued, bytes, ms| sample.slowing(queued, bytes, Duration::from_millis(ms));
    assert!(!slow(true, 1000, 1000));
    assert!(!slow(true, 500, 500));
    assert!(!slow(true, 500, 1000));
    assert!(!slow(true, 1000, 1000));
    assert!(!slow(true, 500, 1000));
    assert!(slow(true, 500, 1000));
    assert!(!slow(false, 0, 1000));
    assert!(!slow(true, 100, 1000));
    assert!(!slow(true, 100, 1000));
}

#[test]
fn stream_pressure_requires_memory_events_or_sustained_push_saturation() {
    use Feedback::*;
    assert_eq!(Recover.stream(true, false, 0, 8), Reduce);
    assert_eq!(Reduce.stream(false, false, 20, 8), Recover);
    assert_eq!(Recover.stream(false, true, 15, 8), Recover);
    assert_eq!(Recover.stream(false, true, 16, 8), Reduce);
    assert_eq!(Contended(4).stream(false, true, 8, 8), Reduce);
    assert_eq!(Reduce.stream(false, true, 8, 8), Reduce);
}

#[tokio::test]
async fn repeated_pressure_preserves_priority_over_new_transfers() -> Result<()> {
    let budget = Budget::new(1, 4);
    let busy = budget.slots.acquire_many(4).await?;
    let (changes, receiver) = watch::channel(Feedback::Recover);
    let mut control = std::pin::pin!(regulate(&budget, receiver));
    changes.send(Feedback::Reduce)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    let mut later = std::pin::pin!(budget.slots.acquire_many(3));
    assert!(futures_util::poll!(&mut later).is_pending());
    changes.send(Feedback::Reduce)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    drop(busy);
    assert!(futures_util::poll!(&mut control).is_pending());
    assert_eq!(budget.limit.load(Ordering::Relaxed), 2);
    assert!(futures_util::poll!(&mut later).is_pending());
    changes.send(Feedback::Recover)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert!(futures_util::poll!(&mut later).is_ready());
    drop(changes);
    control.await?;
    assert_eq!(budget.slots.available_permits(), 4);
    Ok(())
}

#[tokio::test]
async fn recovery_releases_partially_reserved_capacity() -> Result<()> {
    let budget = Budget::new(1, 4);
    let busy = budget.slots.acquire_many(3).await?;
    let (changes, receiver) = watch::channel(Feedback::Recover);
    let mut control = std::pin::pin!(regulate(&budget, receiver));
    changes.send(Feedback::Reduce)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert_eq!(budget.slots.available_permits(), 0);
    changes.send(Feedback::Recover)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert_eq!(budget.slots.available_permits(), 1);
    drop(busy);
    drop(changes);
    control.await?;
    assert_eq!(budget.slots.available_permits(), 4);
    Ok(())
}

#[tokio::test]
async fn congested_packs_do_not_block_receive_adaptation() -> Result<()> {
    let packs = Budget::new(1, 4);
    let receives = Budget::new(2, 8);
    let busy = packs.slots.acquire_many(4).await?;
    let (changes, receiver) = watch::channel(Feedback::Recover);
    let mut control = std::pin::pin!(async {
        tokio::try_join!(
            regulate(&packs, receiver.clone()),
            regulate(&receives, receiver)
        )
    });
    changes.send(Feedback::Reduce)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert_eq!(receives.slots.available_permits(), 4);
    assert_eq!(packs.limit.load(Ordering::Relaxed), 4);
    drop(busy);
    assert!(futures_util::poll!(&mut control).is_pending());
    assert_eq!(packs.slots.available_permits(), 2);
    changes.send(Feedback::Recover)?;
    assert!(futures_util::poll!(&mut control).is_pending());
    assert_eq!(packs.slots.available_permits(), 3);
    assert_eq!(receives.slots.available_permits(), 5);
    drop(changes);
    control.await?;
    assert_eq!(packs.slots.available_permits(), 4);
    assert_eq!(receives.limit.load(Ordering::Relaxed), 8);
    Ok(())
}

#[test]
fn pressure_halves_and_recovers_within_budget() {
    assert!(group_root("0::/../another").is_err());
    assert_eq!(group_root("0::/").unwrap(), Path::new("/sys/fs/cgroup"));
    let last = Pressure {
        stalls: Stalls {
            cpu: Some(0),
            ..Stalls::default()
        },
        ..Pressure::default()
    };
    let signal = |sample: Pressure| sample.feedback(last, Duration::from_secs(1), 4);
    assert_eq!(signal(last), Feedback::Recover);
    assert_eq!(
        signal(Pressure {
            periods: 20,
            throttled: 5,
            ..last
        }),
        Feedback::Reduce
    );
    assert_eq!(signal(Pressure { memory: 1, ..last }), Feedback::Reduce);
    assert_eq!(
        signal(Pressure {
            stalls: Stalls {
                cpu: Some(500000),
                ..Stalls::default()
            },
            ..last
        }),
        Feedback::Reduce
    );
    let delayed = Pressure {
        stalls: Stalls {
            cpu: Some(250000),
            ..Stalls::default()
        },
        ..last
    };
    assert_eq!(
        signal(Pressure {
            usage: 3_000_000,
            ..delayed
        }),
        Feedback::Reduce
    );
    assert_eq!(signal(delayed), Feedback::Contended(4));
    let mut limit = 16;
    for (pressure, expected) in [(true, 8), (true, 4), (true, 3), (false, 4), (false, 5)] {
        limit = target(limit, 3, 16, pressure);
        assert_eq!(limit, expected);
    }
    assert_eq!(target(16, 3, 16, false), 16);
}

#[test]
fn receive_recovery_requires_backlog_and_spare_capacity() {
    let feedback = Feedback::Contended(4);
    let budget = Budget::new(3, 12);
    for (backlog, busy) in [(false, false), (false, true), (true, true)] {
        assert_eq!(feedback.receive(backlog, busy, false), Feedback::Reduce);
    }
    assert_eq!(
        Feedback::Recover.receive(true, true, true),
        Feedback::Reduce
    );
    assert_eq!(
        Feedback::Reduce.receive(true, false, false),
        Feedback::Reduce
    );
    let recovery = feedback.receive(true, false, false);
    for (current, expected) in [(12, 6), (6, 4), (4, 4), (3, 4)] {
        assert_eq!(recovery.desired(&budget, current), expected);
    }
    assert_eq!(Feedback::Contended(64).desired(&budget, 6), 6);
    assert_eq!(Feedback::Contended(1).desired(&budget, 3), 3);
    assert_eq!(recovery.desired(&Budget::new(8, 8), 8), 8);
}

#[test]
fn io_pressure_requires_sustained_stalls_and_gradual_recovery() {
    let mut io = Some(false);
    let budget = Budget::new(2, 8);
    let mut limit = 8;
    let mut last = Stalls {
        io: Some(0),
        ..Stalls::default()
    };
    for (total, expected) in [
        (100_000, 8),
        (200_000, 4),
        (400_000, 2),
        (400_000, 2),
        (400_000, 3),
        (400_000, 4),
    ] {
        let sample = Stalls {
            io: Some(total),
            ..Stalls::default()
        };
        let state = sustained(&mut io, sample.io_busy(&last, Duration::from_secs(1)));
        limit = Feedback::Recover.storage(state).desired(&budget, limit);
        assert_eq!(limit, expected);
        assert_eq!(Feedback::Reduce.storage(state), Feedback::Reduce);
        last = sample;
    }
}
