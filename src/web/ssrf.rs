//! SSRF host vetting, IP-range filtering, and DNS-pinned fetching.
use super::*;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

/// The vetted addresses for one hop. IP-literal hosts need no lookup.
pub(super) struct Pinned {
    pub(super) host: Option<String>,
    pub(super) addrs: Vec<SocketAddr>,
}

/// Fetch clients may resolve only the host Pitty vetted, through the pinned
/// override. Any other name fails here instead of reaching the system resolver.
pub(super) struct NoLookups;

impl reqwest::dns::Resolve for NoLookups {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let error = format!("{} was not vetted for this request", name.as_str());
        Box::pin(std::future::ready(Err::<reqwest::dns::Addrs, _>(
            error.into(),
        )))
    }
}

/// Check one hop's host before any connection: local names are refused, and a
/// name must resolve only to public addresses, which are then pinned.
pub(super) async fn vet(url: &Url, allow_loopback: bool) -> Result<Pinned, String> {
    let host = host_of(url).to_string();
    let port = url
        .port_or_known_default()
        .ok_or_else(|| format!("{host} has no port."))?;
    let name = match target(url)? {
        Target::Ip(ip) if permitted(ip, allow_loopback) => {
            return Ok(Pinned {
                host: None,
                addrs: Vec::new(),
            });
        }
        Target::Ip(_) => {
            return Err(refused(
                &host,
                "this address is private, local, or reserved",
            ));
        }
        Target::Name(name) => name,
    };
    if local_name(&name) {
        return Err(refused(&host, "this is a local network name"));
    }
    let lookup = name.clone();
    let addrs = tokio::task::spawn_blocking(move || {
        (lookup.as_str(), port)
            .to_socket_addrs()
            .map(|addrs| addrs.collect::<Vec<_>>())
    })
    .await
    .map_err(|_| format!("Could not look up {host}."))?
    .map_err(|error| format!("Could not look up {host}: {error}."))?;
    check_addresses(&host, &addrs, allow_loopback)?;
    Ok(Pinned {
        host: Some(name),
        addrs,
    })
}

/// Every address must pass, so a name that also points inside cannot slip by.
pub(super) fn check_addresses(
    host: &str,
    addrs: &[SocketAddr],
    allow_loopback: bool,
) -> Result<(), String> {
    if addrs.is_empty() {
        return Err(format!("{host} has no addresses."));
    }
    match addrs
        .iter()
        .find(|addr| !permitted(addr.ip(), allow_loopback))
    {
        Some(addr) => Err(refused(
            host,
            &format!(
                "it resolves to {}, which is private, local, or reserved",
                addr.ip()
            ),
        )),
        None => Ok(()),
    }
}

pub(super) fn refused(host: &str, reason: &str) -> String {
    format!("Refused {host}: Pitty only fetches public internet addresses, and {reason}.")
}

pub(super) enum Target {
    Ip(IpAddr),
    Name(String),
}

/// The parsed host. The URL parser already normalizes forms like `127.1` and
/// `0x7f.0.0.1` into IPv4 addresses, so a remaining name is a real DNS name.
pub(super) fn target(url: &Url) -> Result<Target, String> {
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .ok_or("The web address has no host.")?;
    if let Some(inner) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return inner
            .parse::<Ipv6Addr>()
            .map(|ip| Target::Ip(IpAddr::V6(ip)))
            .map_err(|_| format!("{host} is not a valid IPv6 address."));
    }
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        return Ok(Target::Ip(IpAddr::V4(ip)));
    }
    Ok(Target::Name(host.to_ascii_lowercase()))
}

/// Names that mean this machine or its own network. They are refused before
/// any lookup, whatever a resolver would answer for them.
pub(super) fn local_name(name: &str) -> bool {
    let name = name.trim_end_matches('.');
    !name.contains('.')
        || [
            "localhost",
            "local",
            "internal",
            "home.arpa",
            "lan",
            "home",
            "corp",
        ]
        .iter()
        .any(|suffix| {
            name.strip_suffix(suffix)
                .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
}

pub(super) fn permitted(ip: IpAddr, allow_loopback: bool) -> bool {
    is_public(ip) || (allow_loopback && ip.is_loopback())
}

/// True only for public internet addresses. Addresses for this machine, its
/// networks, cloud metadata, and special-purpose ranges are refused, including
/// IPv6 forms that embed such an IPv4 address.
pub(super) fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => public_v6(ip),
    }
}

pub(super) fn public_v4(ip: Ipv4Addr) -> bool {
    crate::web_cert::public_v4(ip)
}

pub(super) fn public_v6(ip: Ipv6Addr) -> bool {
    crate::web_cert::public_v6(ip)
}

/// One request to the pinned address: no proxy (it would resolve the name
/// itself), no automatic redirects, and no resolver beyond the vetted override.
pub(super) async fn send_pinned(
    url: &Url,
    pinned: &Pinned,
    timeout: Duration,
) -> Result<reqwest::Response, String> {
    let mut builder = client_builder(timeout)
        .no_proxy()
        .dns_resolver(Arc::new(NoLookups));
    if let Some(host) = &pinned.host {
        builder = builder.resolve_to_addrs(host, &pinned.addrs);
    }
    let client = builder
        .build()
        .map_err(|error| format!("Cannot start the web client: {}.", describe(error)))?;
    client
        .get(url.clone())
        .header(ACCEPT, PAGE_ACCEPT)
        .send()
        .await
        .map_err(|error| format!("Could not fetch {}: {}.", host_of(url), describe(error)))
}

/// A redirect may be relative; the result goes through `check_url` again
/// before the next hop is vetted.
pub(super) fn redirect_target(
    current: &Url,
    location: Option<&HeaderValue>,
) -> Result<Url, String> {
    let host = host_of(current);
    let location = location.ok_or_else(|| format!("{host} redirected without saying where."))?;
    let location = String::from_utf8_lossy(location.as_bytes());
    let next = current
        .join(location.trim())
        .map_err(|error| format!("{host} redirected to an invalid address ({error})."))?;
    check_url(next.as_str())
        .map_err(|error| format!("{host} redirected to an address Pitty will not fetch. {error}"))
}

pub(super) fn host_of(url: &Url) -> &str {
    url.host_str().unwrap_or("the server")
}
