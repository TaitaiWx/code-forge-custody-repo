use crate::{Config, mail::Mailer};
use forged_store::{MailOutcome, NotificationMail, Store};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;
use url::Url;

pub(crate) fn run(
    store: Store,
    mailer: Option<Arc<Mailer>>,
    config: &Config,
    stop: CancellationToken,
) -> impl Future<Output = ()> + Send + 'static {
    let base = super::public_urls::mail_base(config);
    async move {
        let Some(mailer) = mailer else { return };
        loop {
            if stop.is_cancelled() {
                break;
            }
            let mut busy = false;
            match store.claim_notification_mail(jiff::Timestamp::now()).await {
                Ok(batch) => {
                    busy = batch.len() == 4;
                    let mut tasks = tokio::task::JoinSet::new();
                    for mail in batch {
                        let (store, mailer, base) = (store.clone(), mailer.clone(), base.clone());
                        tasks.spawn(async move {
                            let id = mail.id;
                            let outcome = deliver(&store, &mailer, &base, &mail).await;
                            if matches!(outcome, MailOutcome::Retry) {
                                eprintln!("notification email {id} could not be delivered");
                            }
                            if store
                                .finish_notification_mail(&mail, outcome)
                                .await
                                .is_err()
                            {
                                eprintln!("could not persist notification email result {id}");
                            }
                        });
                    }
                    while let Some(result) = tasks.join_next().await {
                        if result.is_err() {
                            eprintln!("notification email worker stopped unexpectedly");
                        }
                    }
                }
                Err(_) => eprintln!("could not claim notification emails"),
            }
            if !busy {
                tokio::select! {
                    _=stop.cancelled()=>break,
                    _=tokio::time::sleep(Duration::from_secs(3))=>{}
                }
            }
        }
    }
}

async fn deliver(
    store: &Store,
    mailer: &Mailer,
    base: &Url,
    mail: &NotificationMail,
) -> MailOutcome {
    let items = match store.notification_mail_payload(mail).await {
        Ok(items) => items,
        Err(_) => return MailOutcome::Retry,
    };
    let Some((to, first, _)) = items.first() else {
        return MailOutcome::Skipped;
    };
    let title = if items.len() > 1 {
        "Notification digest"
    } else {
        first
    };
    let subject = format!(
        "[forged] {}",
        title
            .replace(char::is_control, " ")
            .chars()
            .take(90)
            .collect::<String>()
    );
    let mut body = String::new();
    for (_, summary, path) in items.iter().take(50) {
        if let Some(link) = discussion_link(base, path) {
            body.push_str(&format!(
                "{}\n{link}\n\n",
                summary.replace(char::is_control, " ")
            ));
        }
    }
    if body.is_empty() {
        return MailOutcome::Skipped;
    }
    if items.len() > 50 {
        body.push_str("More notifications are available in Forge.\n");
    }
    body.push_str("-- forged");
    if mailer.send(to, &subject, &body).await.is_ok() {
        MailOutcome::Sent
    } else {
        MailOutcome::Retry
    }
}

fn discussion_link(base: &Url, path: &str) -> Option<Url> {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains(['\\', '?', '#'])
        || path.chars().any(char::is_control)
    {
        return None;
    }
    let mut link = base.clone();
    link.set_path(&format!("{}{path}", base.path().trim_end_matches('/')));
    Some(link)
}
