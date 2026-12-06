use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use forged_store::{SsoProviderDisplay, SsoProviderVersion, Store};
use openssl::{
    pkey::{Id, PKey},
    x509::X509,
};
use reqwest::{Client, StatusCode};
use saml_rs::{
    AcsEndpoint, AudienceValidationPolicy, AuthnRequestSigningPolicy, CertificatePem, Credentials,
    EntityId, IdpDescriptor, MetadataTrustPolicy, NameIdCreationPolicy, NameIdFormat,
    PrivateKeyPem, Saml, Sp, SpConfig, SpValidationPolicy, StartSso, constants::CertUse,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, OwnedSemaphorePermit, Semaphore};
use url::Url;
use zeroize::Zeroizing;

use crate::{Config, ci_secret_crypto, oidc::safe_name};

const CACHE_TTL: Duration = Duration::from_secs(300);
const DOCUMENT_LIMIT: usize = 4 * 1024 * 1024;

pub(crate) struct SamlService {
    config: Arc<Config>,
    store: Store,
    client: Client,
    cache: Mutex<BTreeMap<String, Cached>>,
    operations: Arc<Semaphore>,
}

struct Cached {
    expires: Instant,
    provider: Arc<Provider>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Settings {
    public_url: String,
    entity_id: String,
    idp_metadata_url: String,
    idp_metadata_xml: String,
    sp_cert_pem: String,
    sp_key_pem: String,
}

pub(crate) struct Provider {
    pub version: Option<SsoProviderVersion>,
    pub display_name: String,
    pub tag: String,
    pub(crate) sp: Saml<Sp>,
    pub(crate) idp: IdpDescriptor,
    pub(crate) acs: Url,
}

impl SamlService {
    pub(crate) fn new(store: Store, config: Arc<Config>) -> Result<Self> {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("initialize SAML metadata client")?;
        Ok(Self {
            config,
            store,
            client,
            cache: Mutex::new(BTreeMap::new()),
            operations: Arc::new(Semaphore::new(8)),
        })
    }

    pub(crate) fn permit(&self) -> Option<OwnedSemaphorePermit> {
        self.operations.clone().try_acquire_owned().ok()
    }

    pub(crate) async fn providers(&self) -> Result<Vec<SsoProviderDisplay>> {
        let mut displays: BTreeMap<_, _> = self
            .store
            .sso_provider_displays("saml")
            .await?
            .into_iter()
            .filter(|row| safe_name(&row.name))
            .map(|row| (row.name, row.display_name))
            .collect();
        for name in self
            .config
            .saml_providers
            .iter()
            .filter(|name| safe_name(name))
        {
            let env = self.config.saml_provider_env(name);
            if (!env.metadata_url.is_empty() || !env.metadata_xml.is_empty())
                && !env.cert_path.is_empty()
                && !env.key_path.is_empty()
            {
                displays.insert(name.clone(), display(name, env.display_name));
            } else {
                displays.remove(name);
            }
        }
        Ok(displays
            .into_iter()
            .map(|(name, display_name)| SsoProviderDisplay { name, display_name })
            .collect())
    }

    pub(crate) async fn resolve(&self, name: &str) -> Result<Option<Arc<Provider>>> {
        if !safe_name(name) {
            return Ok(None);
        }
        let from_environment = self.config.saml_providers.iter().any(|item| item == name);
        let row = if from_environment {
            None
        } else {
            let Some(row) = self.store.sso_provider_config("saml", name).await? else {
                return Ok(None);
            };
            Some(row)
        };
        let version = row.as_ref().map(|row| &row.version);
        if let Some(cached) = self.cache.lock().await.get(name)
            && cached.provider.version.as_ref() == version
            && cached.expires > Instant::now()
        {
            return Ok(Some(cached.provider.clone()));
        }

        let (settings, version, display_name) = match row {
            Some(row) => {
                let blob = Zeroizing::new(row.config_blob);
                ensure!(
                    blob.len() <= DOCUMENT_LIMIT * 2,
                    "stored SAML configuration too large"
                );
                let blob =
                    std::str::from_utf8(&blob).context("invalid stored SAML configuration")?;
                let decrypted;
                let config = if row.encrypted {
                    let key = ci_secret_crypto::load_key(&self.config.data_dir).await?;
                    decrypted = ci_secret_crypto::decrypt(&key, blob)
                        .context("decrypt SAML provider configuration")?;
                    decrypted.as_str()
                } else {
                    blob
                };
                let settings = serde_json::from_str(config)
                    .map_err(|_| anyhow!("invalid stored SAML configuration"))?;
                (settings, Some(row.version), display(name, row.display_name))
            }
            None => {
                let env = self.config.saml_provider_env(name);
                let settings = Settings {
                    entity_id: env.entity_id,
                    idp_metadata_url: env.metadata_url,
                    idp_metadata_xml: env.metadata_xml,
                    sp_cert_pem: load_pem(&env.cert_path)
                        .await
                        .context("read SAML service provider certificate")?,
                    sp_key_pem: load_pem(&env.key_path)
                        .await
                        .context("read SAML service provider key")?,
                    ..Settings::default()
                };
                (settings, None, display(name, env.display_name))
            }
        };
        let provider = Arc::new(self.provider(name, settings, version, display_name).await?);
        let mut cache = self.cache.lock().await;
        cache.retain(|_, entry| entry.expires > Instant::now());
        if cache.len() < 128 || cache.contains_key(name) {
            cache.insert(
                name.to_owned(),
                Cached {
                    expires: Instant::now() + CACHE_TTL,
                    provider: provider.clone(),
                },
            );
        }
        Ok(Some(provider))
    }

    pub(crate) async fn validate_provider_config(
        &self,
        name: &str,
        input: Value,
    ) -> Result<Zeroizing<String>> {
        let serialized = Zeroizing::new(serde_json::to_string(&input)?);
        let settings =
            serde_json::from_value(input).context("invalid SAML provider configuration")?;
        self.provider(name, settings, None, name.to_owned()).await?;
        Ok(serialized)
    }

    async fn provider(
        &self,
        name: &str,
        mut settings: Settings,
        version: Option<SsoProviderVersion>,
        display_name: String,
    ) -> Result<Provider> {
        let key_pem = Zeroizing::new(std::mem::take(&mut settings.sp_key_pem));
        let cert = X509::from_pem(settings.sp_cert_pem.as_bytes())
            .context("SAML needs a PEM service provider certificate")?;
        let key = PKey::private_key_from_pem(key_pem.as_bytes())
            .context("SAML needs a PEM service provider private key")?;
        ensure!(
            key.id() == Id::RSA && key.bits() >= 2048 && cert.public_key()?.public_eq(&key),
            "SAML needs a matching RSA certificate and private key of at least 2048 bits"
        );
        let certificate = CertificatePem::new(String::from_utf8(cert.to_pem()?)?);
        let private_key = PrivateKeyPem::new(String::from_utf8(key.private_key_to_pem_pkcs8()?)?);
        let credentials = Credentials {
            signing_key: Some(private_key.clone()),
            signing_certificate: Some(certificate.clone()),
            encryption_certificate: Some(certificate),
            decryption_key: Some(private_key),
            ..Credentials::default()
        };

        let root = if settings.public_url.is_empty() {
            &self.config.public_url
        } else {
            &settings.public_url
        };
        let root = http_url(root).context("SAML requires a valid public URL")?;
        ensure!(
            root.query().is_none() && root.fragment().is_none(),
            "invalid SAML public URL"
        );
        let base = root.as_str().trim_end_matches('/');
        let metadata_url = format!("{base}/api/auth/saml/{name}/metadata");
        let acs = Url::parse(&format!("{base}/api/auth/saml/{name}/acs"))?;
        let entity = if settings.entity_id.is_empty() {
            metadata_url
        } else {
            settings.entity_id
        };
        let metadata = if settings.idp_metadata_url.is_empty() {
            settings.idp_metadata_xml
        } else {
            self.fetch_metadata(&settings.idp_metadata_url).await?
        };
        ensure!(
            !metadata.is_empty() && metadata.len() <= DOCUMENT_LIMIT,
            "invalid SAML identity provider metadata size"
        );
        // The authenticated administrator supplies the metadata source.
        let idp = IdpDescriptor::from_metadata_xml(
            &metadata,
            MetadataTrustPolicy::UnsignedForCompatibility,
        )
        .context("invalid SAML identity provider metadata")?;
        ensure!(
            idp.metadata()
                .x509_certificates(CertUse::Signing)
                .iter()
                .any(|cert| {
                    let encoded: String = cert
                        .chars()
                        .filter(|letter| !letter.is_ascii_whitespace())
                        .collect();
                    STANDARD
                        .decode(encoded)
                        .ok()
                        .is_some_and(|der| X509::from_der(&der).is_ok())
                }),
            "SAML identity provider metadata needs a valid signing certificate"
        );
        let mut policy = SpValidationPolicy::recommended();
        policy.audience = AudienceValidationPolicy::Validate;
        policy.name_id_creation = NameIdCreationPolicy::AllowCreate;
        if idp.metadata().is_want_authn_requests_signed() {
            policy.authn_requests = AuthnRequestSigningPolicy::Sign;
        }
        let sp = Saml::sp(
            SpConfig::builder(EntityId::try_new(&entity)?)
                .acs_endpoint(AcsEndpoint::post(acs.as_str())?)
                .name_id_format(NameIdFormat::Unspecified)
                .validation(policy)
                .credentials(credentials)
                .build()?,
        )?;
        let mut hash = Sha256::new();
        for identity_field in [
            entity.as_str(),
            acs.as_str(),
            idp.entity_id().as_str(),
            &settings.sp_cert_pem,
        ] {
            hash.update(identity_field.as_bytes());
            hash.update(b"\0");
        }
        if let Some(version) = &version {
            hash.update(version.id.to_le_bytes());
            hash.update(version.revision.as_bytes());
            hash.update(b"\0");
            hash.update(version.updated_at.as_bytes());
        }
        let tag = hex::encode(hash.finalize());
        let provider = Provider {
            version,
            display_name,
            tag,
            sp,
            idp,
            acs,
        };
        // Check the required redirect endpoint before publishing the configuration.
        provider.start()?;
        Ok(provider)
    }

    async fn fetch_metadata(&self, address: &str) -> Result<String> {
        let url = http_url(address).context("invalid SAML identity provider metadata URL")?;
        ensure!(
            url.scheme() == "https" || url.host_str() == Some("localhost"),
            "SAML identity provider metadata requires HTTPS"
        );
        let mut response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|_| anyhow!("could not fetch SAML identity provider metadata"))?;
        ensure!(
            response.status() == StatusCode::OK,
            "SAML identity provider metadata returned {}",
            response.status()
        );
        let mut document = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| anyhow!("could not read SAML identity provider metadata"))?
        {
            ensure!(
                document.len() + chunk.len() <= DOCUMENT_LIMIT,
                "SAML identity provider metadata document too large"
            );
            document.extend_from_slice(&chunk);
        }
        String::from_utf8(document).context("SAML metadata must be UTF-8")
    }
}

impl Provider {
    pub(crate) fn issuer(&self) -> &str {
        self.idp.entity_id().as_str()
    }

    pub(crate) fn metadata_xml(&self) -> &str {
        self.sp.metadata_xml()
    }

    pub(crate) fn start(&self) -> Result<(String, Url)> {
        let flow = self.sp.start_sso(&self.idp, StartSso::redirect())?;
        let location =
            http_url(flow.outbound.redirect_url()?).context("invalid SAML redirect location")?;
        Ok((flow.pending.request_id().as_str().to_owned(), location))
    }
}

fn display(name: &str, value: String) -> String {
    if value.is_empty() {
        name.to_owned()
    } else {
        value
    }
}

fn http_url(value: &str) -> Option<Url> {
    Url::parse(value).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
    })
}

async fn load_pem(path: &str) -> Result<String> {
    use tokio::io::AsyncReadExt;
    let file = tokio::fs::File::open(path).await?;
    let mut pem = String::new();
    file.take((DOCUMENT_LIMIT + 1) as u64)
        .read_to_string(&mut pem)
        .await?;
    ensure!(pem.len() <= DOCUMENT_LIMIT, "SAML PEM file too large");
    Ok(pem)
}
