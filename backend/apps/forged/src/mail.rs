use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use lettre::{
    Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor,
    message::{Mailbox, Mailboxes, header::ContentType},
    transport::smtp::authentication::{Credentials, Mechanism},
};
use rustls::pki_types::ServerName;
use tokio::{sync::Semaphore, time::timeout};

use crate::Config;
use url::Url;

const SMTP_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONCURRENT_SENDS: usize = 4;

pub(crate) struct Mailer {
    pub(crate) base: Url,
    from: Mailbox,
    transport: AsyncSmtpTransport<Tokio1Executor>,
    sends: Semaphore,
}

impl Mailer {
    pub(crate) fn configured(config: &Config) -> bool {
        !config.smtp_host.is_empty() && !config.smtp_from.is_empty()
    }

    fn new(config: &SmtpSettings) -> Result<Option<Self>> {
        if !config.enabled {
            return Ok(None);
        }

        let from = sender(&config.smtp_from)?;
        let port = u16::try_from(config.smtp_port)
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| anyhow!("invalid SMTP port"))?;
        ServerName::try_from(config.smtp_host.as_str())
            .map_err(|_| anyhow!("invalid SMTP host"))?;
        let mut transport = if config.smtp_use_tls {
            AsyncSmtpTransport::<Tokio1Executor>::relay(&config.smtp_host)
        } else {
            AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&config.smtp_host)
        }
        .map_err(|_| anyhow!("could not configure SMTP TLS"))?
        .port(port)
        .timeout(Some(SMTP_TIMEOUT));
        if !config.smtp_username.is_empty() || !config.smtp_password.is_empty() {
            transport = transport
                .authentication(vec![Mechanism::Plain])
                .credentials(Credentials::new(
                    config.smtp_username.clone(),
                    config.smtp_password.clone(),
                ));
        }

        Ok(Some(Self {
            base: config.base.clone(),
            from,
            transport: transport.build(),
            sends: Semaphore::new(MAX_CONCURRENT_SENDS),
        }))
    }

    pub(crate) async fn send(&self, to: &str, subject: &str, body: &str) -> Result<()> {
        ensure!(!to.contains(char::is_control), "invalid SMTP recipient");
        let address: Address = to.parse().map_err(|_| anyhow!("invalid SMTP recipient"))?;
        ensure!(!subject.contains(char::is_control), "invalid SMTP subject");
        ensure!(
            !body.contains(|ch: char| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
                && body.split('\r').skip(1).all(|text| text.starts_with('\n')),
            "invalid SMTP body"
        );

        let message = Message::builder()
            .from(self.from.clone())
            .to(address.into())
            .subject(subject)
            .header(ContentType::TEXT_PLAIN)
            .body(body.to_owned())
            .map_err(|_| anyhow!("could not build SMTP message"))?;

        // Relay errors can contain message content, envelope addresses or credentials.
        timeout(SMTP_TIMEOUT, async {
            let _permit = self
                .sends
                .acquire()
                .await
                .map_err(|_| anyhow!("SMTP unavailable"))?;
            self.transport
                .send(message)
                .await
                .map_err(|_| anyhow!("SMTP delivery failed"))?;
            Ok(())
        })
        .await
        .map_err(|_| anyhow!("SMTP delivery timed out"))?
    }
}

fn sender(value: &str) -> Result<Mailbox> {
    let invalid = || anyhow!("invalid SMTP sender");
    ensure!(!value.contains(char::is_control), "invalid SMTP sender");
    let value = value.trim();
    if let Ok(address) = value.parse::<Address>() {
        return Ok(address.into());
    }
    let (display_name, address) = value
        .strip_suffix('>')
        .and_then(|value| value.rsplit_once('<'))
        .ok_or_else(invalid)?;
    let mailboxes: Mailboxes = value.parse().map_err(|_| invalid())?;
    let mut mailboxes = mailboxes.into_iter();
    let mailbox = mailboxes.next().ok_or_else(invalid)?;
    let parsed_address: &str = mailbox.email.as_ref();
    // Mailbox parsing can stop before the end of the input.
    ensure!(
        mailboxes.next().is_none()
            && (mailbox.name.is_some() || display_name.trim().is_empty())
            && parsed_address == address.trim(),
        "invalid SMTP sender"
    );
    Ok(mailbox)
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct SmtpSettings {
    pub enabled: bool,
    pub base: Url,
    pub smtp_host: String,
    pub smtp_port: i64,
    pub smtp_username: String,
    pub smtp_password: String,
    pub smtp_from: String,
    pub smtp_use_tls: bool,
}

impl SmtpSettings {
    pub async fn read(config: &Config, encrypted: &str) -> Result<Self> {
        if encrypted.is_empty() {
            return Ok(Self {
                enabled: Mailer::configured(config),
                base: crate::http::public_urls::mail_base(config),
                smtp_host: config.smtp_host.clone(),
                smtp_port: config.smtp_port,
                smtp_username: config.smtp_username.clone(),
                smtp_password: config.smtp_password.clone(),
                smtp_from: config.smtp_from.clone(),
                smtp_use_tls: config.smtp_use_tls,
            });
        }
        let key = crate::ci_secret_crypto::load_key(&config.data_dir).await?;
        let plain =
            crate::ci_secret_crypto::decrypt(&key, encrypted).context("SMTP decryption failed")?;
        serde_json::from_str(&plain).map_err(|_| anyhow!("invalid stored SMTP settings"))
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            matches!(self.base.scheme(), "http" | "https")
                && self.base.host().is_some()
                && self.base.username().is_empty()
                && self.base.password().is_none()
                && self.base.query().is_none()
                && self.base.fragment().is_none()
                && self.base.path() == "/",
            "invalid Forge URL"
        );
        ensure!(
            self.smtp_username.is_empty() == self.smtp_password.is_empty(),
            "incomplete credentials"
        );
        Mailer::new(self)?;
        Ok(())
    }
}

struct CachedMailer {
    revision: i64,
    transport: Option<Arc<Mailer>>,
}

#[derive(Clone)]
pub(crate) struct MailProvider {
    config: Arc<Config>,
    writable: bool,
    cached: Arc<tokio::sync::Mutex<Option<CachedMailer>>>,
}

impl MailProvider {
    pub fn new(config: &Config, writable: bool) -> Self {
        Self {
            config: Arc::new(config.clone()),
            writable,
            cached: Default::default(),
        }
    }

    pub async fn current(&self, store: &forged_store::Store) -> Result<Option<Arc<Mailer>>> {
        if !self.writable {
            return Ok(None);
        }
        let (revision, encrypted) = store.smtp_settings().await?;
        let mut cached = self.cached.lock().await;
        if let Some(entry) = cached.as_ref().filter(|entry| entry.revision >= revision) {
            return Ok(entry.transport.clone());
        }
        let settings = SmtpSettings::read(&self.config, &encrypted).await?;
        let transport = Mailer::new(&settings)?.map(Arc::new);
        *cached = Some(CachedMailer {
            revision,
            transport: transport.clone(),
        });
        Ok(transport)
    }
}
