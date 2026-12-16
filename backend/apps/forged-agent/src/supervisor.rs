use crate::{
    Agent,
    docker::{self, Container},
    save,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{env, fs, os::unix::net::UnixDatagram, path::PathBuf, time::Duration};

pub fn notify(message: &[u8]) -> Result<()> {
    let Some(path) = env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let socket = UnixDatagram::unbound()?;
    socket.set_write_timeout(Some(Duration::from_secs(1)))?;
    #[cfg(target_os = "linux")]
    if let Some(name) = path.as_encoded_bytes().strip_prefix(b"@") {
        use std::os::{linux::net::SocketAddrExt, unix::net::SocketAddr};
        socket.send_to_addr(message, &SocketAddr::from_abstract_name(name)?)?;
        return Ok(());
    }
    socket.send_to(message, path)?;
    Ok(())
}

#[derive(Default, PartialEq, Clone, Serialize, Deserialize)]
pub struct Health {
    id: String,
    started: String,
    failures: u8,
    last_recovery: i64,
}
impl Health {
    fn path() -> Result<PathBuf> {
        Ok(
            PathBuf::from(env::var_os("RUNTIME_DIRECTORY").context("missing runtime directory")?)
                .join("health.json"),
        )
    }
    pub fn planned_stop() -> Result<()> {
        crate::remove(&Self::path()?)
    }
    pub fn load() -> Result<Self> {
        let path = Self::path()?;
        if !path.try_exists()? {
            return Ok(Self::default());
        }
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    }
    fn observe(&mut self, c: &Container, now: i64, live: bool) -> Result<bool> {
        let grace =
            c.running && now.saturating_sub(c.started.parse::<jiff::Timestamp>()?.as_second()) < 60;
        if self.id != c.id || self.started != c.started {
            self.id.clone_from(&c.id);
            self.started.clone_from(&c.started);
            self.failures = 0;
        }
        if c.paused || c.restarting || grace || (c.running && live) {
            self.failures = 0;
            return Ok(false);
        }
        self.failures = self.failures.saturating_add(1).min(3);
        Ok((!c.running || self.failures >= 3)
            && !(0..60).contains(&now.saturating_sub(self.last_recovery)))
    }
}
impl Agent {
    pub async fn supervise(&self, health: &mut Health) -> Result<()> {
        let current = self.container().await?;
        let now = jiff::Timestamp::now().as_second();
        let live =
            current.running && !current.paused && !current.restarting && self.api.live().await;
        let mut next = health.clone();
        let recover = next.observe(&current, now, live)?;
        if recover {
            ensure!(
                self.container().await?.same(&current),
                "container changed before recovery"
            );
            next.last_recovery = now;
            next.failures = 0;
        }
        if next != *health {
            save(&Health::path()?, &serde_json::to_vec(&next)?)?;
            *health = next;
        }
        if recover {
            eprintln!("recovering {} running={}", current.id, current.running);
            if current.running {
                docker::command(&["restart", "--timeout", "10", &current.id], 20).await?;
            } else {
                docker::start(&current.id).await?;
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn running() -> Container {
        Container {
            id: "A".into(),
            started: "2026-01-01T00:00:00Z".into(),
            running: true,
            ..Default::default()
        }
    }
    const NOW: i64 = 1767225600 + 100;
    #[test]
    fn startup_and_consecutive_failures() {
        let c = running();
        let mut h = Health::default();
        for t in [0, 5, 10, 60, 65] {
            assert!(!h.observe(&c, NOW - 100 + t, false).unwrap())
        }
        assert!(!h.observe(&c, NOW, true).unwrap());
        for expected in [false, false, true] {
            assert_eq!(h.observe(&c, NOW, false).unwrap(), expected)
        }
    }
    #[test]
    fn exit_and_cooldown_survive_replacement() {
        let mut c = running();
        c.running = false;
        let mut h = Health::default();
        assert!(h.observe(&c, NOW, false).unwrap());
        h.last_recovery = NOW;
        c.id = "B".into();
        assert!(!h.observe(&c, NOW + 59, false).unwrap());
        assert!(h.observe(&c, NOW + 60, false).unwrap());
    }
    #[test]
    fn pause_restart_and_replacement_break_failure_streak() {
        let mut c = running();
        let mut h = Health::default();
        for i in 0..10 {
            if i == 2 {
                c.id = "B".into()
            }
            c.paused = i == 4;
            c.restarting = i == 7;
            assert!(!h.observe(&c, NOW, false).unwrap())
        }
    }
}
