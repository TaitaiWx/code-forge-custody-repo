mod failover;
mod pool;

pub(crate) use pool::PostgresPool;

use crate::{Access, CONNECT_TIMEOUT};
use anyhow::{Context, Result, bail, ensure};
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection, PgConnection};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

#[derive(Clone, Copy)]
enum Target {
    Any,
    ReadWrite,
    ReadOnly,
    Primary,
    Standby,
    PreferStandby,
}

struct Server {
    standby: bool,
    read_only: bool,
}

struct Endpoint {
    max_connections: u32,
    options: PgConnectOptions,
    settings: Arc<Vec<(String, String)>>,
    timeout: Duration,
}

impl Target {
    fn parse(value: &str) -> Result<Self> {
        Ok(match value {
            "any" => Self::Any,
            "read-write" => Self::ReadWrite,
            "read-only" => Self::ReadOnly,
            "primary" => Self::Primary,
            "standby" => Self::Standby,
            "prefer-standby" => Self::PreferStandby,
            _ => bail!("invalid PostgreSQL target_session_attrs"),
        })
    }

    fn matches(self, status: Server, access: Access) -> bool {
        if access == Access::ReadWrite && status.read_only {
            return false;
        }
        match self {
            Self::Any => true,
            Self::ReadWrite => !status.read_only,
            Self::ReadOnly => status.read_only,
            Self::Primary => !status.standby,
            Self::Standby | Self::PreferStandby => status.standby,
        }
    }

    fn required(self) -> Self {
        match self {
            Self::PreferStandby => Self::Any,
            target => target,
        }
    }

    fn preferences(&self) -> &[Self] {
        match self {
            Self::PreferStandby => &[Self::Standby, Self::Any],
            target => std::slice::from_ref(target),
        }
    }
}

pub(crate) async fn connect(dsn: &str, access: Access) -> Result<PostgresPool> {
    let (candidates, target) = options(dsn)?;
    let unavailable = "no configured PostgreSQL endpoint accepted the required session mode";
    if let [endpoint] = candidates.as_slice() {
        let (options, snapshots) = endpoint.options_for_pools(target.required(), access, false);
        let regular = tokio::time::timeout(
            endpoint.timeout,
            options.connect_with(endpoint.options.clone()),
        )
        .await
        .context(unavailable)?
        .context(unavailable)?;
        return Ok(PostgresPool::Fixed(pool::Pools {
            regular,
            access: snapshots,
        }));
    }
    let active = select_endpoint(&candidates, target, access)
        .await
        .context(unavailable)?;
    Ok(PostgresPool::Switching(Arc::new(failover::Failover::new(
        candidates, target, access, active,
    ))))
}

impl Endpoint {
    fn switching_pool(&self, target: Target, access: Access) -> pool::Pools {
        let (options, snapshots) = self.options_for_pools(target, access, true);
        pool::Pools {
            regular: options.connect_lazy_with(self.options.clone()),
            access: snapshots,
        }
    }

    fn options_for_pools(
        &self,
        target: Target,
        access: Access,
        switching: bool,
    ) -> (PgPoolOptions, Option<sqlx::PgPool>) {
        let reserved = if self.max_connections >= 4 {
            self.max_connections.div_ceil(8)
        } else {
            0
        };
        let options = |limit| {
            self.pool_options(target, access, switching)
                .max_connections(limit)
        };
        let snapshots =
            (reserved > 0).then(|| options(reserved).connect_lazy_with(self.options.clone()));
        (options(self.max_connections - reserved), snapshots)
    }

    fn pool_options(
        &self,
        target: Target,
        access: Access,
        check_role_on_checkout: bool,
    ) -> PgPoolOptions {
        let settings = Arc::clone(&self.settings);
        let pool = PgPoolOptions::new()
            .acquire_timeout(self.timeout)
            .after_connect(move |connection, _| {
                let settings = Arc::clone(&settings);
                Box::pin(async move {
                    configure(connection, &settings).await?;
                    if !target.matches(server(connection).await?, access) {
                        return Err(sqlx::Error::Protocol(
                            "PostgreSQL target session requirements no longer match".into(),
                        ));
                    }
                    Ok(())
                })
            });
        if check_role_on_checkout {
            // Checking the role also verifies that an idle session responds.
            pool.test_before_acquire(false)
                .before_acquire(move |connection, _| {
                    Box::pin(async move { Ok(target.matches(server(connection).await?, access)) })
                })
        } else {
            pool.test_before_acquire(false)
                .before_acquire(|connection, meta| {
                    Box::pin(async move {
                        if meta.idle_for >= Duration::from_secs(1) {
                            connection.ping().await?;
                        }
                        Ok(true)
                    })
                })
        }
    }
}

async fn select_endpoint(candidates: &[Endpoint], target: Target, access: Access) -> Option<usize> {
    for &target in target.preferences() {
        for (index, endpoint) in candidates.iter().enumerate() {
            if accepts(endpoint, target, access).await {
                return Some(index);
            }
        }
    }
    None
}

async fn accepts(endpoint: &Endpoint, target: Target, access: Access) -> bool {
    tokio::time::timeout(endpoint.timeout, accepted(endpoint, target, access))
        .await
        .is_ok_and(|result| result.unwrap_or(false))
}

async fn accepted(endpoint: &Endpoint, target: Target, access: Access) -> Result<bool> {
    let mut connection = PgConnection::connect_with(&endpoint.options).await?;
    configure(&mut connection, &endpoint.settings).await?;
    let matches = target.matches(server(&mut connection).await?, access);
    connection.close().await?;
    Ok(matches)
}

async fn configure(
    connection: &mut PgConnection,
    settings: &[(String, String)],
) -> Result<(), sqlx::Error> {
    for (name, value) in settings {
        sqlx::query("SELECT pg_catalog.set_config($1, $2, false)")
            .bind(name)
            .bind(value)
            .execute(&mut *connection)
            .await?;
    }
    Ok(())
}

async fn server(connection: &mut PgConnection) -> Result<Server, sqlx::Error> {
    let (standby, read_only) = sqlx::query_as(
        "SELECT pg_catalog.pg_is_in_recovery(),
            pg_catalog.current_setting('transaction_read_only') = 'on'",
    )
    .fetch_one(connection)
    .await?;
    Ok(Server {
        standby,
        read_only: standby || read_only,
    })
}

fn pool_limit(value: Option<&str>) -> Result<u32> {
    value
        .unwrap_or("8")
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|n| (1..=256).contains(n))
        .context("FORGED_POSTGRES_POOL_LIMIT must be in 1..=256")
}

#[test]
fn validates_postgres_pool_budget() {
    assert_eq!(pool_limit(None).unwrap(), 8);
    assert_eq!(pool_limit(Some("16")).unwrap(), 16);
    for value in ["0", "257", "invalid", "-1"] {
        assert!(pool_limit(Some(value)).is_err());
    }
}

fn options(dsn: &str) -> Result<(Vec<Endpoint>, Target)> {
    let (scheme, rest) = dsn.split_once("://").context("expected a PostgreSQL URL")?;
    ensure!(
        matches!(
            scheme.to_ascii_lowercase().as_str(),
            "postgres" | "postgresql"
        ),
        "expected a PostgreSQL URL"
    );
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(end);
    let (user, addresses) = authority
        .rsplit_once('@')
        .map_or(("", authority), |(user, addresses)| {
            (&authority[..user.len() + 1], addresses)
        });
    let max_connections = pool_limit(std::env::var("FORGED_POSTGRES_POOL_LIMIT").ok().as_deref())?;
    let mut candidates = Vec::new();
    let mut target = Target::Any;
    for address in addresses.split(',') {
        let mut url = Url::parse(&format!("postgres://{user}{address}{suffix}"))
            .map_err(|_| anyhow::anyhow!("invalid PostgreSQL endpoint in FORGED_DATABASE_URL"))?;
        let mut parameters = Vec::new();
        let mut settings = Vec::new();
        let mut timeout = CONNECT_TIMEOUT;
        let mut hosts = None;
        let mut ports = None;
        let mut keys = HashSet::new();
        for (name, value) in url.query_pairs() {
            let name = match name.as_ref() {
                "database" => "dbname",
                "ssl-mode" => "sslmode",
                "ssl-root-cert" | "ssl-ca" => "sslrootcert",
                name => name,
            };
            ensure!(
                keys.insert(name.to_owned()),
                "duplicate FORGED_DATABASE_URL parameter {name:?}"
            );
            match name {
                "target_session_attrs" => target = Target::parse(&value)?,
                "host" => hosts = Some(value.split(',').map(str::to_owned).collect::<Vec<_>>()),
                "port" => ports = Some(value.split(',').map(str::to_owned).collect::<Vec<_>>()),
                "search_path"
                | "statement_timeout"
                | "lock_timeout"
                | "idle_in_transaction_session_timeout"
                | "default_transaction_read_only"
                | "default_transaction_isolation"
                | "timezone" => {
                    settings.push((name.to_owned(), value.into_owned()));
                }
                "sslmode"
                | "sslrootcert"
                | "sslcert"
                | "sslkey"
                | "statement-cache-capacity"
                | "hostaddr"
                | "dbname"
                | "user"
                | "password"
                | "application_name"
                | "options" => {
                    parameters.push((name.to_owned(), value.into_owned()));
                }
                "connect_timeout" => {
                    let seconds = value
                        .parse::<u64>()
                        .context("invalid PostgreSQL connect_timeout")?;
                    if seconds > 0 {
                        timeout = CONNECT_TIMEOUT.min(Duration::from_secs(seconds));
                    }
                }
                _ => bail!("unsupported FORGED_DATABASE_URL connection parameter {name:?}"),
            }
        }
        url.set_query(None);
        if !parameters.is_empty() {
            url.query_pairs_mut().extend_pairs(parameters.iter());
        }
        let hosts = hosts.unwrap_or_else(|| vec![String::new()]);
        let ports = ports.unwrap_or_else(|| vec![String::new()]);
        ensure!(
            ports.len() == 1 || ports.len() == hosts.len(),
            "PostgreSQL host and port lists must have equal lengths"
        );
        let settings = Arc::new(settings);
        for (index, host) in hosts.iter().enumerate() {
            let mut endpoint = url.clone();
            let port = &ports[if ports.len() == 1 { 0 } else { index }];
            if !host.is_empty() || !port.is_empty() {
                let mut query = endpoint.query_pairs_mut();
                if !host.is_empty() {
                    query.append_pair("host", host);
                }
                if !port.is_empty() {
                    query.append_pair("port", port);
                }
            }
            let options = endpoint.as_str().parse().map_err(|_| {
                anyhow::anyhow!("invalid PostgreSQL connection options in FORGED_DATABASE_URL")
            })?;
            candidates.push(Endpoint {
                max_connections,
                options,
                settings: Arc::clone(&settings),
                timeout,
            });
        }
    }
    ensure!(!candidates.is_empty(), "no PostgreSQL connection endpoint");
    Ok((candidates, target))
}
