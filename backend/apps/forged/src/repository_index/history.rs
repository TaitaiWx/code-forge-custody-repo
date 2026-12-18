use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use forged_store::ContributorSnapshot;
use jiff::Timestamp;
use tokio::io::BufReader;

use super::tree::read_field;

pub(super) async fn contributors(
    repo: &ReadRepository,
    oid: &str,
) -> Result<Vec<ContributorSnapshot>> {
    let mut log = repo
        .spawn_read(&[
            "log",
            "--no-use-mailmap",
            "--no-decorate",
            "--no-notes",
            "--no-patch",
            "--no-show-signature",
            "--max-count=50000",
            "--encoding=UTF-8",
            "-z",
            "--format=tformat:%ae%x00%an%x00%at",
            oid,
            "--",
        ])
        .await?;
    let mut output = BufReader::new(log.take_stdout().context("git log output unavailable")?);
    let mut result: HashMap<String, ContributorSnapshot> = HashMap::new();
    let (mut email, mut name, mut timestamp) = (Vec::new(), Vec::new(), Vec::new());
    while read_field(&mut output, 0, 64 * 1024, &mut email).await? {
        ensure!(
            read_field(&mut output, 0, 64 * 1024, &mut name).await?,
            "missing Git author name"
        );
        ensure!(
            read_field(&mut output, 0, 32, &mut timestamp).await?,
            "missing Git author time"
        );
        let email = String::from_utf8_lossy(&email);
        let name = String::from_utf8_lossy(&name);
        let key = email.trim().to_lowercase();
        if key.is_empty() && name.trim().is_empty() {
            continue;
        }
        let authored_at = std::str::from_utf8(&timestamp)?.parse::<i64>()?;
        let authored_at = Timestamp::from_second(authored_at).context("invalid Git author time")?;
        // The database key is repository and email, so all anonymous
        // authors share the empty-address row.
        let contributor = result.entry(key).or_insert_with(|| ContributorSnapshot {
            email: email.into_owned(),
            name: name.clone().into_owned(),
            commits: 0,
            last_seen: authored_at,
        });
        contributor.commits += 1;
        if authored_at > contributor.last_seen {
            contributor.last_seen = authored_at;
            contributor.name = name.into_owned();
        }
    }
    ensure!(log.wait().await?.success(), "git log failed");
    let mut contributors: Vec<_> = result.into_values().collect();
    contributors.sort_unstable_by(|left, right| left.email.cmp(&right.email));
    Ok(contributors)
}
