use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use reqwest::ClientBuilder;
use url::{Host, Url};

/// Use validated addresses for the connection, independently of later DNS changes.
pub(crate) async fn pin_public_destination(
    builder: ClientBuilder,
    url: &Url,
) -> Result<ClientBuilder> {
    ensure!(
        matches!(url.scheme(), "http" | "https"),
        "unsupported destination scheme"
    );
    let builder = builder.no_proxy();
    match url.host().context("missing destination host")? {
        Host::Domain(host) => {
            let port = url
                .port_or_known_default()
                .context("missing destination port")?;
            let addresses: Vec<SocketAddr> = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::lookup_host((host, port)),
            )
            .await??
            .collect();
            ensure!(
                !addresses.is_empty()
                    && addresses.iter().all(|address| public_address(address.ip())),
                "destination must resolve to public IP addresses"
            );
            Ok(builder.dns_resolver(Arc::new(PinnedDns {
                host: host.into(),
                addresses,
            })))
        }
        Host::Ipv4(address) => {
            ensure!(
                public_address(address.into()),
                "destination must use a public IP address"
            );
            Ok(builder)
        }
        Host::Ipv6(address) => {
            ensure!(
                public_address(address.into()),
                "destination must use a public IP address"
            );
            Ok(builder)
        }
    }
}

struct PinnedDns {
    host: String,
    addresses: Vec<SocketAddr>,
}

impl reqwest::dns::Resolve for PinnedDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let addresses = name
            .as_str()
            .trim_end_matches('.')
            .eq_ignore_ascii_case(self.host.trim_end_matches('.'))
            .then(|| self.addresses.clone());
        Box::pin(async move {
            let addresses = addresses.context("unrecognized destination")?;
            Ok(Box::new(addresses.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn public_address(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => !matches!(
            address.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
        ),
        IpAddr::V6(address) => {
            let [first, second, ..] = address.segments();
            matches!(first, 0x2000..=0x3fff)
                && !matches!(
                    (first, second),
                    (0x2001, 0..=0x1ff | 0x0db8) | (0x2002 | 0x3fff, _)
                )
        }
    }
}
