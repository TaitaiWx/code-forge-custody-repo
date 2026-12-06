mod tls;

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use ldap3::{
    Ldap, LdapConnAsync, LdapConnSettings, Scope, SearchEntry, SearchOptions, StdStream,
    adapters::EntriesOnly,
};
use tokio::{net::TcpStream, sync::Semaphore, time::timeout};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::Config;

const AUTH_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) struct Directory {
    url: Url,
    issuer: String,
    settings: LdapConnSettings,
    socket_override: Option<SocketAddr>,
    bind_dn: String,
    bind_password: Zeroizing<String>,
    search_base: String,
    filter: String,
    email_attr: String,
    username_attr: String,
    slots: Semaphore,
}

pub(crate) struct DirectoryUser {
    pub dn: String,
    pub username: String,
    pub email: String,
}

pub(crate) enum DirectoryError {
    Busy,
    Unavailable,
}

impl Directory {
    pub(crate) fn configure(config: &Config) -> Result<Option<Arc<Self>>> {
        if config.ldap_url.is_empty()
            || config.ldap_user_search_base.is_empty()
            || config.ldap_user_filter.is_empty()
        {
            return Ok(None);
        }
        let mut url = Url::parse(&config.ldap_url).context("invalid LDAP URL")?;
        ensure!(
            matches!(url.scheme(), "ldap" | "ldaps")
                && url.has_host()
                && url.host_str() != Some("")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && matches!(url.path(), "" | "/"),
            "LDAP URL must name an ldap:// or ldaps:// server"
        );
        let host = match url.host().context("missing LDAP server host")? {
            Host::Ipv6(ip) => format!("[{ip}]"),
            other => other.to_string().to_ascii_lowercase(),
        };
        url.set_host(Some(&host))
            .context("invalid LDAP server host")?;
        let port = url
            .port()
            .unwrap_or(if url.scheme() == "ldaps" { 636 } else { 389 });
        ensure!(port != 0, "invalid LDAP server port");
        let issuer = format!("{}://{host}:{port}", url.scheme());
        ensure!(
            config.ldap_bind_dn.is_empty() || !config.ldap_bind_password.is_empty(),
            "LDAP service account password is empty"
        );
        let start_tls = url.scheme() == "ldap" && config.ldap_start_tls;
        let mut socket_override = None;
        let mut settings = LdapConnSettings::new().set_starttls(start_tls);
        if start_tls || url.scheme() == "ldaps" {
            if let Some(Host::Ipv6(ip)) = url.host() {
                // ldap3 passes the brackets in an IPv6 URL to Rustls. Supply
                // the actual TCP stream and verify the certificate against the IP.
                socket_override = Some(SocketAddr::new(IpAddr::V6(ip), port));
                url.set_host(Some("127.0.0.1"))
                    .context("prepare LDAP TLS URL")?;
            }
            settings = settings.set_config(tls::client_config(
                config,
                socket_override.map(|addr| addr.ip()),
            )?);
        }
        Ok(Some(Arc::new(Self {
            url,
            issuer,
            settings,
            socket_override,
            bind_dn: config.ldap_bind_dn.clone(),
            bind_password: Zeroizing::new(config.ldap_bind_password.clone()),
            search_base: config.ldap_user_search_base.clone(),
            filter: config.ldap_user_filter.clone(),
            email_attr: attribute(&config.ldap_email_attr, "mail"),
            username_attr: attribute(&config.ldap_username_attr, "uid"),
            slots: Semaphore::new(8),
        })))
    }

    pub(crate) fn issuer(&self) -> &str {
        &self.issuer
    }

    pub(crate) async fn authenticate(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Option<DirectoryUser>, DirectoryError> {
        if password.is_empty() || username.len() > 512 {
            return Ok(None);
        }
        let _slot = self.slots.try_acquire().map_err(|_| DirectoryError::Busy)?;
        timeout(
            AUTH_TIMEOUT,
            self.authenticate_with_connection(username, password),
        )
        .await
        .map_err(|_| DirectoryError::Unavailable)?
        .map_err(|_| DirectoryError::Unavailable)
    }

    async fn authenticate_with_connection(
        &self,
        username: &str,
        password: &str,
    ) -> Result<Option<DirectoryUser>> {
        let mut settings = self.settings.clone();
        if let Some(address) = self.socket_override {
            let stream = TcpStream::connect(address).await?.into_std()?;
            settings = settings.set_std_stream(StdStream::Tcp(stream));
        }
        let (conn, mut ldap) = LdapConnAsync::from_url_with_settings(settings, &self.url).await?;
        // Drive the connection in this future so cancellation closes the socket.
        tokio::select! {
            biased;
            result = self.bind_user(&mut ldap, username, password) => result,
            result = conn.drive() => {
                result?;
                anyhow::bail!("LDAP connection closed")
            }
        }
    }

    async fn bind_user(
        &self,
        ldap: &mut Ldap,
        username: &str,
        password: &str,
    ) -> Result<Option<DirectoryUser>> {
        if !self.bind_dn.is_empty() {
            ldap.simple_bind(&self.bind_dn, &self.bind_password)
                .await?
                .success()?;
        }

        let filter = self
            .filter
            .replace("%s", ldap3::ldap_escape(username).as_ref());
        let mut entries = ldap
            .with_search_options(
                SearchOptions::new()
                    .sizelimit(2)
                    .timelimit(AUTH_TIMEOUT.as_secs() as i32),
            )
            .streaming_search_with(
                EntriesOnly::new(),
                &self.search_base,
                Scope::Subtree,
                &filter,
                [&self.username_attr, &self.email_attr],
            )
            .await?;
        let entry = entries.next().await?;
        if entry.is_some() && entries.next().await?.is_some() {
            return Ok(None);
        }
        let result = entries.finish().await;
        // Size limit exceeded also means the result is ambiguous.
        if result.rc == 4 {
            return Ok(None);
        }
        result.success()?;
        let Some(entry) = entry.map(SearchEntry::construct) else {
            return Ok(None);
        };
        if entry.dn.is_empty() || entry.dn.contains('\0') {
            return Ok(None);
        }
        if ldap.simple_bind(&entry.dn, password).await?.rc != 0 {
            return Ok(None);
        }
        let value = |name: &str| {
            entry
                .attrs
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .and_then(|(_, values)| values.first())
                .filter(|value| !value.is_empty())
                .map(String::as_str)
        };
        let user = DirectoryUser {
            username: value(&self.username_attr).unwrap_or(username).to_owned(),
            email: value(&self.email_attr).unwrap_or_default().to_owned(),
            dn: entry.dn,
        };
        Ok(Some(user))
    }
}

fn attribute(configured: &str, default: &str) -> String {
    if configured.is_empty() {
        default
    } else {
        configured
    }
    .to_owned()
}
