mod token;

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use forged_store::{OidcLoginState, SsoProviderDisplay, SsoProviderVersion, Store};
use reqwest::{Client, RequestBuilder, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Semaphore, SemaphorePermit};
use url::Url;
use zeroize::Zeroizing;

use crate::{Config, ci_secret_crypto};

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const METADATA_TTL: Duration = Duration::from_secs(300);
const RESPONSE_LIMIT: usize = 1024 * 1024;

pub(crate) struct Oidc {
    store: Store,
    data_dir: PathBuf,
    environment: BTreeMap<String, Option<EnvironmentProvider>>,
    client: Client,
    cache: Mutex<BTreeMap<String, CachedDiscovery>>,
    slots: Semaphore,
}

struct EnvironmentProvider {
    display_name: String,
    config: Arc<ProviderConfig>,
}

pub(crate) struct Provider {
    pub tag: String,
    pub display_name: String,
    pub version: Option<SsoProviderVersion>,
    discovery: Arc<Discovery>,
    settings: Arc<ProviderConfig>,
}

struct ProviderConfig {
    issuer: String,
    client_id: String,
    client_secret: Zeroizing<String>,
    scopes: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct StoredProvider {
    issuer: String,
    client_id: String,
    #[serde(default)]
    client_secret: String,
    #[serde(default)]
    scopes: Vec<String>,
}

struct CachedDiscovery {
    tag: String,
    expires: Instant,
    discovery: Arc<Discovery>,
}

#[derive(Deserialize)]
struct RawDiscovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
}

struct Discovery {
    issuer: String,
    authorize: Url,
    token: Url,
    jwks: Url,
    userinfo: Option<Url>,
    basic_auth: bool,
}

#[derive(Deserialize)]
struct TokenResponse {
    id_token: String,
    access_token: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct IdentityClaims {
    pub sub: String,
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub preferred_username: String,
}

impl IdentityClaims {
    fn valid_subject(&self) -> bool {
        !self.sub.is_empty()
            && self.sub.len() <= 255
            && self.sub.is_ascii()
            && !self.sub.bytes().any(|byte| byte.is_ascii_control())
    }
}

impl Oidc {
    pub(crate) fn new(store: Store, config: &Config) -> Result<Self> {
        let client = Client::builder()
            .timeout(HTTP_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("initialize OIDC HTTP client")?;
        let environment = config
            .oidc_providers
            .iter()
            .filter(|name| safe_name(name))
            .map(|name| {
                let env = config.oidc_provider_env(name);
                let settings =
                    ProviderConfig::new(env.issuer, env.client_id, env.client_secret, vec![]);
                let provider = match settings {
                    Ok(settings) => Some(EnvironmentProvider {
                        display_name: if env.display_name.is_empty() {
                            name.clone()
                        } else {
                            env.display_name
                        },
                        config: Arc::new(settings),
                    }),
                    Err(_) => {
                        eprintln!("OIDC environment configuration unavailable for {name}");
                        None
                    }
                };
                (name.clone(), provider)
            })
            .collect();
        Ok(Self {
            store,
            data_dir: config.data_dir.clone(),
            environment,
            client,
            cache: Mutex::new(BTreeMap::new()),
            slots: Semaphore::new(16),
        })
    }

    pub(crate) fn permit(&self) -> Option<SemaphorePermit<'_>> {
        self.slots.try_acquire().ok()
    }

    pub(crate) async fn providers(&self) -> Result<Vec<SsoProviderDisplay>> {
        let mut providers = self.store.sso_provider_displays("oidc").await?;
        providers.retain(|provider| {
            safe_name(&provider.name) && !self.environment.contains_key(&provider.name)
        });
        providers.extend(self.environment.iter().filter_map(|(name, provider)| {
            provider.as_ref().map(|provider| SsoProviderDisplay {
                name: name.clone(),
                display_name: provider.display_name.clone(),
            })
        }));
        providers.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(providers)
    }

    pub(crate) async fn resolve(&self, name: &str) -> Result<Option<Provider>> {
        if !safe_name(name) {
            return Ok(None);
        }
        let (settings, version, display_name) = if let Some(entry) = self.environment.get(name) {
            let Some(entry) = entry else {
                return Ok(None);
            };
            (entry.config.clone(), None, entry.display_name.clone())
        } else {
            let Some(row) = self.store.sso_provider_config("oidc", name).await? else {
                return Ok(None);
            };
            let blob = Zeroizing::new(row.config_blob);
            ensure!(blob.len() <= RESPONSE_LIMIT, "OIDC configuration too large");
            let blob = std::str::from_utf8(&blob).context("invalid stored OIDC configuration")?;
            let cleartext;
            let config = if row.encrypted {
                let key = ci_secret_crypto::load_key(&self.data_dir).await?;
                cleartext =
                    ci_secret_crypto::decrypt(&key, blob).context("decrypt OIDC configuration")?;
                cleartext.as_str()
            } else {
                blob
            };
            let saved: StoredProvider = serde_json::from_str(config)
                .map_err(|_| anyhow!("invalid stored OIDC configuration"))?;
            (
                Arc::new(ProviderConfig::new(
                    saved.issuer,
                    saved.client_id,
                    saved.client_secret,
                    saved.scopes,
                )?),
                Some(row.version),
                if row.display_name.is_empty() {
                    name.to_owned()
                } else {
                    row.display_name
                },
            )
        };
        let tag = settings.tag(version.as_ref());
        let discovery = self.discovery(name, &tag, &settings).await?;
        Ok(Some(Provider {
            tag,
            display_name,
            version,
            discovery,
            settings,
        }))
    }

    async fn discovery(
        &self,
        name: &str,
        tag: &str,
        settings: &ProviderConfig,
    ) -> Result<Arc<Discovery>> {
        if let Some(cached) = self.cache.lock().await.get(name)
            && cached.tag == tag
            && cached.expires > Instant::now()
        {
            return Ok(cached.discovery.clone());
        }
        let discovery = Arc::new(self.fetch_discovery(settings).await?);
        let mut cache = self.cache.lock().await;
        cache.retain(|_, value| value.expires > Instant::now());
        if cache.len() < 128 || cache.contains_key(name) {
            cache.insert(
                name.to_owned(),
                CachedDiscovery {
                    tag: tag.to_owned(),
                    expires: Instant::now() + METADATA_TTL,
                    discovery: discovery.clone(),
                },
            );
        }
        Ok(discovery)
    }

    pub(crate) async fn validate_provider_config(
        &self,
        input: serde_json::Value,
    ) -> Result<Zeroizing<String>> {
        let draft: StoredProvider = serde_json::from_value(input)
            .map_err(|_| anyhow!("OIDC configuration requires an issuer and a client ID"))?;
        let serialized = Zeroizing::new(serde_json::to_string(&draft)?);
        let settings = ProviderConfig::new(
            draft.issuer,
            draft.client_id,
            draft.client_secret,
            draft.scopes,
        )?;
        self.fetch_discovery(&settings).await?;
        Ok(serialized)
    }

    async fn fetch_discovery(&self, settings: &ProviderConfig) -> Result<Discovery> {
        let issuer = endpoint(&settings.issuer, false)?;
        let url = endpoint(
            &format!("{}/.well-known/openid-configuration", settings.issuer),
            issuer.scheme() == "https",
        )?;
        let raw: RawDiscovery = json(self.client.get(url)).await?;
        ensure!(
            raw.issuer.trim_end_matches('/') == settings.issuer,
            "OIDC discovery issuer does not match configuration"
        );
        endpoint(&raw.issuer, issuer.scheme() == "https")?;
        let https = issuer.scheme() == "https";
        let basic_auth = !settings.client_secret.is_empty()
            && (raw.token_endpoint_auth_methods_supported.is_empty()
                || raw
                    .token_endpoint_auth_methods_supported
                    .iter()
                    .any(|value| value == "client_secret_basic"));
        ensure!(
            settings.client_secret.is_empty()
                || basic_auth
                || raw
                    .token_endpoint_auth_methods_supported
                    .iter()
                    .any(|value| value == "client_secret_post"),
            "OIDC token endpoint cannot authenticate the configured client"
        );
        Ok(Discovery {
            issuer: raw.issuer,
            authorize: endpoint(&raw.authorization_endpoint, https)?,
            token: endpoint(&raw.token_endpoint, https)?,
            jwks: endpoint(&raw.jwks_uri, https)?,
            userinfo: raw
                .userinfo_endpoint
                .filter(|value| !value.is_empty())
                .map(|value| endpoint(&value, https))
                .transpose()?,
            basic_auth,
        })
    }

    pub(crate) async fn exchange(
        &self,
        provider: &Provider,
        code: &str,
        pending: &OidcLoginState,
    ) -> Result<IdentityClaims> {
        tokio::time::timeout(HTTP_TIMEOUT, self.exchange_inner(provider, code, pending))
            .await
            .context("OIDC exchange timed out")?
    }

    async fn exchange_inner(
        &self,
        provider: &Provider,
        code: &str,
        pending: &OidcLoginState,
    ) -> Result<IdentityClaims> {
        let settings = &provider.settings;
        let discovery = &provider.discovery;
        let mut client = self.client.post(discovery.token.clone());
        let body = {
            let mut form = url::form_urlencoded::Serializer::new(String::new());
            form.append_pair("grant_type", "authorization_code")
                .append_pair("code", code)
                .append_pair("redirect_uri", &pending.redirect_uri)
                .append_pair("code_verifier", &pending.code_verifier);
            if discovery.basic_auth {
                client = client.basic_auth(
                    form_component(&settings.client_id),
                    Some(form_component(&settings.client_secret)),
                );
            } else {
                form.append_pair("client_id", &settings.client_id);
                if !settings.client_secret.is_empty() {
                    form.append_pair("client_secret", &settings.client_secret);
                }
            }
            form.finish()
        };
        let token: TokenResponse = json(
            client
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(body),
        )
        .await?;
        ensure!(
            token.error.is_none() && !token.id_token.is_empty(),
            "OIDC token exchange was rejected"
        );
        let keys: token::Keys = json(self.client.get(discovery.jwks.clone())).await?;
        let mut identity = token::verify(
            &token.id_token,
            &keys,
            &discovery.issuer,
            &settings.client_id,
            &pending.nonce,
        )?;
        if let (Some(url), Some(access)) = (
            &discovery.userinfo,
            token
                .access_token
                .as_deref()
                .filter(|value| !value.is_empty()),
        ) {
            let extra: IdentityClaims =
                json(self.client.get(url.clone()).bearer_auth(access)).await?;
            ensure!(
                extra.sub == identity.sub,
                "OIDC UserInfo subject does not match ID token"
            );
            if !extra.email.is_empty() {
                identity.email = extra.email;
            }
            if !extra.preferred_username.is_empty() {
                identity.preferred_username = extra.preferred_username;
            }
        }
        Ok(identity)
    }
}

impl Provider {
    pub(crate) fn issuer(&self) -> &str {
        &self.discovery.issuer
    }

    pub(crate) fn authorize(&self, state: &str, pending: &OidcLoginState) -> Url {
        let mut url = self.discovery.authorize.clone();
        let scope = self.settings.scopes.join(" ");
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(pending.code_verifier.as_bytes()));
        let parameters = [
            ("response_type", "code"),
            ("client_id", self.settings.client_id.as_str()),
            ("redirect_uri", pending.redirect_uri.as_str()),
            ("scope", scope.as_str()),
            ("state", state),
            ("nonce", pending.nonce.as_str()),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ];
        let extra: Vec<_> = url
            .query_pairs()
            .filter(|(name, _)| !parameters.iter().any(|(reserved, _)| reserved == name))
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        url.set_query(None);
        url.query_pairs_mut()
            .extend_pairs(extra)
            .extend_pairs(parameters);
        url
    }
}

impl ProviderConfig {
    fn new(
        issuer: String,
        client_id: String,
        client_secret: String,
        mut scopes: Vec<String>,
    ) -> Result<Self> {
        let client_secret = Zeroizing::new(client_secret);
        let issuer = issuer.trim_end_matches('/').to_owned();
        let url = endpoint(&issuer, false)?;
        ensure!(
            url.query().is_none() && !client_id.is_empty(),
            "invalid OIDC issuer or client ID"
        );
        if scopes.is_empty() {
            scopes = ["openid", "profile", "email"].map(str::to_owned).into();
        }
        ensure!(
            scopes.iter().any(|scope| scope == "openid"),
            "OIDC scopes must include openid"
        );
        Ok(Self {
            issuer,
            client_id,
            client_secret,
            scopes,
        })
    }

    fn tag(&self, version: Option<&SsoProviderVersion>) -> String {
        let mut digest = Sha256::new();
        digest.update(b"forge-oidc-provider-v1\0");
        if let Some(version) = version {
            digest.update(b"db\0");
            digest.update(version.id.to_be_bytes());
            hash_field(&mut digest, &version.revision);
            hash_field(&mut digest, &version.updated_at);
        } else {
            digest.update(b"env\0");
        }
        for part in [
            self.issuer.as_str(),
            self.client_id.as_str(),
            self.client_secret.as_str(),
        ]
        .into_iter()
        .chain(self.scopes.iter().map(String::as_str))
        {
            hash_field(&mut digest, part);
        }
        hex::encode(digest.finalize())
    }
}

fn hash_field(digest: &mut Sha256, field: &str) {
    digest.update((field.len() as u64).to_be_bytes());
    digest.update(field.as_bytes());
}

pub(crate) fn safe_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
}

fn endpoint(value: &str, https: bool) -> Result<Url> {
    let url = Url::parse(value).context("OIDC endpoint is not a URL")?;
    ensure!(
        (url.scheme() == "https" || (!https && url.scheme() == "http"))
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "OIDC endpoint has an unsupported origin"
    );
    Ok(url)
}

fn form_component(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let mut response = request
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|_| anyhow!("OIDC request failed"))?;
    ensure!(
        response.status().is_success(),
        "OIDC provider returned HTTP {}",
        response.status().as_u16()
    );
    ensure!(
        response
            .content_length()
            .is_none_or(|size| size <= RESPONSE_LIMIT as u64),
        "OIDC response too large"
    );
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| anyhow!("OIDC response interrupted"))?
    {
        ensure!(
            chunk.len() <= RESPONSE_LIMIT - body.len(),
            "OIDC response too large"
        );
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| anyhow!("invalid OIDC provider response"))
}
