use serde::Deserialize;

use super::blob;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Manifest {
    media_type: Option<String>,
    schema_version: Option<u64>,
    pub(super) config: Option<Descriptor>,
    #[serde(default)]
    pub(super) layers: Vec<Descriptor>,
    #[serde(default)]
    pub(super) blobs: Vec<Descriptor>,
    #[serde(default)]
    pub(super) manifests: Vec<Descriptor>,
    #[serde(rename = "fsLayers", default)]
    pub(super) fs_layers: Vec<FsLayer>,
    pub(super) subject: Option<Descriptor>,
}

impl Manifest {
    pub(super) fn content_type(&self) -> &'static str {
        match self.media_type.as_deref() {
            Some("application/vnd.oci.image.index.v1+json") => {
                "application/vnd.oci.image.index.v1+json"
            }
            Some("application/vnd.oci.image.manifest.v1+json") => {
                "application/vnd.oci.image.manifest.v1+json"
            }
            Some("application/vnd.oci.artifact.manifest.v1+json") => {
                "application/vnd.oci.artifact.manifest.v1+json"
            }
            Some("application/vnd.docker.distribution.manifest.v1+json") => {
                "application/vnd.docker.distribution.manifest.v1+json"
            }
            Some("application/vnd.docker.distribution.manifest.v1+prettyjws") => {
                "application/vnd.docker.distribution.manifest.v1+prettyjws"
            }
            Some("application/vnd.docker.distribution.manifest.list.v2+json") => {
                "application/vnd.docker.distribution.manifest.list.v2+json"
            }
            _ if self.schema_version == Some(1) => {
                "application/vnd.docker.distribution.manifest.v1+json"
            }
            _ if !self.manifests.is_empty() => {
                "application/vnd.docker.distribution.manifest.list.v2+json"
            }
            _ => "application/vnd.docker.distribution.manifest.v2+json",
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Descriptor {
    pub(super) digest: String,
    #[serde(default)]
    pub(super) urls: Vec<String>,
    pub(super) data: Option<serde_json::Value>,
}

impl Descriptor {
    pub(super) fn local_digest(&self) -> Option<&str> {
        (self.urls.is_empty() && self.data.is_none() && blob::sha256(&self.digest).is_some())
            .then_some(&self.digest)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FsLayer {
    pub(super) blob_sum: String,
}
