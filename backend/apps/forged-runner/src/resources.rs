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
    pub fn new(maximum: usize, local: bool, owner: &str, group: Option<PathBuf>) -> Result<Self> {
        let minimum = if cfg!(target_os = "linux") && local && maximum > 1 {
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

pub(super) struct VmBudget {
    directory: PathBuf,
    slots: usize,
    cpu: u64,
    memory: u64,
    reserve: u64,
    storage: u64,
}

impl VmBudget {
    pub fn new(work: &std::path::Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
        fn amount(key: &str, default: u64) -> Result<u64> {
            let n = match std::env::var(key) {
                Ok(v) => v.parse::<u64>().with_context(|| format!("invalid {key}"))?,
                Err(std::env::VarError::NotPresent) => default,
                Err(e) => return Err(e.into()),
            };
            ensure!((1..=1 << 30).contains(&n), "invalid {key}");
            Ok(n)
        }
        let directory = std::env::var_os("FORGED_RUNNER_VM_POOL")
            .map(PathBuf::from)
            .unwrap_or_else(|| work.to_owned());
        let info = directory.symlink_metadata()?;
        ensure!(
            directory.is_absolute()
                && info.is_dir()
                && info.mode() & 0o022 == 0
                && (info.uid() == 0 || info.uid() == unsafe { libc::geteuid() }),
            "VM pool requires a protected, absolute directory"
        );
        let cpu = amount("FORGED_RUNNER_VM_CPUS", 4)? as usize;
        let available = std::thread::available_parallelism()?.get();
        let slots = amount("FORGED_RUNNER_VM_SLOTS", 1)? as usize;
        ensure!(
            slots <= 64 && cpu <= available,
            "invalid VM slots or CPU request"
        );
        Ok(Self {
            directory,
            slots,
            cpu: cpu as u64,
            memory: amount("FORGED_RUNNER_VM_MEMORY_MIB", 8192)?,
            reserve: amount("FORGED_RUNNER_VM_RESERVE_MIB", 4096)?,
            storage: amount("FORGED_RUNNER_VM_DISK_MIB", 20480)?,
        })
    }

    pub async fn reserve(&self) -> Result<Option<std::fs::File>> {
        use std::io::{Read, Write};
        use std::os::unix::fs::OpenOptionsExt;
        let cpu = self.cpu;
        let dir = self.directory.clone();
        let (slots, memory, reserve, storage) =
            (self.slots, self.memory, self.reserve, self.storage);
        tokio::task::spawn_blocking(move || {
            let lock = |name: &str| -> Result<std::result::Result<std::fs::File, std::fs::File>> {
                let f = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .custom_flags(libc::O_NOFOLLOW)
                    .mode(0o600)
                    .open(dir.join(name))?;
                match fs2::FileExt::try_lock_exclusive(&f) {
                    Ok(()) => Ok(Ok(f)),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(Err(f)),
                    Err(e) => Err(e.into()),
                }
            };
            let Ok(_guard) = lock(".forge-admission")? else {
                return Ok(None);
            };
            let mut slot = None;
            let mut total = [cpu, memory, storage];
            for i in 0..slots {
                match lock(&format!(".forge-vm-{i}"))? {
                    Ok(f) if slot.is_none() => slot = Some(f),
                    Ok(_) => {}
                    Err(mut active) => {
                        let mut bytes = [0u8; 24];
                        active.read_exact(&mut bytes)?;
                        for (sum, n) in total.iter_mut().zip(bytes.chunks_exact(8)) {
                            *sum = sum.saturating_add(u64::from_le_bytes(n.try_into()?));
                        }
                    }
                }
            }
            let Some(mut slot) = slot else {
                return Ok(None);
            };
            if total[0] > std::thread::available_parallelism()?.get() as u64 {
                return Ok(None);
            }
            let mem = std::fs::read_to_string("/proc/meminfo")?;
            let field = |key: &str| -> Result<u64> {
                Ok(mem
                    .lines()
                    .find_map(|line| line.strip_prefix(key))
                    .and_then(|s| s.split_whitespace().next())
                    .context("missing host memory counter")?
                    .parse::<u64>()?
                    / 1024)
            };
            if field("MemAvailable:")? < reserve + memory
                || field("MemTotal:")? < reserve.saturating_add(total[1])
                || fs2::available_space(&dir)? / (1 << 20) < total[2]
            {
                return Ok(None);
            }
            let bytes = [cpu, memory, storage].map(u64::to_le_bytes).concat();
            slot.write_all(&bytes)?;
            Ok(Some(slot))
        })
        .await?
    }
}
