use std::{fmt, net::IpAddr, sync::LazyLock};

use anyhow::{Context, Result, bail, ensure};
use regex::Regex;

const MAX_SERVICE_PORTS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i32)]
pub enum ServiceLevel {
    Basic = 0,
    Health = 1,
    HealthStartInterval = 2,
    HostPorts = 3,
}

#[derive(Debug, Default)]
pub(crate) struct ServiceArguments {
    health: Vec<String>,
    ports: Vec<PublishedPort>,
}

impl ServiceArguments {
    pub(crate) fn level(&self) -> ServiceLevel {
        if !self.ports.is_empty() {
            ServiceLevel::HostPorts
        } else if self
            .health
            .iter()
            .any(|arg| arg.starts_with("--health-start-interval="))
        {
            ServiceLevel::HealthStartInterval
        } else if !self.health.is_empty() {
            ServiceLevel::Health
        } else {
            ServiceLevel::Basic
        }
    }

    pub(crate) fn docker_args(&self, allowed_bind: Option<IpAddr>) -> Result<Vec<String>> {
        let mut args = self.health.clone();
        if self.ports.is_empty() {
            return Ok(args);
        }
        let allowed_bind = allowed_bind
            .map(|ip| ip.to_canonical())
            .filter(|ip| !ip.is_unspecified())
            .context("service port publishing requires an administrator-configured bind IP")?;
        let bind = match allowed_bind {
            IpAddr::V4(ip) => ip.to_string(),
            IpAddr::V6(ip) => format!("[{ip}]"),
        };
        for port in &self.ports {
            ensure!(
                port.requested_bind.is_none_or(|ip| ip == allowed_bind),
                "service port bind IP must match the runner's configured IP ({allowed_bind})"
            );
            let host = port.host.map_or_else(String::new, |host| host.to_string());
            args.push(format!(
                "--publish={bind}:{host}:{}/{}",
                port.container, port.protocol
            ));
        }
        Ok(args)
    }
}

pub(crate) fn parse_service_options(
    options: &str,
    ports: &[Option<String>],
) -> Result<ServiceArguments> {
    let mut arguments = ServiceArguments {
        health: parse_health_options(options)?,
        ports: Vec::new(),
    };
    let mut mapped_ports = 0;
    for (index, port) in ports.iter().enumerate() {
        // The Go workflow decoder skips nulls in a list of strings.
        let Some(port) = port else {
            continue;
        };
        let port = PublishedPort::parse(port)
            .with_context(|| format!("invalid service port mapping at position {}", index + 1))?;
        mapped_ports += port.width();
        ensure!(
            mapped_ports <= MAX_SERVICE_PORTS,
            "service port mappings exceed the limit of {MAX_SERVICE_PORTS} ports"
        );
        arguments.ports.push(port);
    }
    Ok(arguments)
}

static HEALTH_DURATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A[+-]?(?:0|(?:(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:ns|us|µs|μs|ms|s|m|h))+)\z")
        .expect("valid Docker duration syntax")
});

fn parse_health_options(options: &str) -> Result<Vec<String>> {
    ensure!(
        !options.contains('\0'),
        "service options cannot contain a NUL character"
    );
    let mut words = shlex::split(options)
        .context("invalid quoting in service options")?
        .into_iter();
    let mut args = Vec::new();
    while let Some(word) = words.next() {
        let (flag, inline_value) = word
            .split_once('=')
            .map_or((word.as_str(), None), |(flag, value)| (flag, Some(value)));
        if flag == "--no-healthcheck" {
            let value = match inline_value.unwrap_or("true") {
                "true" | "True" | "TRUE" | "t" | "T" | "1" => true,
                "false" | "False" | "FALSE" | "f" | "F" | "0" => false,
                _ => bail!("service option --no-healthcheck requires a boolean value"),
            };
            args.push(format!("--no-healthcheck={value}"));
            continue;
        }
        let validate: fn(&str) -> bool = match flag {
            "--health-cmd" => |_| true,
            "--health-interval"
            | "--health-timeout"
            | "--health-start-period"
            | "--health-start-interval" => |value| HEALTH_DURATION.is_match(value),
            "--health-retries" => |value| value.parse::<i64>().is_ok_and(|retries| retries >= 0),
            _ if flag.starts_with('-') => bail!("unsupported service option {flag:?}"),
            _ => bail!("service options require Docker health-check flags"),
        };
        let value = match inline_value {
            Some(value) => value.to_owned(),
            None => words
                .next()
                .filter(|value| !value.starts_with('-'))
                .with_context(|| format!("service option {flag} requires a value"))?,
        };
        ensure!(validate(&value), "invalid value for service option {flag}");
        // Docker passes the health command to the container's shell. Keep its
        // complete value in one CLI argument so it cannot become a host flag.
        args.push(format!("{flag}={value}"));
    }
    Ok(args)
}

#[derive(Debug)]
struct PublishedPort {
    requested_bind: Option<IpAddr>,
    host: Option<PortRange>,
    container: PortRange,
    protocol: &'static str,
}

impl PublishedPort {
    fn parse(value: &str) -> Result<Self> {
        let (socket, protocol) = value
            .trim()
            .split_once('/')
            .unwrap_or((value.trim(), "tcp"));
        let protocol = match protocol.to_ascii_lowercase().as_str() {
            "tcp" => "tcp",
            "udp" => "udp",
            "sctp" => "sctp",
            _ => bail!("service port protocol must be tcp, udp, or sctp"),
        };
        let (binding, container) = socket.rsplit_once(':').unwrap_or(("", socket));
        let (requested_bind, host) = match binding.rsplit_once(':') {
            None => (None, binding),
            Some(("", host)) => (None, host),
            Some((ip, host)) => (Some(parse_bind_ip(ip)?), host),
        };
        let container = PortRange::parse(container).context("invalid container port")?;
        ensure!(container.start != 0, "container ports must be nonzero");
        let host = if host.is_empty() {
            None
        } else {
            let range = PortRange::parse(host).context("invalid host port")?;
            ensure!(
                range.start != 0 || range.end == 0,
                "host port ranges must be nonzero"
            );
            (range.start != 0).then_some(range)
        };
        if let Some(host) = host {
            // A single container port may request any free port in a host
            // range. An explicit host range paired with a container range
            // must contain the same number of ports.
            ensure!(
                container.width() == 1 || host.width() == container.width(),
                "host and container ranges must contain the same number of ports"
            );
        }
        Ok(Self {
            requested_bind,
            host,
            container,
            protocol,
        })
    }

    fn width(&self) -> usize {
        self.container
            .width()
            .max(self.host.map_or(1, PortRange::width))
    }
}

fn parse_bind_ip(text: &str) -> Result<IpAddr> {
    let ip = if let Some(ip) = text.strip_prefix('[').and_then(|ip| ip.strip_suffix(']')) {
        ip.parse::<IpAddr>()
    } else {
        text.parse::<std::net::Ipv4Addr>().map(IpAddr::V4)
    };
    Ok(ip
        .context("service port binding requires an IP address with brackets around IPv6")?
        .to_canonical())
}

#[derive(Clone, Copy, Debug)]
struct PortRange {
    start: u16,
    end: u16,
}

impl PortRange {
    fn parse(text: &str) -> Result<Self> {
        let port = |value: &str| {
            ensure!(
                !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()),
                "expected a numeric port"
            );
            value
                .parse::<u16>()
                .context("port must be between 0 and 65535")
        };
        let (first, last) = text.split_once('-').unwrap_or((text, text));
        let start = port(first)?;
        let end = port(last)?;
        ensure!(start <= end, "port ranges must be in ascending order");
        Ok(Self { start, end })
    }

    fn width(self) -> usize {
        usize::from(self.end - self.start) + 1
    }
}

impl fmt::Display for PortRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.start == self.end {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}-{}", self.start, self.end)
        }
    }
}
