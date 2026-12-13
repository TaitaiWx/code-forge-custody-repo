use std::{
    fmt,
    io::{self, BufRead, BufReader, Write},
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use clap::Args;
use reqwest::{StatusCode, Url, header};
use serde::{
    Deserialize, Deserializer,
    de::{self, SeqAccess, Visitor},
};

use crate::{
    RepoOption,
    client::{Api, HttpError},
};

#[derive(Args)]
pub(crate) struct Options {
    #[command(flatten)]
    repo: RepoOption,
    #[arg(value_parser = clap::value_parser!(i64).range(1..))]
    job_id: i64,
    /// Start at this log sequence, inclusive.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(i64).range(0..))]
    from: i64,
    /// Print new lines as they arrive until the job finishes.
    #[arg(short, long)]
    follow: bool,
    /// Print matching log lines, ignoring case and terminal colors.
    #[arg(long, conflicts_with = "follow")]
    search: Option<String>,
}

#[derive(Deserialize)]
struct LogLine {
    seq: i64,
    line: String,
}

pub(super) fn run(options: Options) -> Result<()> {
    let api = Api::for_host(options.repo.host.host.as_deref())?;
    let id = options.job_id.to_string();
    let repo = &options.repo.repository;
    let mut output = io::stdout().lock();
    if options.follow {
        let url = api.repo_url(repo, &["jobs", &id, "logs", "stream"]);
        return follow(&api, url, options.from, &mut output);
    }

    let mut url = api.repo_url(repo, &["jobs", &id, "logs"]);
    if let Some(term) = options.search {
        #[derive(Deserialize)]
        struct Page {
            lines: Vec<LogLine>,
            next: Option<i64>,
        }
        let mut cursor = options.from;
        loop {
            url.query_pairs_mut()
                .clear()
                .append_pair("q", &term)
                .append_pair("from", &cursor.to_string());
            let page: Page = api.get(url.clone())?;
            for line in page.lines {
                writeln!(output, "{}\t{}", line.seq, line.line)?;
            }
            let Some(next) = page.next else { break };
            ensure!(next > cursor, "search cursor did not advance");
            cursor = next;
        }
        return output.flush().context("flush search results");
    }
    url.query_pairs_mut()
        .append_pair("from", &options.from.to_string());
    let response = api.get_response(url, header::HeaderMap::new())?;
    let mut decoder = serde_json::Deserializer::from_reader(BufReader::new(response));
    decoder
        .deserialize_seq(PrintLogs(&mut output))
        .context("read job logs")?;
    decoder.end().context("finish reading job logs")?;
    output.flush().context("flush job logs")
}

struct PrintLogs<'a, W>(&'a mut W);

impl<'de, W: Write> Visitor<'de> for PrintLogs<'_, W> {
    type Value = ();

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a list of job log lines")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut lines: A) -> Result<(), A::Error> {
        while let Some(line) = lines.next_element::<LogLine>()? {
            writeln!(self.0, "{}", line.line).map_err(de::Error::custom)?;
        }
        Ok(())
    }
}

fn follow(api: &Api, url: Url, from: i64, output: &mut impl Write) -> Result<()> {
    let mut last = (from > 0).then(|| from - 1);
    let mut retries = 0;
    loop {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("text/event-stream"),
        );
        if let Some(last) = last {
            // The server advances the cursor by one. Replay the final sequence
            // if advancing would overflow, and suppress it locally.
            headers.insert("last-event-id", last.min(i64::MAX - 1).to_string().parse()?);
        }
        let error = match api.get_response(url.clone(), headers) {
            Ok(response) => {
                ensure!(
                    response.status() == StatusCode::OK
                        && response
                            .headers()
                            .get(header::CONTENT_TYPE)
                            .and_then(|value| value.to_str().ok())
                            .is_some_and(
                                |value| value.split(';').next() == Some("text/event-stream")
                            ),
                    "unexpected response for job log stream"
                );
                let before = last;
                let Some(error) = print_stream(BufReader::new(response), output, &mut last)? else {
                    return Ok(());
                };
                if last != before {
                    retries = 0;
                }
                error.into()
            }
            Err(error) if retryable(&error) => error,
            Err(error) => return Err(error),
        };
        if retries == 3 {
            return Err(error).context("job log stream disconnected before the job finished");
        }
        retries += 1;
        thread::sleep(Duration::from_secs(1));
    }
}

fn retryable(error: &anyhow::Error) -> bool {
    error.downcast_ref::<HttpError>().is_some_and(|error| {
        error.status.is_server_error() || error.status == StatusCode::TOO_MANY_REQUESTS
    }) || error
        .downcast_ref::<reqwest::Error>()
        .is_some_and(|error| error.is_connect() || error.is_timeout() || error.is_request())
}

// A read error or EOF can be resumed with the last printed sequence. Output
// and decoding errors are fatal because retrying them cannot advance it.
fn print_stream(
    mut input: impl BufRead,
    output: &mut impl Write,
    last: &mut Option<i64>,
) -> Result<Option<io::Error>> {
    let mut line = String::new();
    let mut event = String::new();
    let mut data = String::new();
    loop {
        line.clear();
        match input.read_line(&mut line) {
            Ok(0) => return Ok(Some(io::ErrorKind::UnexpectedEof.into())),
            Err(error) => return Ok(Some(error)),
            Ok(_) => {}
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            if !data.is_empty() {
                match event.as_str() {
                    "end" => return Ok(None),
                    "" | "message" => {
                        let line: LogLine =
                            serde_json::from_str(&data).context("decode job log event")?;
                        if last.is_none_or(|last| line.seq > last) {
                            writeln!(output, "{}", line.line).context("write job log line")?;
                            output.flush().context("flush job log line")?;
                            *last = Some(line.seq);
                        }
                    }
                    _ => {}
                }
            }
            event.clear();
            data.clear();
        } else {
            let (field, value) = line.split_once(':').unwrap_or((line, ""));
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event" => {
                    event.clear();
                    event.push_str(value);
                }
                "data" => {
                    data.push_str(value);
                    data.push('\n');
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resumes_at_last_complete_log_and_stops_at_end() {
        let mut output = Vec::new();
        let mut last = Some(3);
        let first =
            ": ping\r\n\r\nid: 4\r\ndata: {\"seq\":4,\"line\":\"first\"}\r\n\r\ndata: {\"seq\":5";
        assert!(
            print_stream(first.as_bytes(), &mut output, &mut last)
                .unwrap()
                .is_some()
        );
        assert_eq!(last, Some(4));
        assert_eq!(output, b"first\n");

        let resumed = "data: {\"seq\":4,\"line\":\"duplicate\"}\n\nid: 5\ndata: {\"seq\":5,\ndata: \"line\":\"final\"}\n\nevent: end\ndata: {}\n\n";
        assert!(
            print_stream(resumed.as_bytes(), &mut output, &mut last)
                .unwrap()
                .is_none()
        );
        assert_eq!(last, Some(5));
        assert_eq!(output, b"first\nfinal\n");
    }
}
