use std::{
    collections::HashMap,
    hash::Hash,
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

pub struct CiTiming {
    micros: Option<u128>,
}

impl CiTiming {
    pub fn capture() -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = ENABLED.get_or_init(|| {
            std::env::var_os("FORGED_CI_TRACE_TIMINGS").is_some_and(|value| value == "1")
        });
        Self {
            micros: enabled
                .then(|| rustix::time::clock_gettime(rustix::time::ClockId::Monotonic))
                .and_then(|t| std::time::Duration::try_from(t).ok())
                .map(|t| t.as_micros()),
        }
    }

    pub fn record(&self, stage: &str, id: i64) {
        if let Some(micros) = self.micros {
            eprintln!("ci timing {stage} {id} {micros}");
        }
    }
}

pub fn aimd(limit: usize, min: usize, max: usize, pressure: bool) -> usize {
    if pressure {
        (limit / 2).max(min)
    } else {
        (limit + 1).min(max)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Stalls {
    pub cpu: Option<u64>,
    pub memory: Option<u64>,
    pub io: Option<u64>,
}

impl Stalls {
    pub fn read(group: Option<&Path>) -> Self {
        let stall = |name: &str, level| {
            let file = match group {
                Some(root) => root.join(format!("{name}.pressure")),
                None => Path::new("/proc/pressure").join(name),
            };
            let text = std::fs::read_to_string(file).ok()?;
            stalled_micros(&text, level)
        };
        Self {
            cpu: stall("cpu", "some"),
            memory: stall("memory", "full"),
            io: stall("io", "full"),
        }
    }

    pub fn unavailable(&self) -> bool {
        self.cpu.is_none() && self.memory.is_none() && self.io.is_none()
    }

    fn above(current: Option<u64>, last: Option<u64>, elapsed: Duration, percent: u128) -> bool {
        let interval = elapsed.as_micros();
        interval > 0
            && current.zip(last).is_some_and(|(now, before)| {
                u128::from(now.saturating_sub(before)) * 100 >= interval * percent
            })
    }

    pub fn cpu_busy(&self, previous: &Self, elapsed: Duration, percent: u128) -> bool {
        Self::above(self.cpu, previous.cpu, elapsed, percent)
    }

    pub fn memory_busy(&self, previous: &Self, elapsed: Duration) -> bool {
        Self::above(self.memory, previous.memory, elapsed, 2)
    }

    pub fn io_busy(&self, previous: &Self, elapsed: Duration) -> bool {
        Self::above(self.io, previous.io, elapsed, 10)
    }

    pub fn congested(&self, previous: &Self, elapsed: Duration, cpu_percent: u128) -> bool {
        self.cpu_busy(previous, elapsed, cpu_percent)
            || self.memory_busy(previous, elapsed)
            || self.io_busy(previous, elapsed)
    }
}

pub fn sustained(signal: &mut Option<bool>, current: bool) -> Option<bool> {
    (signal.replace(current) == Some(current)).then_some(current)
}

fn stalled_micros(text: &str, level: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(level)?.strip_prefix(' '))?
        .split_whitespace()
        .find_map(|field| field.strip_prefix("total="))?
        .parse()
        .ok()
}

pub async fn receive_batch<T>(
    queue: &mut tokio::sync::mpsc::Receiver<T>,
    batch: &mut Vec<T>,
    delay: std::time::Duration,
) {
    batch.clear();
    let limit = queue.max_capacity();
    if queue.recv_many(batch, limit).await == 0 {
        return;
    }
    let _ = tokio::time::timeout(delay, async {
        while batch.len() < limit {
            if queue.recv_many(batch, limit - batch.len()).await == 0 {
                break;
            }
        }
    })
    .await;
}

pub struct Batches<K, T>(Mutex<HashMap<K, Weak<T>>>);

impl<K, T> Default for Batches<K, T> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Hash + Eq, T: Default> Batches<K, T> {
    pub fn join(&self, key: K) -> Arc<T> {
        self.register(key, |_| false)
    }

    pub fn take(&self, key: &K) -> Option<Arc<T>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(key)?
            .upgrade()
    }

    fn register(&self, key: K, add: impl FnOnce(&T) -> bool) -> Arc<T> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() >= 128 && map.len() == map.capacity() {
            map.retain(|_, entry| entry.strong_count() != 0);
        }
        let slot = map.entry(key).or_default();
        let group = slot.upgrade().unwrap_or_else(|| {
            let new = Arc::new(T::default());
            *slot = Arc::downgrade(&new);
            new
        });
        if add(&group) {
            *slot = Weak::new();
        }
        group
    }

    pub fn seal(&self, key: &K, batch: &Arc<T>) {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(key)
            .is_some_and(|slot| slot.ptr_eq(&Arc::downgrade(batch)))
        {
            map.remove(key);
        }
    }
}

pub struct Pending<K, T, E> {
    keys: Mutex<Vec<K>>,
    result: tokio::sync::OnceCell<Result<T, Arc<E>>>,
}

impl<K, T, E> Default for Pending<K, T, E> {
    fn default() -> Self {
        Self {
            keys: Mutex::default(),
            result: tokio::sync::OnceCell::new(),
        }
    }
}

pub type InFlight<G, K, T, E> = Batches<G, Pending<K, T, E>>;

impl<G: Hash + Eq + Clone, K: Clone + Ord, T: Clone, E> InFlight<G, K, T, E> {
    pub async fn execute<C, F: Future<Output = Result<T, E>>>(
        &self,
        group: G,
        key: K,
        acquire: impl Future<Output = Result<C, E>>,
        query: impl FnOnce(C, Vec<K>) -> F,
    ) -> Result<T, Arc<E>> {
        let batch = self.register(group.clone(), |pending| {
            let mut keys = pending.keys.lock().unwrap_or_else(|e| e.into_inner());
            keys.push(key);
            keys.len() >= 128
        });
        batch
            .result
            .get_or_init(|| async {
                let connection = acquire.await;
                self.seal(&group, &batch);
                let mut keys = batch.keys.lock().unwrap_or_else(|e| e.into_inner()).clone();
                keys.sort_unstable();
                keys.dedup();
                query(connection.map_err(Arc::new)?, keys)
                    .await
                    .map_err(Arc::new)
            })
            .await
            .clone()
    }
}

#[test]
fn sealed_or_cancelled_batches_do_not_accept_late_arrivals() {
    let groups = Batches::<_, ()>::default();
    let first = groups.join(1);
    assert!(Arc::ptr_eq(&first, &groups.join(1)));
    assert!(!Arc::ptr_eq(&first, &groups.join(2)));
    groups.seal(&1, &first);
    let next = groups.join(1);
    assert!(!Arc::ptr_eq(&first, &next));
    groups.seal(&1, &first);
    assert!(Arc::ptr_eq(&next, &groups.join(1)));
    let abandoned = Arc::downgrade(&next);
    drop(next);
    assert!(!abandoned.ptr_eq(&Arc::downgrade(&groups.join(1))));
}

#[test]
fn live_keys_still_serialize_above_the_cleanup_threshold() {
    let groups = Batches::<usize, ()>::default();
    let held: Vec<_> = (0..512).map(|key| groups.join(key)).collect();
    for (key, lock) in held.iter().enumerate() {
        assert!(Arc::ptr_eq(lock, &groups.join(key)), "key {key}");
    }
}

#[tokio::test]
async fn only_requests_present_before_the_query_share_a_read() {
    let reads = InFlight::default();
    let reads = &reads;
    let (start, wait) = tokio::sync::oneshot::channel();
    let first = reads.execute(
        7,
        11,
        async { wait.await.map_err(|_| ()) },
        |_, keys| async move {
            assert_eq!(keys, [11, 12]);
            let late = reads.execute(7, 11, async { Ok(()) }, |_, _| async { Ok::<_, ()>(2) });
            assert_eq!(late.await, Ok(2));
            Ok(1)
        },
    );
    tokio::pin!(first);
    assert!(tokio::select! { biased; _ = &mut first => false, _ = std::future::ready(()) => true });
    let second = reads.execute(7, 12, async { Ok(()) }, |_, _| async { Ok::<_, ()>(3) });
    tokio::pin!(second);
    assert!(
        tokio::select! { biased; _ = &mut second => false, _ = std::future::ready(()) => true }
    );
    start.send(()).unwrap();
    assert_eq!(first.await, Ok(1));
    assert_eq!(second.await, Ok(1));
}

#[tokio::test]
async fn cancellation_releases_the_next_reader() {
    let reads = InFlight::default();
    let pending = reads.execute(
        1,
        11,
        std::future::pending::<Result<(), ()>>(),
        |_, _| async { Ok(1) },
    );
    let mut pending = Box::pin(pending);
    assert!(
        tokio::select! { biased; _ = &mut pending => false, _ = std::future::ready(()) => true }
    );
    let other = reads.execute(1, 11, async { Ok(()) }, |_, _| async { Ok::<_, ()>(2) });
    tokio::pin!(other);
    assert!(tokio::select! { biased; _ = &mut other => false, _ = std::future::ready(()) => true });
    drop(pending);
    assert_eq!(other.await, Ok(2));
}

#[tokio::test]
async fn failed_acquisition_is_shared_only_with_current_waiters() {
    let reads = InFlight::default();
    let (release, wait) = tokio::sync::oneshot::channel::<Result<(), &str>>();
    let first = reads.execute(1, 11, async { wait.await.unwrap() }, |_, _| async { Ok(1) });
    let second = reads.execute(1, 11, async { Ok(()) }, |_, _| async { Ok(2) });
    let (a, b, _) =
        tokio::join!(biased; first, second, async { release.send(Err("busy")).unwrap() });
    assert_eq!(a, Err(Arc::new("busy")));
    assert_eq!(a, b);
    assert_eq!(
        reads
            .execute(1, 11, async { Ok(()) }, |_, _| async { Ok(3) })
            .await,
        Ok(3)
    );
}

#[test]
fn pressure_uses_elapsed_time_and_independent_counters() {
    let base = Stalls {
        cpu: Some(0),
        memory: Some(0),
        io: Some(0),
    };
    let second = Duration::from_secs(1);
    for sample in [
        Stalls {
            cpu: Some(850000),
            ..Default::default()
        },
        Stalls {
            memory: Some(20000),
            ..Default::default()
        },
        Stalls {
            io: Some(100000),
            ..Default::default()
        },
    ] {
        assert!(sample.congested(&base, second, 85));
        assert!(!sample.congested(&base, second * 2, 85));
        assert!(!base.congested(&sample, second, 85));
    }
    let pool = Stalls {
        cpu: Some(250000),
        ..Default::default()
    };
    assert!(pool.congested(&base, second, 25));
    assert!(!pool.congested(&base, second, 85));
    assert!(!pool.congested(&Stalls::default(), second, 25));
    assert_eq!(
        stalled_micros("some avg10=7.1 total=999\nfull avg10=0.0 total=50", "full"),
        Some(50)
    );
}
