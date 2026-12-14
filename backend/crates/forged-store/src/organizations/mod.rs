mod edit;
mod policy;
mod read;

pub use edit::OrganizationEditor;
pub use policy::{
    GroupApprovals, GroupSecretProtection, OrganizationPolicy, OrganizationPolicySettings,
};
pub use read::{OrganizationDetails, OrganizationReader};

use anyhow::Context;
use jiff::Timestamp;
use serde::{Serialize, Serializer};

use crate::lfs_write::{LfsUploadError, UploadTransaction, storage_query};

const ORG_COLUMNS: &str = "o.id, CAST(o.name AS TEXT) AS name, o.description,
    o.creator_id, o.created_at, o.updated_at, o.parent_id, o.path";
const ANCESTORS: &str = "WITH RECURSIVE ancestors(id, parent_id, distance) AS (
    SELECT id, parent_id, 0 FROM orgs WHERE id = $1
    UNION ALL
    SELECT p.id, p.parent_id, a.distance + 1
    FROM orgs p JOIN ancestors a ON p.id = a.parent_id WHERE a.distance < 19
)";
// UNION terminates even if older data has a cyclic parent link.
const LINEAGE: &str = "WITH RECURSIVE lineage(id, parent_id) AS (
    SELECT id, parent_id FROM orgs WHERE id = $1
    UNION
    SELECT o.id, o.parent_id FROM orgs o JOIN lineage g ON o.id = g.parent_id
)";

#[derive(Clone, Copy)]
pub enum OrganizationLookup<'a> {
    Name(&'a str),
    Path(&'a str),
}

#[derive(Clone, Copy)]
pub enum OrganizationPermission {
    DirectMember,
    DirectAdmin,
    DirectOwner,
    InheritedMember,
    InheritedAdmin,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct OrganizationRecord {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub creator_id: i64,
    #[serde(serialize_with = "serialize_precise_timestamp")]
    pub created_at: String,
    #[serde(serialize_with = "serialize_precise_timestamp")]
    pub updated_at: String,
    pub parent_id: Option<i64>,
    pub path: String,
}

impl OrganizationRecord {
    pub fn created_at_seconds(&self) -> String {
        timestamp(&self.created_at, false)
    }
}

fn timestamp(value: &str, precise: bool) -> String {
    value
        .parse::<Timestamp>()
        .map(|value| {
            if precise {
                value.to_string()
            } else {
                format!("{value:.0}")
            }
        })
        .unwrap_or_else(|_| "0001-01-01T00:00:00Z".into())
}

fn serialize_precise_timestamp<S: Serializer>(
    value: &str,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&timestamp(value, true))
}

#[derive(Debug)]
pub enum OrganizationError {
    Unauthorized,
    Forbidden,
    NotFound,
    UserNotFound,
    NoMembership,
    NameTaken,
    Invalid(&'static str),
    Maintenance,
    ScopeChanged,
    Database(anyhow::Error),
}

impl From<anyhow::Error> for OrganizationError {
    fn from(error: anyhow::Error) -> Self {
        Self::Database(error)
    }
}

impl From<sqlx::Error> for OrganizationError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

impl From<LfsUploadError> for OrganizationError {
    fn from(error: LfsUploadError) -> Self {
        Self::Database(error.into())
    }
}

async fn find_organization(
    tx: &mut UploadTransaction,
    lookup: OrganizationLookup<'_>,
    lock: bool,
) -> Result<OrganizationRecord, OrganizationError> {
    let (filter, value) = match lookup {
        OrganizationLookup::Name(name) => (
            tx.locking_sql("o.name = $1", "o.name = CAST($1 AS citext)"),
            name,
        ),
        OrganizationLookup::Path(path) => ("o.path = $1", path.trim_matches('/')),
    };
    if value.is_empty() || value.contains('\0') {
        return Err(OrganizationError::NotFound);
    }
    let lock = if lock {
        tx.locking_sql("", " FOR NO KEY UPDATE OF o")
    } else {
        ""
    };
    let sql = format!("SELECT {ORG_COLUMNS} FROM orgs o WHERE {filter}{lock}");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(value),
        fetch_optional
    )?
    .ok_or(OrganizationError::NotFound)
}

async fn organization_root(tx: &mut UploadTransaction, id: i64) -> Result<i64, OrganizationError> {
    let sql = format!("{LINEAGE} SELECT id FROM lineage WHERE parent_id IS NULL");
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_optional
    )?
    .ok_or(OrganizationError::ScopeChanged)
}

async fn role(
    tx: &mut UploadTransaction,
    id: i64,
    user: i64,
    inherited: bool,
) -> Result<Option<String>, OrganizationError> {
    let sql = if inherited {
        format!(
            "{ANCESTORS}
            SELECT m.role FROM ancestors a JOIN org_members m ON m.org_id = a.id
            WHERE m.user_id = $2 AND m.role <> '' ORDER BY a.distance LIMIT 1"
        )
    } else {
        "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2 AND role <> ''".into()
    };
    Ok(storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(user),
        fetch_optional
    )
    .context("check organization role")?)
}

fn is_manager(role: Option<&str>) -> bool {
    matches!(role, Some("owner" | "admin"))
}

async fn authorize(
    tx: &mut UploadTransaction,
    org: i64,
    actor: i64,
    site_admin: bool,
    permission: OrganizationPermission,
) -> Result<bool, OrganizationError> {
    use OrganizationPermission::*;
    if site_admin {
        return Ok(true);
    }
    let inherited = matches!(permission, InheritedAdmin | InheritedMember);
    let role = role(tx, org, actor, inherited).await?;
    let manages = is_manager(role.as_deref());
    let allowed = match permission {
        DirectMember | InheritedMember => role.is_some(),
        DirectAdmin | InheritedAdmin => manages,
        DirectOwner => role.as_deref() == Some("owner"),
    };
    if allowed {
        Ok(manages)
    } else {
        Err(OrganizationError::Forbidden)
    }
}

#[test]
fn timestamps_preserve_sort_order_and_api_precision() {
    let raw = "2026-12-15T08:01:02.987654321+08:00";
    let at = raw.parse::<Timestamp>().unwrap();
    assert_eq!(timestamp(raw, false), "2026-12-15T00:01:02Z");
    assert_eq!(timestamp(raw, true), "2026-12-15T00:01:02.987654321Z");
    assert_eq!(format!("{at:.9}"), timestamp(raw, true));
    assert_eq!(
        format!("{:.9}", Timestamp::UNIX_EPOCH),
        "1970-01-01T00:00:00.000000000Z"
    );
}
