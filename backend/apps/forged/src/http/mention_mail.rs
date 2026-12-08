use url::Url;

use super::repository::RepositoryState;

pub(super) fn schedule(state: &RepositoryState, author_id: i64, notification_ids: Vec<i64>) {
    let Some(mailer) = state.mailer.clone() else {
        return;
    };
    if notification_ids.is_empty() {
        return;
    }

    let store = state.store.clone();
    let base = state.mail_base.clone();
    // Send mention notifications independently of issue and PR comment preferences.
    let _ = state.mail_tasks.try_spawn(async move {
        for notification_id in notification_ids {
            let (to, summary, path) = match store.mention_email(notification_id, author_id).await {
                Ok(Some(email)) => email,
                Ok(None) => continue,
                Err(_) => {
                    eprintln!(
                        "could not load discussion mention email for notification {notification_id}"
                    );
                    continue;
                }
            };
            let Some(link) = discussion_link(&base, &path) else {
                eprintln!("invalid discussion mention link for notification {notification_id}");
                continue;
            };
            let summary = summary.replace("\r\n", "\n").replace('\r', "\n").replace(
                |ch: char| ch.is_control() && !matches!(ch, '\t' | '\n'),
                " ",
            );
            let subject = mention_subject(&summary);
            let body = format!("{summary}\n\nView: {link}\n\n-- forged");
            if mailer.send(&to, &subject, &body).await.is_err() {
                eprintln!(
                    "could not send discussion mention email for notification {notification_id}"
                );
            }
        }
    });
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

fn mention_subject(summary: &str) -> String {
    let mut chars = summary.chars();
    let mut subject = String::from("[forged] mention: ");
    subject.extend(
        chars
            .by_ref()
            .take(80)
            .map(|c| if c.is_control() { ' ' } else { c }),
    );
    if chars.next().is_some() {
        subject.push('…');
    }
    subject
}
