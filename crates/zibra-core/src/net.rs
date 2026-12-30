//! Keeps links from websites away from the user's own network.
use std::net::IpAddr;

pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_disallowed_ip(IpAddr::V4(mapped));
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00
                || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

/// True for literal private addresses and local-only names.
pub fn is_private_url(url: &url::Url) -> bool {
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_end_matches('.').trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    host == "localhost"
        || [".localhost", ".local", ".internal"].iter().any(|s| host.ends_with(s))
        || host.parse::<IpAddr>().is_ok_and(is_disallowed_ip)
}

/// Also looks the name up, so a public domain pointing home is caught.
/// shortcut: the request resolves the name again, pin the address if DNS rebinding matters.
pub async fn reaches_private(raw_url: &str) -> bool {
    let Ok(url) = url::Url::parse(raw_url.trim()) else { return false };
    if is_private_url(&url) {
        return true;
    }
    let Some(host) = url.host_str() else { return false };
    tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443)))
        .await
        .is_ok_and(|mut addrs| addrs.any(|a| is_disallowed_ip(a.ip())))
}

/// Stops a public site from redirecting into the home network.
pub fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let from_private = attempt.previous().first().is_some_and(is_private_url);
        if attempt.previous().len() > 10 {
            attempt.error("too many redirects")
        } else if !from_private && is_private_url(attempt.url()) {
            attempt.error("redirect to a private address")
        } else {
            attempt.follow()
        }
    })
}
