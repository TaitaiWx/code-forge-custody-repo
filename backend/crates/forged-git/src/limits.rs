use std::{
    env,
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub tree_bytes: u64,
    pub tree_files: u64,
    pub pack_bytes: u64,
    pub command_deadline: Duration,
    pub pack_deadline: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            tree_bytes: 512 << 20,
            tree_files: 50_000,
            pack_bytes: 256 << 20,
            command_deadline: Duration::from_secs(30),
            pack_deadline: Duration::from_secs(45),
        }
    }
}

impl Limits {
    pub(crate) fn from_env() -> Result<Self> {
        let defaults = Self::default();
        let read =
            |name: &str, default, min, max| read_limit(&format!("MERGE_{name}"), default, min, max);
        Ok(Self {
            tree_bytes: read("MAX_TREE_BYTES", defaults.tree_bytes, 1, 1 << 40)?,
            tree_files: read("MAX_TREE_FILES", defaults.tree_files, 1, 10_000_000)?,
            pack_bytes: read("MAX_PACK_BYTES", defaults.pack_bytes, 12, 64 << 30)?,
            command_deadline: Duration::from_secs(read(
                "COMMAND_SECONDS",
                defaults.command_deadline.as_secs(),
                1,
                3600,
            )?),
            pack_deadline: Duration::from_secs(read(
                "PACK_SECONDS",
                defaults.pack_deadline.as_secs(),
                1,
                3600,
            )?),
        })
    }
}

pub(crate) fn read_limit(name: &str, default: u64, min: u64, max: u64) -> Result<u64> {
    let key = format!("FORGED_GIT_{name}");
    let Some(value) = env::var_os(&key) else {
        return Ok(default);
    };
    let value = value.to_str().with_context(|| format!("invalid {key}"))?;
    parse_limit(&key, value, min, max)
}

pub(crate) struct Budget {
    pub minimum: usize,
    pub maximum: usize,
    pub limit: AtomicUsize,
    pub slots: tokio::sync::Semaphore,
    waiting: AtomicUsize,
    elapsed_us: AtomicU64,
    attempts: AtomicU64,
    reductions: AtomicU64,
}

pub struct AdmissionStats {
    pub limit: usize,
    pub waiting: usize,
    pub elapsed_us: u64,
    pub attempts: u64,
    pub reductions: u64,
}

struct AdmissionTimer<'a>(&'a Budget, Instant);

impl Drop for AdmissionTimer<'_> {
    fn drop(&mut self) {
        let us = u64::try_from(self.1.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.0.elapsed_us.fetch_add(us, Ordering::Relaxed);
        self.0.attempts.fetch_add(1, Ordering::Relaxed);
        self.0.waiting.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Budget {
    pub(crate) fn new(minimum: u64, maximum: u64) -> Self {
        Self {
            minimum: minimum as usize,
            maximum: maximum as usize,
            limit: AtomicUsize::new(maximum as usize),
            slots: tokio::sync::Semaphore::new(maximum as usize),
            waiting: AtomicUsize::new(0),
            elapsed_us: AtomicU64::new(0),
            attempts: AtomicU64::new(0),
            reductions: AtomicU64::new(0),
        }
    }

    pub(crate) fn track_admission(&self) -> impl Drop + '_ {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        AdmissionTimer(self, Instant::now())
    }

    pub(crate) fn set_limit(&self, limit: usize) {
        if self.limit.swap(limit, Ordering::Relaxed) > limit {
            self.reductions.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn stats(&self) -> AdmissionStats {
        AdmissionStats {
            limit: self.limit.load(Ordering::Relaxed),
            waiting: self.waiting.load(Ordering::Relaxed),
            elapsed_us: self.elapsed_us.load(Ordering::Relaxed),
            attempts: self.attempts.load(Ordering::Relaxed),
            reductions: self.reductions.load(Ordering::Relaxed),
        }
    }
}

pub(crate) struct Packing {
    pub packs: Budget,
    pub streams: Budget,
    pub receives: Budget,
    pub wait: Duration,
    pub unpack_limit: String,
}

pub(crate) fn packing() -> Result<&'static Packing> {
    static CONFIG: std::sync::OnceLock<Packing> = std::sync::OnceLock::new();
    if let Some(config) = CONFIG.get() {
        return Ok(config);
    }
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let slots = read_limit(
        "PACK_CONCURRENCY",
        cpus.saturating_mul(2).clamp(2, 32) as u64,
        1,
        128,
    )?;
    let minimum = read_limit("PACK_MIN_CONCURRENCY", pack_floor(slots), 1, slots)?;
    let streams = read_limit("PACK_STREAMS", 48, 1, 1024)?;
    let stream_min = read_limit("PACK_MIN_STREAMS", streams.div_ceil(2), 1, streams)?;
    let wait = read_limit("PACK_WAIT_SECONDS", 30, 1, 300)?;
    let receives = read_limit(
        "RECEIVE_CONCURRENCY",
        cpus.saturating_mul(4).clamp(4, 24) as u64,
        1,
        128,
    )?;
    let receive_min = read_limit("RECEIVE_MIN_CONCURRENCY", pack_floor(receives), 1, receives)?;
    let unpack = read_limit("RECEIVE_UNPACK_LIMIT", 8, 1, 10000)?;
    Ok(CONFIG.get_or_init(|| Packing {
        packs: Budget::new(minimum, slots),
        streams: Budget::new(stream_min, streams),
        receives: Budget::new(receive_min, receives),
        wait: Duration::from_secs(wait),
        unpack_limit: format!("receive.unpackLimit={unpack}"),
    }))
}

fn pack_floor(slots: u64) -> u64 {
    if cfg!(target_os = "linux") {
        slots.div_ceil(4)
    } else {
        slots
    }
}

fn parse_limit(key: &str, value: &str, min: u64, max: u64) -> Result<u64> {
    let value = value
        .trim()
        .parse::<u64>()
        .with_context(|| format!("invalid {key}"))?;
    ensure!(
        (min..=max).contains(&value),
        "{key} must be in {min}..={max}"
    );
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_pack_floor_preserves_a_slot_and_the_explicit_ceiling() {
        for slots in 1..=128 {
            let floor = pack_floor(slots);
            assert!((1..=slots).contains(&floor));
            assert_eq!(floor < slots, cfg!(target_os = "linux") && slots > 1);
        }
    }

    #[test]
    fn validates_inclusive_limits() {
        for value in ["0", "11", "1001", "-1", "x", "", "18446744073709551616"] {
            assert!(parse_limit("budget", value, 12, 1000).is_err());
        }
        assert_eq!(parse_limit("budget", "12", 12, 1000).unwrap(), 12);
        assert_eq!(parse_limit("budget", "1000", 12, 1000).unwrap(), 1000);
    }
}
