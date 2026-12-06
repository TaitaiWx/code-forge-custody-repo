use percent_encoding::percent_decode_str;
use std::{borrow::Cow, collections::HashSet, fmt};
use url::{Host, Origin, Url};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DestinationError {
    InvalidUrl,
    NotAllowed,
}

impl fmt::Display for DestinationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidUrl => {
                "use an HTTP or HTTPS repository URL without embedded credentials, a query, or a fragment"
            }
            Self::NotAllowed => "the destination origin is not allowed by the Forge operator",
        })
    }
}

impl std::error::Error for DestinationError {}

#[derive(Clone, Debug, Default)]
pub(crate) struct Policy {
    origins: HashSet<Origin>,
}

impl Policy {
    pub(crate) fn new(origins: &[String]) -> anyhow::Result<Self> {
        let mut policy = Self::default();
        for (index, raw) in origins.iter().enumerate() {
            let raw = raw.trim();
            if raw.is_empty() {
                continue;
            }
            let origin = match parse_http_url(raw) {
                Ok((url, path)) if path.is_empty() => url.origin(),
                _ => anyhow::bail!(
                    "push mirror origin {} must contain only its HTTP or HTTPS scheme, host, and optional port",
                    index + 1
                ),
            };
            policy.origins.insert(origin);
        }
        Ok(policy)
    }

    pub(crate) fn available(&self) -> bool {
        !self.origins.is_empty()
    }

    pub(crate) fn destination(&self, raw: &str) -> Result<Url, DestinationError> {
        let (url, path) = parse_http_url(raw)?;
        if path.trim_matches('/').is_empty() {
            return Err(DestinationError::InvalidUrl);
        }
        if !self.origins.contains(&url.origin()) {
            return Err(DestinationError::NotAllowed);
        }
        Ok(url)
    }
}

fn parse_http_url(raw: &str) -> Result<(Url, Cow<'_, str>), DestinationError> {
    use DestinationError::InvalidUrl;

    if raw.len() > 2048
        || raw.contains(['?', '#'])
        || raw.chars().any(|character| {
            character.is_control() || character.is_whitespace() || character == '\\'
        })
    {
        return Err(InvalidUrl);
    }

    let (scheme, authority_and_path) = raw.split_once("://").ok_or(InvalidUrl)?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(InvalidUrl);
    }
    let (authority, raw_path) = authority_and_path
        .split_once('/')
        .unwrap_or((authority_and_path, ""));
    if authority.is_empty() || authority.contains(['@', '%']) {
        return Err(InvalidUrl);
    }

    // Validate the original path before Url::parse removes dot segments.
    for (index, _) in raw_path.match_indices('%') {
        if !raw_path
            .as_bytes()
            .get(index + 1..index + 3)
            .is_some_and(|escape| escape.iter().all(u8::is_ascii_hexdigit))
        {
            return Err(InvalidUrl);
        }
    }
    let path = percent_decode_str(raw_path).decode_utf8_lossy();
    if path
        .chars()
        .any(|character| character.is_control() || character == '\\')
        || path.split('/').any(|segment| matches!(segment, "." | ".."))
    {
        return Err(InvalidUrl);
    }

    let url = Url::parse(raw).map_err(|_| InvalidUrl)?;
    // WHATWG accepts numeric aliases such as 127.1 as 127.0.0.1. Require
    // the literal spelling to keep authorization specific to the configured host.
    if let Host::Ipv4(address) = url.host().ok_or(InvalidUrl)? {
        let raw_host = authority
            .split_once(':')
            .map_or(authority, |(host, _)| host);
        if raw_host != address.to_string() {
            return Err(InvalidUrl);
        }
    }
    Ok((url, path))
}

#[cfg(test)]
mod tests {
    use super::{DestinationError, Policy};

    #[test]
    fn authorizes_the_configured_scheme_host_and_effective_port() {
        let policy = Policy::new(&[
            " http://LOCALHOST:8080/ ".into(),
            "https://backup.test".into(),
        ])
        .unwrap();
        assert!(policy.available());
        assert_eq!(
            policy
                .destination("https://BACKUP.test:443/space%20repo.git")
                .unwrap()
                .as_str(),
            "https://backup.test/space%20repo.git"
        );
        assert!(policy.destination("http://localhost:8080/repo.git").is_ok());
        for url in [
            "http://backup.test/repo.git",
            "https://backup.test:444/repo.git",
            "https://backup.test.other/repo.git",
        ] {
            assert_eq!(policy.destination(url), Err(DestinationError::NotAllowed));
        }
    }

    #[test]
    fn validates_the_original_authority_and_path() {
        let policy = Policy::new(&["https://127.0.0.1".into()]).unwrap();
        for url in [
            "https://127.1/repo.git",
            "https:///127.0.0.1/repo.git",
            "https:/127.0.0.1/%2e%2e/path://ignored/repo.git",
            "https://@127.0.0.1/repo.git",
            "https://127.0.0.1/repo.git?",
            "https://127.0.0.1/repo.git#",
            "https://127.0.0.1/%2f/",
            "https://127.0.0.1/a/../repo.git",
            "https://127.0.0.1/a/%2e%2e/repo.git",
            "https://127.0.0.1/a%2f..%2frepo.git",
            "https://127.0.0.1/a%5crepo.git",
            "https://127.0.0.1/a%00repo.git",
            "https://127.0.0.1/a%zzrepo.git",
        ] {
            assert_eq!(
                policy.destination(url),
                Err(DestinationError::InvalidUrl),
                "{url}"
            );
        }
    }
}
