use axum::http::{HeaderMap, Uri, header, uri::Authority};
use forged_store::ReadableRepository;
use url::Url;

pub(crate) fn mail_base(config: &crate::Config) -> Url {
    if let Some(base) = http_url(&config.public_url) {
        return base;
    }
    let port = config
        .http_bind_addr()
        .ok()
        .and_then(|address| address.rsplit_once(':')?.1.parse::<u16>().ok())
        .filter(|&port| port != 0)
        .unwrap_or(8080);
    let mut base = Url::parse("http://localhost/").expect("valid local mail link origin");
    base.set_port(Some(port)).expect("HTTP URL accepts a port");
    base
}

pub(super) fn public_base(configured: &str, uri: &Uri, headers: &HeaderMap) -> Option<Url> {
    http_url(configured).or_else(|| request_base(uri, headers))
}

pub(super) fn http_url(value: &str) -> Option<Url> {
    let mut url = Url::parse(value.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    url.set_query(None);
    url.set_fragment(None);
    Some(url)
}

pub(super) fn request_base(uri: &Uri, headers: &HeaderMap) -> Option<Url> {
    // A server may be reached through an untrusted forwarding hop. A
    // configured public URL supplies the canonical origin behind TLS proxies.
    let scheme = uri.scheme_str().unwrap_or("http");
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = match hosts.next() {
        Some(value) => Some(value.to_str().ok()?.parse::<Authority>().ok()?),
        None => None,
    };
    if hosts.next().is_some() {
        return None;
    }
    let authority = uri.authority().or(host.as_ref())?;
    let url = http_url(&format!("{scheme}://{authority}"))?;
    if let Some(host) = host {
        let host_url = http_url(&format!("{scheme}://{host}"))?;
        if url.origin() != host_url.origin() {
            return None;
        }
    }
    Some(url)
}

pub(super) fn repository_url(mut base: Url, repo: &ReadableRepository) -> Url {
    let path = base.path().trim_end_matches('/').to_owned();
    base.set_path(&path);
    let ssh = base.scheme() == "ssh";
    let mut segments = base
        .path_segments_mut()
        .expect("validated HTTP or SSH URL has hierarchical path");
    segments.pop_if_empty();
    if ssh {
        segments.extend(repo.namespace.split('/'));
    } else {
        segments.push(&repo.namespace);
    }
    segments.push(&format!("{}.git", repo.name));
    drop(segments);
    base
}

pub(super) fn ssh_base(configured_host: &str, ssh_port: &str, http_base: &Url) -> Option<Url> {
    let authority = if configured_host.trim().is_empty() {
        format!("{}:{ssh_port}", http_base.host_str()?)
    } else {
        configured_host.trim().to_owned()
    };
    let authority: Authority = authority.parse().ok()?;
    Url::parse(&format!("ssh://git@{authority}/")).ok()
}
