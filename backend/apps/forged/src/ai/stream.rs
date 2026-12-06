use serde::Deserialize;
use tokio::sync::OwnedSemaphorePermit;

use super::{Error, MAX_RESPONSE};

const MAX_LINE: usize = 1 << 20;

pub(crate) struct ChatStream {
    response: reqwest::Response,
    input: Vec<u8>,
    offset: usize,
    bytes_received: usize,
    finished: bool,
    _permit: OwnedSemaphorePermit,
}

#[derive(Deserialize)]
struct Frame {
    #[serde(default)]
    choices: Vec<Choice>,
    error: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Choice {
    delta: Option<Delta>,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    content: Option<String>,
}

impl ChatStream {
    pub(super) fn new(response: reqwest::Response, permit: OwnedSemaphorePermit) -> Self {
        Self {
            response,
            input: Vec::new(),
            offset: 0,
            bytes_received: 0,
            finished: false,
            _permit: permit,
        }
    }

    pub(crate) async fn next(&mut self) -> Result<Option<String>, Error> {
        loop {
            let remaining = &self.input[self.offset..];
            if let Some(next) = remaining.iter().position(|byte| *byte == b'\n') {
                if next > MAX_LINE {
                    return Err(Error::Limit);
                }
                let line = &remaining[..next];
                self.offset += next + 1;
                let Some(payload) = line.strip_prefix(b"data:") else {
                    continue;
                };
                let payload = payload.trim_ascii();
                if payload == b"[DONE]" {
                    return Ok(None);
                }
                if payload.is_empty() {
                    continue;
                }
                let frame: Frame =
                    serde_json::from_slice(payload).map_err(|_| Error::InvalidReply)?;
                if frame.error.is_some() {
                    return Err(Error::InvalidReply);
                }
                if let Some(choice) = frame.choices.into_iter().next() {
                    self.finished |= choice.finish_reason.is_some();
                    if let Some(text) = choice
                        .delta
                        .and_then(|delta| delta.content)
                        .filter(|text| !text.is_empty())
                    {
                        return Ok(Some(text));
                    }
                }
                continue;
            }
            if remaining.len() > MAX_LINE {
                return Err(Error::Limit);
            }
            let chunk = self.response.chunk().await.map_err(|_| Error::Transport)?;
            let Some(chunk) = chunk else {
                let done = remaining
                    .strip_prefix(b"data:")
                    .is_some_and(|data| data.trim_ascii() == b"[DONE]");
                return if self.finished || done {
                    Ok(None)
                } else {
                    Err(Error::IncompleteStream)
                };
            };
            self.bytes_received = self.bytes_received.saturating_add(chunk.len());
            if self.bytes_received > MAX_RESPONSE {
                return Err(Error::Limit);
            }
            if self.offset > 0 {
                self.input.drain(..self.offset);
                self.offset = 0;
            }
            self.input.extend_from_slice(&chunk);
        }
    }
}
