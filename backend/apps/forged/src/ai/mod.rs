pub(crate) mod ci_diagnosis;
mod stream;

use std::{fmt, sync::Arc, time::Duration};

use anyhow::{Context, Result, ensure};
use reqwest::{
    Client, Url,
    header::{self, HeaderValue},
    redirect,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::Config;

pub(crate) use stream::ChatStream;

const DEFAULT_URL: &str = "https://api.deepseek.com/v1";
const DEFAULT_MODEL: &str = "deepseek-chat";
const DEFAULT_EMBEDDING_MODEL: &str = "text-embedding-3-small";
const CHAT_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RESPONSE: usize = 2 << 20;

#[derive(Clone)]
pub(crate) struct Provider(Arc<ProviderConfig>);

struct ProviderConfig {
    endpoint: Url,
    embedding_endpoint: Url,
    authorization: HeaderValue,
    model: String,
    embedding_model: String,
    client: Client,
    calls: Arc<Semaphore>,
}

pub(crate) struct Prompt {
    pub system: &'static str,
    pub user: String,
    pub max_tokens: u16,
}

pub(crate) static BACKGROUND_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

#[derive(Debug)]
pub(crate) enum Error {
    Busy,
    Transport,
    Http(reqwest::StatusCode),
    InvalidReply,
    IncompleteStream,
    Limit,
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => formatter.write_str("AI provider is busy, retry shortly"),
            Self::Transport => formatter.write_str("AI provider connection failed or timed out"),
            Self::Http(status) => {
                write!(formatter, "AI provider returned HTTP {}", status.as_u16())
            }
            Self::InvalidReply => formatter.write_str("AI provider returned an invalid response"),
            Self::IncompleteStream => formatter.write_str("AI response stream was interrupted"),
            Self::Limit => formatter.write_str("AI response exceeded the supported size"),
        }
    }
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [Message<'a>; 2],
    temperature: f32,
    max_tokens: u16,
    stream: bool,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'static str,
    content: &'a str,
}

#[derive(Deserialize)]
struct ChatReply {
    #[serde(default)]
    choices: Vec<ChatChoice>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatContent,
}

#[derive(Deserialize)]
struct ChatContent {
    content: String,
}

#[derive(Deserialize)]
struct EmbeddingReply {
    data: Vec<Embedding>,
}

#[derive(Deserialize)]
struct Embedding {
    index: usize,
    embedding: Vec<f32>,
}

impl Provider {
    pub(crate) fn configure(config: &Config) -> Result<Option<Self>> {
        if config.ai_api_key.trim().is_empty() {
            return Ok(None);
        }
        let base = config.ai_base_url.trim();
        let mut endpoint = Url::parse(if base.is_empty() { DEFAULT_URL } else { base })
            .context("invalid AI provider URL")?;
        ensure!(
            matches!(endpoint.scheme(), "https" | "http")
                && endpoint.host_str().is_some()
                && endpoint.username().is_empty()
                && endpoint.password().is_none()
                && endpoint.query().is_none()
                && endpoint.fragment().is_none(),
            "AI provider URL must be HTTP(S) without credentials, query, or fragment"
        );
        let mut embedding_endpoint = endpoint.clone();
        embedding_endpoint
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("invalid AI embedding provider URL"))?
            .pop_if_empty()
            .push("embeddings");
        endpoint
            .path_segments_mut()
            .map_err(|_| anyhow::anyhow!("AI provider URL cannot contain a path"))?
            .pop_if_empty()
            .extend(["chat", "completions"]);
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {}", config.ai_api_key.trim()))
                .context("invalid AI provider API key")?;
        authorization.set_sensitive(true);
        let model = config.ai_model.trim();
        let embedding_model = config.ai_embedding_model.trim();
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()
            .context("initialize AI provider client")?;
        Ok(Some(Self(Arc::new(ProviderConfig {
            endpoint,
            embedding_endpoint,
            authorization,
            model: if model.is_empty() {
                DEFAULT_MODEL.into()
            } else {
                model.into()
            },
            embedding_model: if embedding_model.is_empty() {
                DEFAULT_EMBEDDING_MODEL.into()
            } else {
                embedding_model.into()
            },
            client,
            calls: Arc::new(Semaphore::new(8)),
        }))))
    }

    pub(crate) fn model(&self) -> &str {
        &self.0.model
    }

    pub(crate) fn embedding_model(&self) -> &str {
        &self.0.embedding_model
    }

    pub(crate) async fn embed(&self, inputs: &[String]) -> Result<Vec<Vec<f32>>, Error> {
        let _permit = self
            .0
            .calls
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let body = serde_json::to_vec(&serde_json::json!({
            "model": self.embedding_model(), "input": inputs,
        }))
        .map_err(|_| Error::InvalidReply)?;
        let response = self
            .send(&self.0.embedding_endpoint, body, CHAT_TIMEOUT, false)
            .await?;
        let reply: EmbeddingReply = json_response(response).await?;
        let mut vectors = vec![Vec::new(); inputs.len()];
        for row in reply.data {
            let Some(slot) = vectors.get_mut(row.index) else {
                return Err(Error::InvalidReply);
            };
            if !slot.is_empty()
                || row.embedding.is_empty()
                || row.embedding.len() > 8192
                || !row.embedding.iter().all(|value| value.is_finite())
            {
                return Err(Error::InvalidReply);
            }
            *slot = row.embedding;
        }
        let dimension = vectors.first().map_or(0, Vec::len);
        if dimension == 0 || vectors.iter().any(|vector| vector.len() != dimension) {
            return Err(Error::InvalidReply);
        }
        Ok(vectors)
    }

    pub(crate) async fn chat(&self, prompt: &Prompt) -> Result<String, Error> {
        self.chat_with_timeout(prompt, CHAT_TIMEOUT).await
    }

    pub(crate) async fn chat_with_timeout(
        &self,
        prompt: &Prompt,
        timeout: Duration,
    ) -> Result<String, Error> {
        let (response, _permit) = self.request(prompt, timeout, false).await?;
        let reply: ChatReply = json_response(response).await?;
        if reply.error.is_some() {
            return Err(Error::InvalidReply);
        }
        reply
            .choices
            .into_iter()
            .next()
            .map(|choice| choice.message.content)
            .filter(|content| !content.trim().is_empty())
            .ok_or(Error::InvalidReply)
    }

    pub(crate) async fn stream(
        &self,
        prompt: &Prompt,
        timeout: Duration,
    ) -> Result<ChatStream, Error> {
        let (response, permit) = self.request(prompt, timeout, true).await?;
        Ok(ChatStream::new(response, permit))
    }

    async fn request(
        &self,
        prompt: &Prompt,
        timeout: Duration,
        stream: bool,
    ) -> Result<(reqwest::Response, OwnedSemaphorePermit), Error> {
        let permit = self
            .0
            .calls
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Busy)?;
        let request = ChatRequest {
            model: self.model(),
            max_tokens: prompt.max_tokens,
            temperature: 0.2,
            stream,
            messages: [
                Message {
                    role: "system",
                    content: prompt.system,
                },
                Message {
                    role: "user",
                    content: &prompt.user,
                },
            ],
        };
        let body = serde_json::to_vec(&request).map_err(|_| Error::InvalidReply)?;
        let response = self.send(&self.0.endpoint, body, timeout, stream).await?;
        Ok((response, permit))
    }

    async fn send(
        &self,
        endpoint: &Url,
        body: Vec<u8>,
        timeout: Duration,
        stream: bool,
    ) -> Result<reqwest::Response, Error> {
        let response = self
            .0
            .client
            .post(endpoint.clone())
            .timeout(timeout)
            .header(header::AUTHORIZATION, self.0.authorization.clone())
            .header(header::CONTENT_TYPE, "application/json")
            .header(
                header::ACCEPT,
                if stream {
                    "text/event-stream"
                } else {
                    "application/json"
                },
            )
            .body(body)
            .send()
            .await
            .map_err(|_| Error::Transport)?;
        if !response.status().is_success() {
            return Err(Error::Http(response.status()));
        }
        if response
            .content_length()
            .is_some_and(|len| len > MAX_RESPONSE as u64)
        {
            return Err(Error::Limit);
        }
        Ok(response)
    }
}

async fn json_response<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
) -> Result<T, Error> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::Transport)? {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE {
            return Err(Error::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| Error::InvalidReply)
}
