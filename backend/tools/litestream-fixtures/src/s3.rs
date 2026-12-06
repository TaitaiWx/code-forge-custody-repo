use std::{fs, net::SocketAddr, path::PathBuf};

use anyhow::{Result, anyhow, ensure};
use clap::Args;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use s3s::{auth::SimpleAuth, service::S3ServiceBuilder};
use s3s_fs::FileSystem;

#[derive(Args)]
pub(super) struct Options {
    #[arg(long, default_value = "127.0.0.1:9100")]
    addr: SocketAddr,
    #[arg(long)]
    root: PathBuf,
    #[arg(long, default_value = "forged-backup")]
    bucket: String,
    #[arg(long)]
    access_key: String,
    #[arg(long)]
    secret_key: String,
}

pub(super) async fn run(options: Options) -> Result<()> {
    ensure!(
        (3..=63).contains(&options.bucket.len())
            && options
                .bucket
                .bytes()
                .all(|byte| { byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-' }),
        "fixture bucket must contain 3 to 63 lowercase letters, digits or hyphens"
    );
    fs::create_dir_all(options.root.join(&options.bucket))?;
    let files = FileSystem::new(&options.root)
        .map_err(|error| anyhow!("open fixture S3 storage: {error:?}"))?;
    let mut builder = S3ServiceBuilder::new(files);
    builder.set_auth(SimpleAuth::from_single(
        options.access_key,
        options.secret_key,
    ));
    let service = builder.build().into_shared();
    let listener = super::listen(options.addr).await?;
    tokio::select! {
        result = super::shutdown() => result,
        result = async {
            loop {
                let (socket, _) = listener.accept().await?;
                let service = service.clone();
                tokio::spawn(async move {
                    if let Err(error) = http1::Builder::new()
                        .serve_connection(TokioIo::new(socket), service)
                        .await
                    {
                        eprintln!("S3 fixture connection: {error}");
                    }
                });
            }
        } => result,
    }
}
