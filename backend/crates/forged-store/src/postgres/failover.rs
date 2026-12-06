use std::sync::RwLock;
use std::time::Duration;

use anyhow::Result;
use sqlx::PgPool;
use tokio::time::{MissedTickBehavior, interval, timeout};

use crate::migrations::check_postgres_schema;

use super::{Access, CONNECT_TIMEOUT, Endpoint, Target, accepts};

const INTERVAL: Duration = Duration::from_secs(1);

pub(crate) struct Failover {
    endpoints: Vec<Endpoint>,
    access: Access,
    target: Target,
    active: RwLock<(usize, PgPool)>,
}

impl Failover {
    pub(super) fn new(
        endpoints: Vec<Endpoint>,
        target: Target,
        access: Access,
        active: usize,
    ) -> Self {
        let pool = endpoints[active].pool(current_target(target), access, true);
        Self {
            endpoints,
            access,
            target,
            active: RwLock::new((active, pool)),
        }
    }

    pub(super) fn pool(&self) -> PgPool {
        self.active
            .read()
            .expect("read active PostgreSQL pool")
            .1
            .clone()
    }

    pub(super) async fn run(&self) {
        let mut ticks = interval(INTERVAL);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let (active, pool) = self
                .active
                .read()
                .expect("read active PostgreSQL pool")
                .clone();
            if pool.acquire().await.is_ok() {
                continue;
            }
            let target = current_target(self.target);
            // A busy pool can also time out. Confirm that the original server
            // has stopped accepting suitable sessions before replacing it.
            if accepts(&self.endpoints[active], target, self.access).await {
                continue;
            }
            let Some((next, replacement)) = self.find_replacement(active, target).await else {
                continue;
            };
            let previous = {
                let mut route = self.active.write().expect("switch active PostgreSQL pool");
                if route.0 != active {
                    continue;
                }
                let (_, previous) = std::mem::replace(&mut *route, (next, replacement));
                // Mark it closed synchronously so queued acquisitions wake up.
                drop(previous.close());
                previous
            };
            // Old requests keep their original connections. They cannot use up
            // permits in the new pool, even if the failed host stops responding.
            tokio::spawn(async move {
                let _ = timeout(CONNECT_TIMEOUT, previous.close()).await;
            });
            eprintln!(
                "PostgreSQL pool switched to configured endpoint {}",
                next + 1
            );
        }
    }

    async fn find_replacement(&self, active: usize, target: Target) -> Option<(usize, PgPool)> {
        for &preferred in self.target.preferences() {
            for (index, endpoint) in self.endpoints.iter().enumerate() {
                if index == active || !accepts(endpoint, preferred, self.access).await {
                    continue;
                }
                let replacement = endpoint.pool(target, self.access, true);
                if timeout(endpoint.timeout, self.verify_replacement(&replacement))
                    .await
                    .is_ok_and(|result| result.is_ok())
                {
                    return Some((index, replacement));
                }
            }
        }
        None
    }

    async fn verify_replacement(&self, pool: &PgPool) -> Result<()> {
        let mut connection = pool.acquire().await?;
        if self.access == Access::ReadWrite {
            check_postgres_schema(&mut connection).await?;
        }
        Ok(())
    }
}

fn current_target(target: Target) -> Target {
    match target {
        Target::PreferStandby => Target::Any,
        target => target,
    }
}
