use std::{borrow::Cow, fmt, sync::Arc};

use futures_util::{future::BoxFuture, stream::BoxStream};
use sqlx::{
    Describe, Either, Execute, Executor, PgPool, Postgres, Transaction,
    postgres::{PgQueryResult, PgRow, PgStatement, PgTypeInfo},
};

use super::failover::Failover;

#[derive(Clone)]
pub(crate) enum PostgresPool {
    Fixed(PgPool),
    Switching(Arc<Failover>),
}

impl PostgresPool {
    fn current(&self) -> PgPool {
        match self {
            Self::Fixed(pool) => pool.clone(),
            Self::Switching(failover) => failover.pool(),
        }
    }

    pub(crate) async fn begin(&self) -> sqlx::Result<Transaction<'static, Postgres>> {
        self.current().begin().await
    }

    pub(crate) async fn begin_with(
        &self,
        statement: impl Into<Cow<'static, str>>,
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

    fn prepare_with<'e, 'q: 'e>(
        self,
        sql: &'q str,
        parameters: &'e [PgTypeInfo],
    ) -> BoxFuture<'e, sqlx::Result<PgStatement<'q>>>
    where
        'c: 'e,
    {
        (&self.current()).prepare_with(sql, parameters)
    }

    fn describe<'e, 'q: 'e>(self, sql: &'q str) -> BoxFuture<'e, sqlx::Result<Describe<Postgres>>>
    where
        'c: 'e,
    {
        (&self.current()).describe(sql)
    }
}
