use std::net::SocketAddr;

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;

mod s3;
mod sftp;

#[derive(Parser)]
#[command(about = "Loopback S3 and SFTP fixtures for Litestream restore rehearsals")]
struct Cli {
    #[command(subcommand)]
    service: Service,
}

#[derive(Subcommand)]
enum Service {
    S3(s3::Options),
    Sftp(sftp::Options),
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().service {
        Service::S3(options) => s3::run(options).await,
        Service::Sftp(options) => sftp::run(options).await,
    }
}

async fn listen(address: SocketAddr) -> Result<TcpListener> {
    ensure!(
        address.ip().is_loopback(),
        "fixtures require a loopback address"
    );
    let listener = TcpListener::bind(address).await?;
    println!("READY {}", listener.local_addr()?);
    Ok(listener)
}

async fn shutdown() -> Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => {},
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}
