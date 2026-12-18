use std::{fmt, sync::Arc};

use futures_util::{future::BoxFuture, stream::BoxStream};
use sqlx::{
    Either, Execute, Executor, PgPool, Postgres, SqlStr, Transaction,
    postgres::{PgQueryResult, PgRow, PgStatement, PgTypeInfo},
};

use super::failover::Failover;

#[derive(Clone)]
pub(crate) enum PostgresPool {
    Fixed(Pools),
    Switching(Arc<Failover>),
}

#[derive(Clone)]
pub(crate) struct Pools {
    pub(super) regular: PgPool,
    pub(super) access: Option<PgPool>,
}

impl Pools {
    pub(super) fn close(&self) -> impl Future<Output = ()> + '_ {
        let regular = self.regular.close();
        let access = self.access.as_ref().map(PgPool::close);
        async move {
            tokio::join!(regular, async {
                if let Some(close) = access {
                    close.await;
                }
            });
        }
    }
}

impl PostgresPool {
    fn pools(&self) -> Pools {
        match self {
            Self::Fixed(pool) => pool.clone(),
            Self::Switching(failover) => failover.pool(),
        }
    }

    pub(crate) fn current(&self) -> PgPool {
        self.pools().regular
    }

    pub(crate) fn snapshot_pool(&self) -> PgPool {
        let pools = self.pools();
        match pools.access {
            Some(access)
                if access.num_idle() == 0
                    && access.size() == access.options().get_max_connections()
                    && pools.regular.num_idle() > 1 =>
            {
                pools.regular
            }
            Some(access) => access,
            None => pools.regular,
        }
    }

    pub(crate) fn metrics(&self) -> (u32, u32, usize) {
        let pools = self.pools();
        std::iter::once(pools.regular).chain(pools.access).fold(
            (0, 0, 0),
            |(limit, size, idle), pool| {
                (
                    limit + pool.options().get_max_connections(),
                    size + pool.size(),
                    idle + pool.num_idle(),
                )
            },
        )
    }

    pub(crate) async fn begin(&self) -> sqlx::Result<Transaction<'static, Postgres>> {
        self.current().begin().await
    }

    pub(crate) async fn begin_with(
        &self,
        statement: &'static str,
    ) -> sqlx::Result<Transaction<'static, Postgres>> {
        self.current().begin_with(statement).await
    }

    pub(crate) async fn monitor(&self) {
        if let Self::Switching(failover) = self {
            failover.run().await;
        }
    }
}

impl fmt::Debug for PostgresPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresPool").finish_non_exhaustive()
    }
}

// SQLx's pool executor clones its own handle. Each query or stream therefore
// stays with the pool selected at its start, just like an explicit transaction.
impl<'c> Executor<'c> for &PostgresPool {
    type Database = Postgres;

    fn fetch_many<'e, 'q: 'e, E>(
        self,
        query: E,
    ) -> BoxStream<'e, sqlx::Result<Either<PgQueryResult, PgRow>>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        (&self.current()).fetch_many(query)
    }

    fn fetch_optional<'e, 'q: 'e, E>(self, query: E) -> BoxFuture<'e, sqlx::Result<Option<PgRow>>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Postgres>,
    {
        (&self.current()).fetch_optional(query)
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        parameters: &'e [PgTypeInfo],
    ) -> BoxFuture<'e, sqlx::Result<PgStatement>>
    where
        'c: 'e,
    {
        (&self.current()).prepare_with(sql, parameters)
    }
}
