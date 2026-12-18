use std::{ffi::OsString, fmt, fs, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::value::RawValue;
use tokio::{task::spawn_blocking, time::timeout};

use crate::{
    ReadRepository, ReceiveUpdate, ReceivedPush, RecordedMerge,
    compare::{pull_refs, stored_branch_ref, valid_branch_name},
    fork_snapshot::verify_fork_branch,
    journal::{
        JOURNAL_REFS, StagedRecord, confirm_direct_publication, new_event, stage_direct_intent,
        stage_locked, valid_object_id, valid_ref_name, zero_oid,
    },
    queue_candidate::merge_queue_candidate_ref,
    read_process::command_for_path,
};

const REF_TIMEOUT: Duration = Duration::from_secs(5);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(15);

pub struct PreparedPublication<'a> {
    repo: &'a ReadRepository,
    event: ReceivedPush,
    intent: StagedRecord,
    pin: Option<String>,
    fork: Option<(&'a ReadRepository, &'a str)>,
}

pub struct StartedPublication<'a> {
    ready: ReadyPublication<'a>,
    pin: Option<String>,
    reader: Option<crate::GitProcess>,
}

impl<'a> StartedPublication<'a> {
    pub(crate) async fn lock(self) -> Result<ReadyPublication<'a>> {
        self.ready.repo.lock_publication(self).await
    }

    pub async fn publish(self) -> Result<ReceivedPush> {
        self.lock().await?.publish().await
    }
}

pub(crate) struct ReadyPublication<'a> {
    repo: &'a ReadRepository,
    event: ReceivedPush,
    intent: StagedRecord,
    process: crate::GitProcess,
}

impl ReadyPublication<'_> {
    pub async fn publish(self) -> Result<ReceivedPush> {
        self.repo.publish_event(self).await
    }
}

impl<'a> PreparedPublication<'a> {
    pub async fn start(self) -> Result<StartedPublication<'a>> {
        self.repo.start_publication(self).await
    }

    pub async fn publish(self) -> Result<ReceivedPush> {
        self.start().await?.publish().await
    }
}

pub struct PullRequestPublication<'a> {
    pub pr_id: i64,
    pub pusher: &'a str,
    pub target: &'a str,
    pub source: &'a str,
    pub before: &'a str,
    pub head: &'a str,
    pub result: &'a str,
    pub auto: bool,
    pub payload: Box<RawValue>,
}

#[derive(Debug)]
pub enum PublicationError {
    NotFastForward,
    RefChanged,
    CandidateChanged,
    OutcomeUnknown { event_id: String },
}

impl fmt::Display for PublicationError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFastForward => output.write_str("source is not a fast-forward of target"),
            Self::RefChanged => output.write_str("branch changed before publication"),
            Self::CandidateChanged => {
                output.write_str("merge queue candidate pin changed before publication")
            }
            Self::OutcomeUnknown { event_id } => {
                write!(
                    output,
                    "publication outcome requires journal reconciliation ({event_id})"
                )
            }
        }
    }
}

impl std::error::Error for PublicationError {}

impl ReadRepository {
    pub async fn prepare_publication<'a>(
        &'a self,
        request: PullRequestPublication<'a>,
        fork: Option<&'a ReadRepository>,
        candidate: Option<&crate::PreparedMergeCandidate>,
    ) -> Result<PreparedPublication<'a>> {
        let objects = if let Some(candidate) = candidate {
            ensure!(
                candidate.repository().id == self.id
                    && candidate.repository().path == self.path
                    && candidate.oid() == request.result,
                "invalid merge candidate"
            );
            candidate.repository()
        } else {
            self
        };
        self.prepare_merge(request, None, fork, objects).await
    }

    /// Publish an admitted fast-forward edit to an existing branch.
    pub async fn publish_branch_update(
        &self,
        executable: &Path,
        pusher: &str,
        branch: &str,
        before: &str,
        result: &str,
    ) -> Result<()> {
        let target = full_branch_ref(branch).context("invalid target branch")?;
        self.require_live_objects()?;
        let current = timeout(REF_TIMEOUT, self.direct_ref_object_id(&target))
            .await
            .context("read target branch timed out")??;
        if current.as_deref() != Some(before) {
            return Err(PublicationError::RefChanged.into());
        }
        self.check_publication_ancestry(before, result).await?;
        self.publish_single_ref(executable, pusher, &target, before, result)
            .await
    }

    /// Publish one literal ref change using the same journal as receive-pack.
    /// The caller holds the repository policy and authorization locks.
    pub(crate) async fn publish_single_ref(
        &self,
        executable: &Path,
        pusher: &str,
        reference: &str,
        before: &str,
        after: &str,
    ) -> Result<()> {
        self.require_live_objects()?;
        ensure!(
            executable.is_absolute() && !pusher.is_empty(),
            "missing reference publication identity"
        );
        ensure!(
            valid_ref_name(reference)
                && valid_object_id(before)
                && valid_object_id(after)
                && before.len() == after.len()
                && !(zero_oid(before) && zero_oid(after)),
            "invalid single reference publication"
        );
        let hooks = self.prepare_receive_hooks().await?;
        let mut receive_id = [0; 16];
        getrandom::fill(&mut receive_id)
            .map_err(|_| anyhow::anyhow!("could not generate Git publication identifier"))?;
        let mut hooks_config = OsString::from("core.hooksPath=");
        hooks_config.push(hooks.path());
        let mut command = command_for_path(&self.path);
        command
            .arg("-c")
            .arg(hooks_config)
            .args([
                "-c",
                "hook.reference-transaction.enabled=true",
                "update-ref",
                "--no-deref",
            ])
            .env("FORGED_REF_JOURNAL", self.root.join(".forged-push-outbox"))
            .env("FORGED_REF_EXECUTABLE", executable)
            .env("FORGED_LITERAL_REF", reference)
            .env("FORGED_REPO_ID", self.id.to_string())
            .env("FORGED_PUSHER", pusher)
            .env("FORGED_PUSH_RECEIVE_ID", hex::encode(receive_id));
        if zero_oid(after) {
            command.args(["-d", reference, before]);
        } else {
            command.args([reference, after, before]);
        }

        let mut process = crate::read_process::launch(|| self.spawn(command)).await?;
        process.hold_receive_hooks(hooks);
        match timeout(PUBLISH_TIMEOUT, process.wait()).await {
            Ok(Ok(status)) if status.success() => return Ok(()),
            Ok(Ok(_)) => (),
            // Keep the caller's authorization fence until Git has stopped.
            _ => process.terminate_and_wait().await?,
        }
        let expected = (!zero_oid(before)).then_some(before);
        let updated = (!zero_oid(after)).then_some(after);
        let changed = timeout(REF_TIMEOUT, async {
            let (status, _) = self
                .read_output(&["symbolic-ref", "--quiet", reference])
                .await?;
            match status.code() {
                Some(0) => Ok(true),
                Some(1) => {
                    let current = self.ref_object_id(reference).await?;
                    Ok(current.as_deref() != expected && current.as_deref() != updated)
                }
                _ => anyhow::bail!("could not inspect Git reference after publication"),
            }
        })
        .await;
        if matches!(changed, Ok(Ok(true))) {
            return Err(PublicationError::RefChanged.into());
        }
        anyhow::bail!("reference publication outcome requires journal reconciliation");
    }

    pub async fn prepare_queue_publication<'a>(
        &'a self,
        entry_id: i64,
        request: PullRequestPublication<'a>,
        fork: Option<&'a ReadRepository>,
    ) -> Result<PreparedPublication<'a>> {
        self.prepare_merge(request, Some(entry_id), fork, self)
            .await
    }

    async fn prepare_merge<'a>(
        &'a self,
        request: PullRequestPublication<'a>,
        queue_entry: Option<i64>,
        fork: Option<&'a ReadRepository>,
        objects: &ReadRepository,
    ) -> Result<PreparedPublication<'a>> {
        self.require_live_objects()?;
        let target = stored_branch_ref(request.target).context("invalid target branch")?;
        let (source, fork_branch) = match fork {
            Some(fork) => {
                ensure!(
                    fork.id != self.id && fork.root == self.root,
                    "invalid source fork repository"
                );
                let branch = crate::fork_snapshot_branch(request.source, fork.id)
                    .context("invalid stored fork snapshot reference")?;
                (request.source.to_owned(), Some((fork, branch)))
            }
            None => (
                stored_branch_ref(request.source).context("invalid source branch")?,
                None,
            ),
        };
        ensure!(
            target != source,
            "pull request source and target branches are identical"
        );
        ensure!(
            valid_object_id(request.before)
                && valid_object_id(request.head)
                && valid_object_id(request.result)
                && request.before.len() == request.head.len()
                && request.before.len() == request.result.len()
                && !zero_oid(request.before)
                && !zero_oid(request.head)
                && !zero_oid(request.result),
            "invalid pull request publication object IDs"
        );
        let pin = queue_entry.map(merge_queue_candidate_ref).transpose()?;
        if let Some(pin) = &pin {
            if self.queue_candidate_oid(pin).await?.as_deref() != Some(request.result) {
                return Err(PublicationError::CandidateChanged.into());
            }
            self.verify_merge_queue_parents(request.before, request.head, request.result)
                .await?;
        }
        let mut event = new_event(
            self.id,
            request.pusher,
            vec![ReceiveUpdate {
                name: target,
                before: request.before.into(),
                after: request.result.into(),
                verify_ref: source,
                verify_sha: request.head.into(),
            }],
        )?;
        event.prepared = request.before == request.result;
        event.merge = Some(RecordedMerge {
            pr_id: request.pr_id,
            auto: queue_entry.is_some() || request.auto,
            queue_entry: queue_entry.unwrap_or_default(),
            payload: request.payload,
        });
        let ((), (), (event, intent)) = tokio::try_join!(
            objects.check_publication_ancestry(request.before, request.result),
            self.check_receive_hooks(),
            stage_publication_intent(&self.root, event)
        )?;
        Ok(PreparedPublication {
            repo: self,
            intent,
            event,
            pin,
            fork: fork_branch,
        })
    }

    pub(crate) async fn publish_initial_event(&self, event: ReceivedPush) -> Result<ReceivedPush> {
        ensure!(
            event.initialization.is_some(),
            "expected repository initialization"
        );
        let ((), (event, intent)) = tokio::try_join!(
            self.check_receive_hooks(),
            stage_publication_intent(&self.root, event)
        )?;
        PreparedPublication {
            repo: self,
            event,
            intent,
            pin: None,
            fork: None,
        }
        .publish()
        .await
    }

    async fn start_publication<'a>(
        &'a self,
        publication: PreparedPublication<'a>,
    ) -> Result<StartedPublication<'a>> {
        let PreparedPublication {
            event,
            intent,
            pin,
            fork: fork_branch,
            ..
        } = publication;
        let [update] = event.updates.as_slice() else {
            anyhow::bail!("branch publication requires one update");
        };
        ensure!(
            !event.pusher.is_empty(),
            "missing branch publication identity"
        );
        let fork_verification = match fork_branch {
            Some((fork, branch)) => {
                Some(verify_fork_branch(fork, branch, &update.verify_sha).await?)
            }
            None => None,
        };
        let (mut process, reader) = crate::read_process::launch(|| {
            let reader = if event.merge.is_some() {
                self.start_ref_reader()?
            } else {
                None
            };
            Ok((self.spawn_ref_transaction()?, reader))
        })
        .await?;
        if let Some(verification) = fork_verification {
            process.hold_source_verification(verification);
        }
        Ok(StartedPublication {
            ready: ReadyPublication {
                repo: self,
                event,
                intent,
                process,
            },
            reader,
            pin,
        })
    }

    async fn lock_publication<'a>(
        &'a self,
        publication: StartedPublication<'a>,
    ) -> Result<ReadyPublication<'a>> {
        let StartedPublication {
            mut ready,
            reader,
            pin,
        } = publication;
        let event = &ready.event;
        let update = &event.updates[0];
        let pin = pin.as_deref();
        let receipt = event
            .prepared
            .then(|| format!("{JOURNAL_REFS}{}", event.id));
        let direct_pull = event
            .merge
            .as_ref()
            .filter(|m| m.queue_entry == 0)
            .map(|m| m.pr_id);
        let transaction = publication_command(update, receipt.as_deref(), pin, direct_pull);
        let prepared = timeout(
            PUBLISH_TIMEOUT,
            ready.process.prepare_ref_transaction(&transaction),
        )
        .await
        .context("Git reference preparation timed out")??;
        if event.merge.is_some()
            && !matches!(self.read_ref_tips(&update.name, &update.verify_ref, reader).await?,
                         Some([base, head]) if base == update.before && head == update.verify_sha)
        {
            return Err(PublicationError::RefChanged.into());
        }
        if !prepared {
            if let Some(pin) = pin
                && self.queue_candidate_oid(pin).await?.as_deref() != Some(update.after.as_str())
            {
                return Err(PublicationError::CandidateChanged.into());
            }
            if event.initialization.is_some()
                && self.direct_ref_object_id(&update.name).await?.is_some()
            {
                return Err(PublicationError::RefChanged.into());
            }
            anyhow::bail!("Git rejected reference preparation");
        }
        Ok(ready)
    }

    async fn publish_event(&self, publication: ReadyPublication<'_>) -> Result<ReceivedPush> {
        let ReadyPublication {
            event,
            intent,
            process,
            ..
        } = publication;
        let repository = self.as_ref().to_owned();
        let staged = spawn_blocking(move || {
            let lock = if event.prepared {
                intent.publish()?
            } else {
                intent.publish_direct(&repository, &event)?
            };
            Ok::<_, anyhow::Error>((process, event, Arc::new(lock)))
        });
        let (mut process, event, journal_lock) = timeout(PUBLISH_TIMEOUT, staged)
            .await
            .context("Git journal write timed out")?
            .context("publish Git journal intent")??;
        process.hold_publication_lock(Arc::clone(&journal_lock));
        let completed = timeout(PUBLISH_TIMEOUT, process.commit_ref_transaction()).await;
        let reaped = if matches!(completed, Ok(Ok(_))) {
            true
        } else {
            drop(process.take_stdin());
            matches!(timeout(REF_TIMEOUT, process.wait()).await, Ok(Ok(_)))
                || process.terminate_and_wait().await.is_ok()
        };
        drop(process);
        let succeeded = completed
            .as_ref()
            .is_ok_and(|status| status.as_ref().is_ok_and(|status| status.success()));
        if reaped && !event.prepared {
            let journal = self.root.join(".forged-push-outbox");
            return finish_direct_intent(&journal, self.as_ref(), event, succeeded).await;
        }
        if succeeded {
            return Ok(event);
        }
        if reaped && event.prepared {
            let receipt = format!("{JOURNAL_REFS}{}", event.id);
            let update = &event.updates[0];
            let state = timeout(REF_TIMEOUT, async {
                tokio::try_join!(
                    self.direct_ref_object_id(&receipt),
                    self.direct_ref_object_id(&update.name)
                )
            })
            .await;
            if matches!(state, Ok(Ok((Some(receipt), Some(target)))) if receipt == update.after && target == update.after)
            {
                return Ok(event);
            }
        }
        Err(PublicationError::OutcomeUnknown { event_id: event.id }.into())
    }

    async fn check_publication_ancestry(&self, before: &str, after: &str) -> Result<()> {
        ensure!(
            valid_object_id(before)
                && valid_object_id(after)
                && before.len() == after.len()
                && !zero_oid(before)
                && !zero_oid(after),
            "branch publication requires existing commits"
        );
        let ancestry = ["merge-base", "--is-ancestor", before, after];
        let (status, _) = timeout(REF_TIMEOUT, self.read_output(&ancestry))
            .await
            .context("check branch publication ancestry timed out")??;
        if status.code() == Some(1) {
            return Err(PublicationError::NotFastForward.into());
        }
        ensure!(
            status.success(),
            "could not check branch publication ancestry"
        );
        Ok(())
    }
}

fn full_branch_ref(branch: &str) -> Option<String> {
    let branch = branch.strip_prefix("refs/heads/").unwrap_or(branch);
    valid_branch_name(branch).then(|| format!("refs/heads/{branch}"))
}

async fn stage_publication_intent(
    root: &Path,
    event: ReceivedPush,
) -> Result<(ReceivedPush, StagedRecord)> {
    event.validate()?;
    let directory = root.join(".forged-push-outbox");
    spawn_blocking(move || {
        ensure!(
            directory.is_absolute() && fs::symlink_metadata(&directory)?.is_dir(),
            "invalid Git publication journal directory"
        );
        if !event.prepared {
            stage_direct_intent(&directory, event)
        } else {
            let intent = stage_locked(&directory, &format!("{}.ref", event.id), &event)?;
            Ok((event, intent))
        }
    })
    .await
    .context("join Git publication intent")?
}

async fn finish_direct_intent(
    journal: &Path,
    repository: &Path,
    event: ReceivedPush,
    succeeded: bool,
) -> Result<ReceivedPush> {
    let journal = journal.to_owned();
    let repository = repository.to_owned();
    let event_id = event.id.clone();
    let finished = spawn_blocking(move || {
        let confirmed = confirm_direct_publication(&journal, &repository, &event, succeeded);
        (event, confirmed)
    })
    .await;
    if let Ok((event, confirmed)) = finished {
        if let Err(error) = &confirmed {
            eprintln!("could not confirm Git publication {event_id}: {error:#}");
        }
        if succeeded || matches!(confirmed, Ok(true)) {
            return Ok(event);
        }
    }
    Err(PublicationError::OutcomeUnknown { event_id }.into())
}

fn publication_command(
    update: &ReceiveUpdate,
    receipt: Option<&str>,
    pin: Option<&str>,
    direct_pull: Option<i64>,
) -> String {
    let snapshot = direct_pull.map_or_else(String::new, |id| {
        let [base, head] = pull_refs(id);
        format!(
            "option no-deref\ncreate {base} {}\noption no-deref\ncreate {head} {}\n",
            update.before, update.verify_sha
        )
    });
    let verify_source = if update.verify_ref.is_empty() {
        String::new()
    } else {
        format!(
            "option no-deref\nverify {} {}\n",
            update.verify_ref, update.verify_sha
        )
    };
    let verify_candidate = pin.map_or_else(String::new, |pin| {
        format!("option no-deref\nverify {pin} {}\n", update.after)
    });
    let target = if update.before == update.after {
        format!("verify {} {}", update.name, update.before)
    } else {
        format!("update {} {} {}", update.name, update.after, update.before)
    };
    let create_receipt = receipt.map_or_else(String::new, |receipt| {
        format!("option no-deref\ncreate {receipt} {}\n", update.after)
    });
    format!(
        "start\n{verify_source}{verify_candidate}option no-deref\n{target}\n{create_receipt}{snapshot}prepare\n",
    )
}
