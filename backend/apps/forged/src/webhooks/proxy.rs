use std::env;

use reqwest::{NoProxy, Proxy};
use url::Host;

pub(super) fn from_environment() -> Proxy {
    let http = read_env("HTTP_PROXY", "http_proxy");
    let https = read_env("HTTPS_PROXY", "https_proxy");
    let exclusions = read_env("NO_PROXY", "no_proxy")
        .as_deref()
        .and_then(NoProxy::from_string);

    Proxy::custom(move |destination| {
        // Match the Go transport's local bypass. Reusing a host's ambient
        // ALL_PROXY here could forward a local webhook's private payload.
        let local = match destination.host() {
            Some(Host::Domain(name)) => name == "localhost",
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => {
                ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
            }
            None => false,
        };
        if local {
            return None;
        }
        match destination.scheme() {
            "http" => http.clone(),
            "https" => https.clone(),
            _ => None,
        }
    })
    .no_proxy(exclusions)
}

fn read_env(upper: &str, lower: &str) -> Option<String> {
    [upper, lower]
        .into_iter()
        .filter_map(|name| env::var(name).ok())
        .find(|value| !value.is_empty())
}
