use std::{future::Future, sync::Arc, time::Duration};

use tokio::sync::Semaphore;
use tokio_util::task::TaskTracker;

use crate::{Config, mail::Mailer};

const MAX_BACKGROUND_JOBS: usize = 32;
const JOB_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub(crate) struct MailDelivery {
    pub(crate) mailer: Option<Arc<Mailer>>,
    pub(crate) tasks: MailTasks,
}

impl MailDelivery {
    pub(crate) fn configure(config: &Config, writes: bool) -> Self {
        let mailer = if writes {
            match Mailer::new(config) {
                Ok(mailer) => mailer.map(Arc::new),
                Err(_) => {
                    eprintln!("SMTP configuration is unavailable");
                    None
                }
            }
        } else {
            None
        };
        Self {
            mailer,
            tasks: MailTasks {
                slots: Arc::new(Semaphore::new(MAX_BACKGROUND_JOBS)),
                tracker: TaskTracker::new(),
            },
        }
    }
}

#[derive(Clone)]
pub(crate) struct MailTasks {
    slots: Arc<Semaphore>,
    tracker: TaskTracker,
}

impl MailTasks {
    pub(crate) fn try_spawn(&self, job: impl Future<Output = ()> + Send + 'static) -> bool {
        let Ok(permit) = self.slots.clone().try_acquire_owned() else {
            return false;
        };
        self.tracker.spawn(async move {
            let _permit = permit;
            if tokio::time::timeout(JOB_TIMEOUT, job).await.is_err() {
                eprintln!("background mail delivery timed out");
            }
        });
        true
    }

    pub(crate) async fn drain(&self) {
        self.slots.close();
        self.tracker.close();
        self.tracker.wait().await;
    }
}
