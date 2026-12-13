mod git;

use std::{collections::BTreeMap, future::Future, sync::Arc};

use anyhow::{Result, ensure};
use forged_git::ReadRepository;
use url::Url;

use super::AttemptLocks;
use git::{PushResult, Source, Transport};

const BATCH_SIZE: usize = 32;

struct Change {
    name: String,
    before: Option<String>,
    after: Option<String>,
}

pub(super) async fn sync<F, Fut>(
    repo: &ReadRepository,
    locks: Arc<AttemptLocks>,
    dest: &Url,
    mirror: &super::PushMirror,
    credential: &str,
    mut checkpoint: F,
) -> Result<usize>
where
    F: FnMut(BTreeMap<String, String>) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let previous = &mirror.synced_refs;
    let source = Source::read(repo).await?;
    let git = Transport::prepare(&source, locks, dest, &mirror.config.username, credential).await?;
    let local = git.source_refs(&source).await?;
    let mut remote = git.remote_refs(source.format, &[]).await?;
    let mut tracked: BTreeMap<_, _> = previous
        .iter()
        .filter(|(name, oid)| mirror_ref(name) && source.format.valid_oid(oid))
        .filter(|(name, _)| local.contains_key(*name) || remote.contains_key(*name))
        .map(|(name, oid)| (name.clone(), oid.to_ascii_lowercase()))
        .collect();

    let mut conflicts = 0;
    let mut prunes = Vec::new();
    if mirror.config.prune_deleted {
        for (name, oid) in &tracked {
            if local.contains_key(name) {
                continue;
            }
            if remote.get(name) != Some(oid) {
                conflicts += 1;
                continue;
            }
            remote.remove(name);
            prunes.push(Change {
                name: name.clone(),
                before: Some(oid.clone()),
                after: None,
            });
        }
    }

    let mut updates = Vec::new();
    for (name, want) in &local {
        let current = remote.get(name);
        if current == Some(want) {
            tracked.insert(name.clone(), want.clone());
            continue;
        }
        if let Some(current) = current {
            if !mirror.config.overwrite_diverged
                && (!name.starts_with("refs/heads/") || !git.is_ancestor(current, want).await?)
            {
                conflicts += 1;
                continue;
            }
        } else if path_conflict(name, &remote) {
            conflicts += 1;
            continue;
        }
        updates.push(Change {
            name: name.clone(),
            before: current.cloned(),
            after: Some(want.clone()),
        });
    }

    if &tracked != previous {
        checkpoint(tracked.clone()).await?;
    }
    let mut atomic = true;
    // Prune first so a branch can change from topic to topic/fix or vice versa.
    for changes in [prunes, updates] {
        for batch in changes.chunks(BATCH_SIZE) {
            let mut pending = batch;
            while !pending.is_empty() {
                let count = if atomic { pending.len() } else { 1 };
                let (attempt, rest) = pending.split_at(count);
                match git.push(attempt, count > 1).await? {
                    PushResult::AtomicUnsupported => atomic = false,
                    PushResult::Sent => {
                        // A successful exit alone does not prove the server applied the push.
                        let observed = git.remote_refs(source.format, attempt).await?;
                        let mut confirmed = 0;
                        for change in attempt {
                            if observed.get(&change.name) != change.after.as_ref() {
                                continue;
                            }
                            confirmed += 1;
                            if let Some(oid) = &change.after {
                                tracked.insert(change.name.clone(), oid.clone());
                            } else {
                                tracked.remove(&change.name);
                            }
                        }
                        if confirmed != 0 {
                            checkpoint(tracked.clone()).await?;
                        }
                        ensure!(
                            confirmed == attempt.len(),
                            "the destination did not confirm all pushed refs"
                        );
                        pending = rest;
                    }
                }
            }
        }
    }
    Ok(conflicts)
}

fn path_conflict(name: &str, remote: &BTreeMap<String, String>) -> bool {
    if name
        .rmatch_indices('/')
        .any(|(index, _)| remote.contains_key(&name[..index]))
    {
        return true;
    }
    let prefix = format!("{name}/");
    remote
        .range(prefix.clone()..)
        .next()
        .is_some_and(|(name, _)| name.starts_with(&prefix))
}

fn mirror_ref(name: &str) -> bool {
    (name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && !name
            .bytes()
            .any(|byte| byte.is_ascii_control() || b" ~^:?*[\\".contains(&byte))
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
}

fn parse_refs(
    output: &[u8],
    format: git::ObjectFormat,
    source: bool,
) -> Result<BTreeMap<String, String>> {
    let invalid = if source {
        "the source contains an invalid branch or tag reference"
    } else {
        "the destination returned an invalid branch or tag reference"
    };
    let output = std::str::from_utf8(output).map_err(|_| anyhow::anyhow!(invalid))?;
    ensure!(output.is_empty() || output.ends_with('\n'), "{invalid}");
    let mut refs = BTreeMap::new();
    for line in output.split_terminator('\n') {
        let (oid, name) = line
            .split_once('\t')
            .ok_or_else(|| anyhow::anyhow!(invalid))?;
        let name = if source {
            let (name, target) = name
                .split_once('\t')
                .ok_or_else(|| anyhow::anyhow!(invalid))?;
            if !target.is_empty() {
                continue;
            }
            name
        } else {
            name
        };
        ensure!(mirror_ref(name) && format.valid_oid(oid), "{invalid}");
        ensure!(
            refs.insert(name.to_owned(), oid.to_ascii_lowercase())
                .is_none(),
            "{invalid}"
        );
    }
    Ok(refs)
}
