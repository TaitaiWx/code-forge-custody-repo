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

fn amount(key: &str, default: u64) -> Result<u64> {
    let n = match std::env::var(key) {
        Ok(value) => value.parse().with_context(|| format!("invalid {key}"))?,
        Err(std::env::VarError::NotPresent) => return Ok(default),
        Err(error) => return Err(error.into()),
    };
    ensure!((1..=1 << 30).contains(&n), "invalid {key}");
    Ok(n)
}

#[derive(Clone, Copy)]
pub(super) struct VmSpec {
    pub cpu: u64,
    pub memory: u64,
    storage: u64,
}

impl VmSpec {
    pub fn from_env() -> Result<Self> {
        let disk = amount("FORGED_RUNNER_VM_DISK_MIB", 20480)?;
        let storage = amount("FORGED_RUNNER_VM_OVERLAY_MIB", disk)?;
        ensure!(storage <= disk, "VM overlay budget exceeds virtual disk");
        Ok(Self {
            cpu: amount("FORGED_RUNNER_VM_CPUS", 4)?,
            memory: amount("FORGED_RUNNER_VM_MEMORY_MIB", 8192)?,
            storage,
        })
    }
}

#[derive(Clone, Copy)]
struct PoolLimits {
    cpu: u64,
    reserve: u64,
    disk_reserve: u64,
}

impl PoolLimits {
    fn admits(
        self,
        requested: VmSpec,
        total: [u64; 3],
        available: u64,
        memory: u64,
        disk: u64,
    ) -> bool {
        total[0] <= self.cpu
            && requested.memory <= available.saturating_sub(self.reserve)
            && total[1] <= memory.saturating_sub(self.reserve)
            && total[2] <= disk.saturating_sub(self.disk_reserve)
    }
}

pub(super) struct VmBudget {
    directory: PathBuf,
    slots: usize,
    local_slots: usize,
    spec: VmSpec,
    limits: PoolLimits,
}

pub(super) struct VmLease(std::fs::File);

impl Drop for VmLease {
    fn drop(&mut self) {
        if let Err(error) = fs2::FileExt::unlock(&self.0) {
            eprintln!("Failed to release VM lease: {error}");
        }
    }
}

impl VmBudget {
    pub fn new(work: &std::path::Path, spec: VmSpec) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;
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
        let local_cpu = std::thread::available_parallelism()?.get() as u64;
        let pool_cpu = amount("FORGED_RUNNER_VM_POOL_CPUS", local_cpu)?;
        if pool_cpu > local_cpu {
            let status = std::fs::read_to_string("/proc/thread-self/status")?;
            let mask = status
                .lines()
                .find_map(|s| s.strip_prefix("Cpus_allowed:"))
                .context("missing CPU affinity")?;
            let allowed = mask.trim().split(',').try_fold(0u64, |sum, word| {
                u32::from_str_radix(word, 16).map(|v| sum + u64::from(v.count_ones()))
            })?;
            ensure!(pool_cpu <= allowed, "VM pool CPUs exceed host CPU affinity");
        }
        let slots = amount("FORGED_RUNNER_VM_SLOTS", 1)? as usize;
        ensure!(
            slots <= 64 && spec.cpu <= local_cpu.min(pool_cpu),
            "invalid VM slots or CPU request"
        );
        let limits = PoolLimits {
            cpu: pool_cpu,
            reserve: amount("FORGED_RUNNER_VM_RESERVE_MIB", 4096)?,
            disk_reserve: amount("FORGED_RUNNER_VM_DISK_RESERVE_MIB", 0)?,
        };
        let local_slots = slots.min((local_cpu / spec.cpu) as usize);
        eprintln!(
            "VM pool CPUs={pool_cpu}, slots={slots}, local CPUs={local_cpu}, VM CPUs={}, memory={} MiB, disk={} MiB, reserve={} MiB RAM + {} MiB disk",
            spec.cpu, spec.memory, spec.storage, limits.reserve, limits.disk_reserve
        );
        Ok(Self {
            directory,
            slots,
            local_slots,
            spec,
            limits,
        })
    }

    pub fn capacity(&self, concurrency: usize) -> usize {
        self.local_slots.min(concurrency)
    }

    pub async fn reserve(&self) -> Result<Option<VmLease>> {
        use std::io::{Read, Write};
        use std::os::unix::fs::OpenOptionsExt;
        let dir = self.directory.clone();
        let (slots, spec, limits) = (self.slots, self.spec, self.limits);
        tokio::task::spawn_blocking(move || {
            let lock = |name: &str| -> Result<std::result::Result<VmLease, std::fs::File>> {
                let f = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .custom_flags(libc::O_NOFOLLOW)
                    .mode(0o600)
                    .open(dir.join(name))?;
                match fs2::FileExt::try_lock_exclusive(&f) {
                    Ok(()) => Ok(Ok(VmLease(f))),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(Err(f)),
                    Err(e) => Err(e.into()),
                }
            };
            let Ok(_guard) = lock(".forge-admission")? else {
                return Ok(None);
            };
            let mut slot = None;
            let request = [spec.cpu, spec.memory, spec.storage];
            let mut total = request;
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
            if total[0] > limits.cpu {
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
            if !limits.admits(
                spec,
                total,
                field("MemAvailable:")?,
                field("MemTotal:")?,
                fs2::available_space(&dir)? / (1 << 20),
            ) {
                return Ok(None);
            }
            let bytes = request.map(u64::to_le_bytes).concat();
            slot.0.write_all(&bytes)?;
            Ok(Some(slot))
        })
        .await?
    }
}

#[test]
fn vm_pool_keeps_memory_and_storage_headroom() {
    let spec = VmSpec {
        cpu: 4,
        memory: 6144,
        storage: 24576,
    };
    let limits = PoolLimits {
        cpu: 8,
        reserve: 3584,
        disk_reserve: 16384,
    };
    let pair = [8, 12288, 49152];
    assert!(limits.admits(spec, pair, 9728, 15872, 65536));
    assert!(!limits.admits(spec, pair, 9727, 15872, 65536));
    assert!(!limits.admits(spec, pair, 9728, 15871, 65536));
    assert!(!limits.admits(spec, pair, 9728, 15872, 65535));
    assert!(!limits.admits(spec, [9, 12288, 49152], 9728, 15872, 65536));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn vm_slots_are_shared_across_runners_and_released_on_drop() -> Result<()> {
    let pool = tempfile::tempdir()?;
    let runner = |cpu| VmBudget {
        directory: pool.path().to_owned(),
        slots: 3,
        local_slots: 1,
        spec: VmSpec {
            cpu,
            memory: 1,
            storage: 1,
        },
        limits: PoolLimits {
            cpu: 8,
            reserve: 1,
            disk_reserve: 1,
        },
    };
    let mac = runner(4);
    let win = runner(4);
    assert_eq!(mac.capacity(3), 1);
    let first = mac.reserve().await?.context("macOS lease")?;
    let inherited = first.0.try_clone()?;
    let second = win.reserve().await?.context("Windows lease")?;
    assert!(runner(1).reserve().await?.is_none());
    drop(first);
    assert!(runner(4).reserve().await?.is_some());
    drop(inherited);
    drop(second);
    Ok(())
}
