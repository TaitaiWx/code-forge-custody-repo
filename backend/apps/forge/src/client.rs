use std::{fmt, io::Read, time::Duration};

use anyhow::{Context, Result, ensure};
use reqwest::{
    Method, StatusCode, Url,
    blocking::{Client, ClientBuilder, RequestBuilder, Response},
    header::HeaderMap,
    redirect,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::{
    Repository,
    config::{self, Credential},
};

pub(crate) struct Api {
    pub(crate) host: String,
    pub(crate) credential: Credential,
    base: Url,
    http: Client,
}

impl Api {
    pub(crate) fn for_host(host_flag: Option<&str>) -> Result<Self> {
        let (host, credential) = config::load()?.resolve(host_flag)?;
        Self::new(host, credential)
    }

    pub(crate) fn new(host: String, credential: Credential) -> Result<Self> {
        let base = parse_host(&host)?;
        let http = client_builder(Duration::from_secs(60)).build()?;
        Ok(Self {
            host,
            credential,
            base,
            http,
        })
    }

    pub(crate) fn url(&self, segments: &[&str]) -> Url {
        endpoint(&self.base, segments)
    }

    pub(crate) fn repo_url(&self, repo: &Repository, suffix: &[&str]) -> Url {
        let mut url = self.url(&["api", "repos", &repo.owner, &repo.name]);
        url.path_segments_mut()
            .expect("HTTP URLs have path segments")
            .extend(suffix.iter().copied());
        url
    }

    pub(crate) fn get<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        self.request(Method::GET, url, None, None)
    }

    pub(crate) fn post<T: DeserializeOwned>(&self, url: Url, body: &Value) -> Result<T> {
        self.request(Method::POST, url, Some(body), None)
    }

    pub(crate) fn post_empty(&self, url: Url, body: &Value) -> Result<()> {
        self.send(Method::POST, url, |request| request.json(body))?;
        Ok(())
    }

    pub(crate) fn put<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        self.request(Method::PUT, url, None, None)
    }

    pub(crate) fn delete(&self, url: Url) -> Result<()> {
        self.send(Method::DELETE, url, std::convert::identity)?;
        Ok(())
    }

    pub(crate) fn get_response(&self, url: Url, headers: HeaderMap) -> Result<Response> {
        self.send(Method::GET, url, |request| request.headers(headers))
    }

    pub(crate) fn upload(&self, url: Url, file: std::fs::File, content_type: &str) -> Result<()> {
        self.send(Method::PUT, url, |request| {
            request
                .timeout(Duration::from_secs(1800))
                .header(reqwest::header::CONTENT_TYPE, content_type)
                .body(file)
        })?;
        Ok(())
    }

    pub(crate) fn get_with_timeout<T: DeserializeOwned>(
        &self,
        url: Url,
        timeout: Duration,
    ) -> Result<T> {
        self.request(Method::GET, url, None, Some(timeout))
    }

    pub(crate) fn post_with_timeout<T: DeserializeOwned>(
        &self,
        url: Url,
        body: &Value,
        timeout: Duration,
    ) -> Result<T> {
        self.request(Method::POST, url, Some(body), Some(timeout))
    }

    fn request<T: DeserializeOwned>(
        &self,
        method: Method,
        url: Url,
        body: Option<&Value>,
        timeout: Option<Duration>,
    ) -> Result<T> {
        let location = request_location(&method, &url);
        self.send(method, url, |mut request| {
            if let Some(body) = body {
                request = request.json(body);
            }
            if let Some(timeout) = timeout {
                request = request.timeout(timeout);
            }
            request
        })?
        .json()
        .map_err(reqwest::Error::without_url)
        .with_context(|| format!("decode {location} response"))
    }

    fn send(
        &self,
        method: Method,
        url: Url,
        configure: impl FnOnce(RequestBuilder) -> RequestBuilder,
    ) -> Result<Response> {
        let location = request_location(&method, &url);
        let mut request = self.http.request(method, url);
        let credential = &self.credential;
        if credential.token.starts_with("forged_pat_") {
            request = request.bearer_auth(&credential.token);
        } else if !credential.user.is_empty() && !credential.token.is_empty() {
            request = request.basic_auth(&credential.user, Some(&credential.token));
        }
        let response = configure(request)
            .send()
            .map_err(reqwest::Error::without_url)
            .with_context(|| location.clone())?;
        check_status(response, location)
    }
}

pub(crate) fn parse_host(input: &str) -> Result<Url> {
    let host = Url::parse(input).context("invalid forge host URL")?;
    ensure!(
        matches!(host.scheme(), "http" | "https")
            && host.has_host()
            && host.username().is_empty()
            && host.password().is_none()
            && host.query().is_none()
            && host.fragment().is_none(),
        "forge host must be an HTTP(S) URL without credentials, query, or fragment"
    );
    Ok(host)
}

pub(crate) fn endpoint(base: &Url, segments: &[&str]) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .expect("HTTP URLs have path segments")
        .pop_if_empty()
        .extend(segments.iter().copied());
    url
}

pub(crate) fn client_builder(timeout: Duration) -> ClientBuilder {
    Client::builder()
        .timeout(timeout)
        .user_agent(concat!("forge/", env!("CARGO_PKG_VERSION")))
        .redirect(redirect::Policy::custom(|attempt| {
            let previous = attempt.previous();
            if previous.len() >= 10
                || previous
                    .first()
                    .is_some_and(|origin| origin.origin() != attempt.url().origin())
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }))
}

pub(crate) fn request_location(method: &Method, url: &Url) -> String {
    let path = url.path();
    match url.query() {
        Some(query) => format!("{method} {path}?{query}"),
        None => format!("{method} {path}"),
    }
}

#[derive(Debug)]
pub(crate) struct HttpError {
    pub(crate) status: StatusCode,
    location: String,
    message: String,
}

impl fmt::Display for HttpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}: {}: {}",
            self.location,
            self.status.as_u16(),
            self.message
        )
    }
}

impl std::error::Error for HttpError {}

pub(crate) fn check_status(response: Response, location: String) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let mut bytes = Vec::new();
    let _ = response.take(4096).read_to_end(&mut bytes);
    let error = serde_json::from_slice::<Value>(&bytes).ok();
    let message = error
        .as_ref()
        .and_then(|value| value.get("error").and_then(Value::as_str))
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| String::from_utf8_lossy(&bytes).trim().to_owned());
    Err(HttpError {
        status,
        location,
        message,
    }
    .into())
}

pub(crate) fn not_found(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<HttpError>()
        .is_some_and(|error| error.status == StatusCode::NOT_FOUND)
}
