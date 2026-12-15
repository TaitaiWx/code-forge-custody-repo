use std::{ffi::OsString, fmt, fs, path::Path, process::Stdio, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::value::RawValue;
use tokio::{io::AsyncWriteExt, task::spawn_blocking, time::timeout};

use crate::{
    ReadRepository, ReceiveUpdate, ReceivedPush, RecordedMerge,
    compare::{pull_refs, stored_branch_ref, valid_branch_name},
    fork_snapshot::verify_fork_branch,
    journal::{
        JOURNAL_REFS, confirm_direct_publication, new_event, persist_direct_intent, persist_locked,
        remove_direct_intent, valid_object_id, valid_ref_name, zero_oid,
    },
    queue_candidate::merge_queue_candidate_ref,
    read_process::command_for_path,
    receive::create_receive_hooks,
};

const REF_TIMEOUT: Duration = Duration::from_secs(5);
const PUBLISH_TIMEOUT: Duration = Duration::from_secs(15);

pub struct FastForwardPullRequest<'a> {
    pub pr_id: i64,
    pub pusher: &'a str,
    pub target: &'a str,
    pub source: &'a str,
    pub before: &'a str,
    pub head: &'a str,
    pub payload: Box<RawValue>,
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
    /// Publish a same-repository fast-forward after the caller has fenced the
    /// repository and checked all write, review and secret protection policies.
    /// `executable` is the Forge server with the Git reference-transaction hook.
    /// The caller retains its merge queue and organization locks through this call.
    pub async fn publish_fast_forward_pull_request(
        &self,
        executable: &Path,
        request: FastForwardPullRequest<'_>,
    ) -> Result<ReceivedPush> {
        self.publish_pull_request_merge(
            executable,
            PullRequestPublication {
                pr_id: request.pr_id,
                pusher: request.pusher,
                target: request
                    .target
                    .strip_prefix("refs/heads/")
                    .unwrap_or(request.target),
                source: request
                    .source
                    .strip_prefix("refs/heads/")
                    .unwrap_or(request.source),
                before: request.before,
                head: request.head,
                result: request.head,
                auto: false,
                payload: request.payload,
            },
        )
        .await
    }

    /// Advance a target to an admitted merge result and verify both pinned
    /// refs in the same transaction as the durable publication receipt.
    pub async fn publish_pull_request_merge(
        &self,
        executable: &Path,
        request: PullRequestPublication<'_>,
    ) -> Result<ReceivedPush> {
        self.publish_checked_merge(executable, request, None, None)
            .await
    }

    /// Publish a direct merge of an admitted fork snapshot.
    pub async fn publish_fork_pull_request_merge(
        &self,
        executable: &Path,
        request: PullRequestPublication<'_>,
        fork: &ReadRepository,
    ) -> Result<ReceivedPush> {
        self.publish_checked_merge(executable, request, None, Some(fork))
            .await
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
        self.check_receive_hooks().await?;

        let root = self.root.clone();
        let hooks = spawn_blocking(move || create_receive_hooks(&root)).await??;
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

        let mut process = self.spawn(command)?;
        process.hold_temporary_directory(hooks);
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

    /// Publish a queued merge while comparing the target, source, and candidate refs.
    /// The caller retains the repository queue lock and authorization transaction.
    pub async fn publish_merge_queue_candidate(
        &self,
        executable: &Path,
        entry_id: i64,
        request: PullRequestPublication<'_>,
    ) -> Result<ReceivedPush> {
        self.publish_checked_merge(executable, request, Some(entry_id), None)
            .await
    }

    /// The source in the request is the stored fork snapshot ref. Hold a
    /// verify-only transaction on the original fork branch while publishing.
    pub async fn publish_fork_merge_queue_candidate(
        &self,
        executable: &Path,
        entry_id: i64,
        request: PullRequestPublication<'_>,
        fork: &ReadRepository,
    ) -> Result<ReceivedPush> {
        self.publish_checked_merge(executable, request, Some(entry_id), Some(fork))
            .await
    }

    async fn publish_checked_merge(
        &self,
        executable: &Path,
        request: PullRequestPublication<'_>,
        queue_entry: Option<i64>,
        fork: Option<&ReadRepository>,
    ) -> Result<ReceivedPush> {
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
        let (base, head) = timeout(REF_TIMEOUT, async {
            tokio::try_join!(
                self.direct_ref_object_id(&target),
                self.direct_ref_object_id(&source)
            )
        })
        .await
        .context("read pull request refs timed out")??;
        if base.as_deref() != Some(request.before) || head.as_deref() != Some(request.head) {
            return Err(PublicationError::RefChanged.into());
        }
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
        self.publish_event(executable, event, pin.as_deref(), fork_branch)
            .await
    }

    pub(crate) async fn publish_event(
        &self,
        executable: &Path,
        event: ReceivedPush,
        pin: Option<&str>,
        fork_branch: Option<(&ReadRepository, &str)>,
    ) -> Result<ReceivedPush> {
        event.validate()?;
        let [update] = event.updates.as_slice() else {
            anyhow::bail!("branch publication requires one update");
        };
        ensure!(
            executable.is_absolute() && !event.pusher.is_empty(),
            "missing branch publication identity"
        );
        if event.initialization.is_none() {
            self.check_publication_ancestry(&update.before, &update.after)
                .await?;
        }
        self.check_receive_hooks().await?;

        let root = self.root.clone();
        let hooks = spawn_blocking(move || create_receive_hooks(&root)).await??;
        let journal = self.root.join(".forged-push-outbox");
        let fork_verification = match fork_branch {
            Some((fork, branch)) => {
                Some(verify_fork_branch(fork, branch, &update.verify_sha).await?)
            }
            None => None,
        };
        let fenced = !event.prepared;
        let journal_lock = Arc::new(write_publication_intent(&journal, &event, fenced).await?);
        // Git's prepared hook records actual updates in the shared per-ref
        // journal. It emits no ref change for a verify-only merge.
        let receipt = (!fenced).then(|| format!("{JOURNAL_REFS}{}", event.id));
        // Queue entries retain both tips as parents of the published candidate.
        // Direct merges also need to retain the original commits after squash or rebase.
        let direct_pull = event
            .merge
            .as_ref()
            .filter(|m| m.queue_entry == 0)
            .map(|m| m.pr_id);
        let transaction = publication_command(update, receipt.as_deref(), pin, direct_pull);
        let mut hooks_config = OsString::from("core.hooksPath=");
        hooks_config.push(hooks.path());
        let mut command = command_for_path(&self.path);
        command.arg("-c").arg(hooks_config).args([
            "-c",
            "hook.reference-transaction.enabled=true",
            "update-ref",
            "--no-deref",
            "--stdin",
        ]);
        command
            .stdin(Stdio::piped())
            .env("FORGED_REF_JOURNAL", &journal)
            .env("FORGED_REF_EXECUTABLE", executable)
            .env("FORGED_REPO_ID", self.id.to_string())
            .env("FORGED_LITERAL_REF", &update.name)
            .env("FORGED_PUSHER", &event.pusher);
        if fenced {
            command
                .env("FORGED_DIRECT_EVENT_ID", &event.id)
                .env("FORGED_PUSH_RECEIVE_ID", &event.id);
        } else {
            command
                .env_remove("FORGED_DIRECT_EVENT_ID")
                .env_remove("FORGED_PUSH_RECEIVE_ID");
        }
        let mut process = self.spawn(command)?;
        if let Some(verification) = fork_verification {
            process.hold_source_verification(verification);
        }
        process.hold_temporary_directory(hooks);
        // Retain the intent's inode lock in both this call and Git's
        // cancellation cleanup until Git is reaped.
        process.hold_publication_lock(Arc::clone(&journal_lock));
        let mut committing = false;
        let completed = timeout(PUBLISH_TIMEOUT, async {
            let mut input = process
                .take_stdin()
                .context("publication input unavailable")?;
            // Older Git buffers the prepare reply when stdout is a pipe.
            // The prepared hook verifies the target while Git holds the ref locks.
            committing = true;
            input.write_all(transaction.as_bytes()).await?;
            drop(input);
            Ok::<_, anyhow::Error>(process.wait().await?)
        })
        .await;
        // Hold the caller's authorization transaction until Git has stopped.
        // Killing the child asynchronously would allow it to commit while
        // reviewer and membership locks are already being released.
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
        let confirmed = if reaped && fenced {
            finish_direct_intent(&journal, self.as_ref(), &event, succeeded).await
        } else {
            false
        };
        if succeeded || confirmed {
            return Ok(event);
        }
        // The verify-only path still has a receipt. A changed branch by
        // itself is never evidence for our publication.
        if reaped {
            let state = timeout(REF_TIMEOUT, async {
                tokio::try_join!(
                    async {
                        match receipt.as_deref() {
                            Some(receipt) => self.direct_ref_object_id(receipt).await,
                            None => Ok(None),
                        }
                    },
                    self.direct_ref_object_id(&update.name),
                    async {
                        if update.verify_ref.is_empty() {
                            Ok(true)
                        } else {
                            Ok(self
                                .direct_ref_object_id(&update.verify_ref)
                                .await?
                                .as_deref()
                                == Some(update.verify_sha.as_str()))
                        }
                    },
                    async {
                        match pin {
                            Some(pin) => self.queue_candidate_oid(pin).await,
                            None => Ok(Some(update.after.clone())),
                        }
                    },
                )
            })
            .await;
            if let Ok(Ok((receipt, target, source_unchanged, pinned))) = state {
                if receipt.as_deref() == Some(update.after.as_str())
                    && target.as_deref() == Some(update.after.as_str())
                {
                    return Ok(event);
                }
                if !committing
                    && receipt.is_none()
                    && target.as_deref() != Some(update.after.as_str())
                {
                    if !source_unchanged || target.as_deref() != Some(update.before.as_str()) {
                        return Err(PublicationError::RefChanged.into());
                    }
                    if pinned.as_deref() != Some(update.after.as_str()) {
                        return Err(PublicationError::CandidateChanged.into());
                    }
                }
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

async fn write_publication_intent(
    directory: &Path,
    event: &ReceivedPush,
    fenced: bool,
) -> Result<fs::File> {
    let directory = directory.to_owned();
    let event = event.clone();
    spawn_blocking(move || {
        ensure!(
            directory.is_absolute() && fs::symlink_metadata(&directory)?.is_dir(),
            "invalid Git publication journal directory"
        );
        if fenced {
            persist_direct_intent(&directory, &event)
        } else {
            persist_locked(&directory, &format!("{}.ref", event.id), &event)
        }
    })
    .await
    .context("join Git publication intent")?
}

async fn finish_direct_intent(
    journal: &Path,
    repository: &Path,
    event: &ReceivedPush,
    succeeded: bool,
) -> bool {
    let journal = journal.to_owned();
    let repository = repository.to_owned();
    let event = event.clone();
    match spawn_blocking(move || {
        let confirmed = !succeeded
            && confirm_direct_publication(&journal, &repository, &event).unwrap_or_else(|error| {
                eprintln!("could not confirm Git publication {}: {error:#}", event.id);
                false
            });
        if let Err(error) = remove_direct_intent(&journal, &event.id) {
            eprintln!(
                "could not remove Git publication intent {}: {error:#}",
                event.id
            );
        }
        confirmed
    })
    .await
    {
        Ok(confirmed) => confirmed,
        Err(error) => {
            eprintln!("could not reconcile Git publication intent: {error}");
            false
        }
    }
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
        "start\n{verify_source}{verify_candidate}option no-deref\n{target}\n{create_receipt}{snapshot}prepare\ncommit\n",
    )
}
