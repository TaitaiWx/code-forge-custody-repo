use std::{path::Path, pin::Pin, time::Duration};

use anyhow::{Context, Result, ensure};
use aws_config::{BehaviorVersion, meta::region::RegionProviderChain};
use aws_sdk_s3::{
    Client,
    config::{self, Region, RequestChecksumCalculation, ResponseChecksumValidation},
    error::{ProvideErrorMetadata, SdkError},
    operation::abort_multipart_upload::builders::AbortMultipartUploadFluentBuilder,
    primitives::ByteStream,
    types::{CompletedMultipartUpload, CompletedPart},
};
use aws_smithy_types::{byte_stream::Length, timeout::TimeoutConfig};
use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::{io::AsyncRead, runtime::Handle, task::JoinHandle, time::timeout};
use tokio_util::task::TaskTracker;
use url::Url;

const MULTIPART_THRESHOLD: u64 = 64 << 20;
const PART_SIZE: u64 = 16 << 20;
const MAX_PARTS: u64 = 10_000;
const PART_CONCURRENCY: usize = 2;
const FILE_READ_BUFFER: usize = 64 << 10;
const RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(60);
const UPLOAD_TIMEOUT_BYTES_PER_SECOND: u64 = 64 << 10;
const ABORT_TIMEOUT: Duration = Duration::from_secs(20);

pub struct S3Config {
    pub bucket: String,
    pub prefix: String,
    pub region: String,
    pub endpoint: String,
}

pub struct OpenedObject {
    pub len: u64,
    pub reader: Pin<Box<dyn AsyncRead + Send>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectRange {
    start: u64,
    end: u64,
    total: u64,
}

impl ObjectRange {
    pub fn new(start: u64, end: u64, total: u64) -> Option<Self> {
        (start <= end && end < total).then_some(Self { start, end, total })
    }

    pub fn start(self) -> u64 {
        self.start
    }

    pub fn total(self) -> u64 {
        self.total
    }

    pub fn content_range(self) -> String {
        format!("bytes {}-{}/{}", self.start, self.end, self.total)
    }

    pub fn content_length(self) -> u64 {
        self.end - self.start + 1
    }
}

#[derive(Clone)]
pub struct S3 {
    client: Client,
    bucket: String,
    prefix: String,
    aborts: TaskTracker,
}

impl S3 {
    pub async fn connect(settings: S3Config) -> Result<Self> {
        ensure!(
            !settings.bucket.is_empty(),
            "FORGED_S3_BUCKET is required when configuring shared storage"
        );
        ensure!(valid_bucket(&settings.bucket), "invalid FORGED_S3_BUCKET");
        ensure!(
            settings.prefix.is_empty() || valid_key(&settings.prefix),
            "invalid FORGED_S3_PREFIX"
        );
        let custom_endpoint = !settings.endpoint.is_empty();
        ensure!(
            !custom_endpoint || valid_endpoint(&settings.endpoint),
            "FORGED_S3_ENDPOINT must be an HTTP(S) URL without credentials, query, or fragment"
        );

        let region = (!settings.region.is_empty()).then(|| Region::new(settings.region));
        let region = RegionProviderChain::first_try(region)
            .or_default_provider()
            .region()
            .await
            .filter(|region| !region.as_ref().is_empty())
            .or_else(|| custom_endpoint.then(|| Region::new("us-east-1")))
            .context("set AWS_REGION for shared S3 storage")?;
        let sdk_config = aws_config::defaults(BehaviorVersion::latest())
            .region(region)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .load()
            .await;
        let mut config = config::Builder::from(&sdk_config).timeout_config(
            sdk_config
                .timeout_config()
                .map_or_else(TimeoutConfig::builder, TimeoutConfig::to_builder)
                .read_timeout(RESPONSE_HEADER_TIMEOUT)
                .build(),
        );
        if custom_endpoint {
            config = config
                .endpoint_url(settings.endpoint)
                .force_path_style(true);
        }
        Ok(Self {
            client: Client::from_conf(config.build()),
            bucket: settings.bucket,
            prefix: settings.prefix,
            aborts: TaskTracker::new(),
        })
    }

    pub async fn open(&self, key: &str) -> Result<Option<OpenedObject>> {
        self.open_range(key, None).await
    }

    pub async fn open_range(
        &self,
        key: &str,
        range: Option<ObjectRange>,
    ) -> Result<Option<OpenedObject>> {
        let response = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(self.object_key(key)?)
            .set_range(range.map(|r| format!("bytes={}-{}", r.start, r.end)))
            .send()
            .await;
        let output = match response {
            Ok(output) => output,
            Err(error)
                if matches!(
                    error.as_service_error().and_then(|error| error.code()),
                    Some("NoSuchKey" | "NotFound")
                ) =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error).context("get S3 object"),
        };
        let len = output
            .content_length()
            .and_then(|len| u64::try_from(len).ok())
            .context("S3 response has no valid content length")?;
        if let Some(range) = range {
            ensure!(
                output.content_range() == Some(range.content_range().as_str())
                    && len == range.content_length(),
                "S3 object range mismatch"
            );
        }
        Ok(Some(OpenedObject {
            len,
            reader: Box::pin(output.body.into_async_read()),
        }))
    }

    pub async fn put(&self, key: &str, path: &Path, len: u64) -> Result<()> {
        self.upload(key, path, len, false).await?;
        Ok(())
    }

    /// Publish only when the target key is absent. A failed precondition returns `false`.
    pub async fn put_if_absent(&self, key: &str, path: &Path, len: u64) -> Result<bool> {
        self.upload(key, path, len, true).await
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        self.client
            .delete_object()
            .bucket(&self.bucket)
            .key(self.object_key(key)?)
            .send()
            .await
            .context("delete S3 object")?;
        Ok(())
    }

    /// Wait for multipart cleanup after dropping active uploads during shutdown.
    pub async fn drain_upload_aborts(&self) {
        self.aborts.close();
        self.aborts.wait().await;
    }

    fn object_key(&self, key: &str) -> Result<String> {
        ensure!(valid_key(key), "invalid S3 object key");
        if self.prefix.is_empty() {
            Ok(key.to_owned())
        } else {
            Ok(format!("{}/{key}", self.prefix))
        }
    }

    async fn upload(&self, key: &str, path: &Path, len: u64, if_absent: bool) -> Result<bool> {
        let key = self.object_key(key)?;
        let metadata = tokio::fs::metadata(path)
            .await
            .context("inspect S3 upload file")?;
        ensure!(
            metadata.is_file(),
            "S3 upload source must be a regular file"
        );
        ensure!(metadata.len() == len, "S3 upload file length mismatch");
        ensure!(i64::try_from(len).is_ok(), "S3 upload file is too large");

        if len >= MULTIPART_THRESHOLD {
            return self.upload_multipart(&key, path, len, if_absent).await;
        }
        let response = self
            .client
            .put_object()
            .bucket(&self.bucket)
            .key(key)
            .set_if_none_match(if_absent.then(|| "*".to_owned()))
            .content_length(len as i64)
            .body(file_body(path, 0, len).await?)
            .customize()
            .config_override(upload_timeout(len))
            .send()
            .await;
        upload_result(response, if_absent).context("put S3 object")
    }

    async fn upload_multipart(
        &self,
        key: &str,
        path: &Path,
        len: u64,
        if_absent: bool,
    ) -> Result<bool> {
        let created = self
            .client
            .create_multipart_upload()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .context("start S3 multipart upload")?;
        let upload_id = created
            .upload_id()
            .filter(|id| !id.is_empty())
            .context("S3 response had no multipart upload ID")?;
        let mut abort = AbortUpload {
            tracker: &self.aborts,
            runtime: Handle::current(),
            request: Some(
                self.client
                    .abort_multipart_upload()
                    .bucket(&self.bucket)
                    .key(key)
                    .upload_id(upload_id),
            ),
        };

        let result = async {
            let parts = self.upload_parts(key, upload_id, path, len).await?;
            let response = self
                .client
                .complete_multipart_upload()
                .bucket(&self.bucket)
                .key(key)
                .upload_id(upload_id)
                .multipart_upload(
                    CompletedMultipartUpload::builder()
                        .set_parts(Some(parts))
                        .build(),
                )
                .set_if_none_match(if_absent.then(|| "*".to_owned()))
                .send()
                .await;
            upload_result(response, if_absent).context("complete S3 multipart upload")
        }
        .await;
        if matches!(&result, Ok(true)) {
            abort.request = None;
        } else if let Some(task) = abort.start()
            && let Err(cleanup_error) = task.await.context("join S3 multipart cleanup")?
        {
            return match result {
                Ok(_) => Err(cleanup_error),
                Err(error) => {
                    Err(error.context(format!("S3 multipart cleanup failed: {cleanup_error:#}")))
                }
            };
        }
        result
    }

    async fn upload_parts(
        &self,
        key: &str,
        upload_id: &str,
        path: &Path,
        len: u64,
    ) -> Result<Vec<CompletedPart>> {
        let part_size = PART_SIZE.max(len / MAX_PARTS + 1);
        let mut requests = (0..len.div_ceil(part_size)).map(|index| async move {
            let offset = index * part_size;
            let part_len = part_size.min(len - offset);
            let part_number = (index + 1) as i32;
            let output = self
                .client
                .upload_part()
                .bucket(&self.bucket)
                .key(key)
                .upload_id(upload_id)
                .part_number(part_number)
                .content_length(part_len as i64)
                .body(file_body(path, offset, part_len).await?)
                .customize()
                .config_override(upload_timeout(part_len))
                .send()
                .await
                .with_context(|| format!("upload S3 part {part_number}"))?;
            Ok(CompletedPart::builder()
                .part_number(part_number)
                .e_tag(
                    output
                        .e_tag()
                        .context("S3 upload part response has no ETag")?,
                )
                .build())
        });
        let mut uploading = FuturesUnordered::new();
        uploading.extend(requests.by_ref().take(PART_CONCURRENCY));
        let mut parts = Vec::new();
        let mut failure = None;
        while let Some(part) = uploading.next().await {
            match part {
                Ok(part) => parts.push(part),
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
            // Let in-flight requests finish before aborting, since S3 may retain parts
            // that finish uploading after the abort.
            if failure.is_none() {
                uploading.extend(requests.next());
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        parts.sort_unstable_by_key(CompletedPart::part_number);
        Ok(parts)
    }
}

async fn file_body(path: &Path, offset: u64, len: u64) -> Result<ByteStream> {
    ByteStream::read_from()
        .path(path)
        .offset(offset)
        .length(Length::Exact(len))
        .buffer_size(FILE_READ_BUFFER)
        .build()
        .await
        .context("open S3 upload file range")
}

fn upload_timeout(len: u64) -> config::Builder {
    // The connector counts time spent sending the body toward its read timeout.
    // Let the SDK bound the whole upload attempt so uploads share a connection pool.
    let send_allowance = Duration::from_secs(len.div_ceil(UPLOAD_TIMEOUT_BYTES_PER_SECOND));
    let timeout = TimeoutConfig::builder()
        .disable_read_timeout()
        .operation_attempt_timeout(RESPONSE_HEADER_TIMEOUT + send_allowance)
        .build();
    config::Builder::new().timeout_config(timeout)
}

fn upload_result<T, E>(response: Result<T, SdkError<E>>, if_absent: bool) -> Result<bool>
where
    E: std::error::Error + Send + Sync + 'static,
{
    match response {
        Ok(_) => Ok(true),
        Err(error)
            if if_absent
                && error
                    .raw_response()
                    .is_some_and(|response| response.status().as_u16() == 412) =>
        {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

struct AbortUpload<'a> {
    tracker: &'a TaskTracker,
    runtime: Handle,
    request: Option<AbortMultipartUploadFluentBuilder>,
}

impl AbortUpload<'_> {
    fn start(&mut self) -> Option<JoinHandle<Result<()>>> {
        let request = self.request.take()?;
        Some(self.tracker.spawn_on(async move {
            let result = match timeout(ABORT_TIMEOUT, request.send()).await {
                Ok(Ok(_)) => Ok(()),
                Ok(Err(error))
                    if error.as_service_error().and_then(|error| error.code())
                        == Some("NoSuchUpload") =>
                {
                    Ok(())
                }
                Ok(Err(error)) => Err(error).context("abort S3 multipart upload"),
                Err(error) => Err(error).context("S3 multipart abort timed out"),
            };
            if let Err(error) = &result {
                tracing::warn!(error = %format_args!("{error:#}"), "S3 multipart upload cleanup failed");
            }
            result
        }, &self.runtime))
    }
}

impl Drop for AbortUpload<'_> {
    fn drop(&mut self) {
        // A cancelled transfer still needs cleanup. Dropping the handle detaches the task.
        drop(self.start());
    }
}

fn valid_key(key: &str) -> bool {
    !key.contains(['\\', '\0', '\r', '\n'])
        && key
            .split('/')
            .all(|component| !matches!(component, "" | "." | ".."))
}

fn valid_bucket(bucket: &str) -> bool {
    fn alphanumeric(byte: u8) -> bool {
        byte.is_ascii_lowercase() || byte.is_ascii_digit()
    }

    let bytes = bucket.as_bytes();
    (3..=63).contains(&bytes.len())
        && alphanumeric(bytes[0])
        && alphanumeric(bytes[bytes.len() - 1])
        && bytes
            .iter()
            .all(|&byte| alphanumeric(byte) || matches!(byte, b'.' | b'-'))
}

fn valid_endpoint(endpoint: &str) -> bool {
    let Some((_, authority_and_path)) = endpoint.split_once("://") else {
        return false;
    };
    let authority = authority_and_path.split('/').next().unwrap_or_default();
    !authority.is_empty()
        && !authority.contains(['@', '\\'])
        && Url::parse(endpoint).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.query().is_none()
                && url.fragment().is_none()
        })
}
