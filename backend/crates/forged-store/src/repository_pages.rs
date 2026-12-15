use crate::{
    Identity, PipelineControlError, Pool, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};
use serde::Serialize;

#[derive(Serialize, sqlx::FromRow)]
pub struct PagePublication {
    pub branch: String,
    pub directory: String,
    pub commit_sha: String,
    pub public_access: bool,
    pub published_at: String,
}

impl Store {
    pub async fn page_publication(&self, repo_id: i64) -> anyhow::Result<Option<PagePublication>> {
        const SQL: &str =
            "SELECT branch,directory,commit_sha,public_access<>0 AS public_access,published_at
                        FROM repository_pages WHERE repo_id=$1";
        Ok(match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(SQL)
                    .bind(repo_id)
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(SQL)
                    .bind(repo_id)
                    .fetch_optional(pool)
                    .await?
            }
        })
    }

    pub async fn set_page_publication(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        mut page: Option<PagePublication>,
    ) -> Result<Option<PagePublication>, PipelineControlError> {
        let mut tx = self.begin_repository_admin_change(repo, actor).await?;
        let at = now();
        if let Some(p) = page.as_mut() {
            if repo.is_archived || (p.public_access && repo.is_private) {
                return Err(PipelineControlError::Forbidden);
            }
            p.published_at = at.clone();
            storage_query!(&mut tx,sqlx::query(
                "INSERT INTO repository_pages(repo_id,branch,directory,commit_sha,public_access,published_at)
                 VALUES($1,$2,$3,$4,$5,$6) ON CONFLICT(repo_id) DO UPDATE SET
                 branch=excluded.branch,directory=excluded.directory,commit_sha=excluded.commit_sha,
                 public_access=excluded.public_access,published_at=excluded.published_at")
                .bind(repo.id).bind(&p.branch).bind(&p.directory).bind(&p.commit_sha).bind(i64::from(p.public_access)).bind(&at),execute)?;
        } else {
            storage_query!(
                &mut tx,
                sqlx::query("DELETE FROM repository_pages WHERE repo_id=$1").bind(repo.id),
                execute
            )?;
        }
        let action = if page.is_some() {
            "pages.publish"
        } else {
            "pages.unpublish"
        };
        storage_query!(&mut tx,sqlx::query("INSERT INTO audit_events(ts,actor_id,actor_name,action,target_type,target_id,detail) VALUES($1,$2,$3,$4,'repo',$5,$6)")
            .bind(&at).bind(actor.id).bind(&actor.username).bind(action).bind(repo.id).bind(serde_json::json!(page).to_string()),execute)?;
        tx.commit().await?;
        Ok(page)
    }
}
