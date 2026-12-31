//! SSRF IP-range and redirect-budget rules in the `leanrust-core-1` fragment.
//!
//! `is_public_ipv4_private`, `is_public_ipv4_special`, `is_public_ipv6_head`,
//! and `allow_redirect` certify that private, loopback, link-local/cloud-metadata,
//! CGNAT, multicast, broadcast, documentation, and out-of-range addresses are
//! never classified as public, and redirect chains never exceed five hops.

use leanrust::{ensures, input, noninterference, trusted, unhackable};
use std::net::{Ipv4Addr, Ipv6Addr};

/// `1` iff IPv4 leading octets `(a, b)` are in range and outside zero-network,
/// loopback, RFC1918 private, CGNAT, link-local/cloud-metadata, and multicast/reserved.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(a) > 255 || old(b) > 255 -> result == 0")]
#[ensures("old(a) == 0 || old(a) == 10 || old(a) == 127 || old(a) >= 224 -> result == 0")]
#[ensures("old(a) == 100 && old(b) >= 64 && old(b) <= 127 -> result == 0")]
#[ensures("old(a) == 169 && old(b) == 254 -> result == 0")]
#[ensures("old(a) == 172 && old(b) >= 16 && old(b) <= 31 -> result == 0")]
#[ensures("old(a) == 192 && old(b) == 168 -> result == 0")]
#[input(a, trusted)]
#[input(b, trusted)]
pub(crate) fn is_public_ipv4_private(a: u64, b: u64) -> u64 {
    if a > 255 || b > 255 || a == 0 || a == 10 || a == 127 || a >= 224 {
        return 0;
    }
    if a == 100 && b >= 64 && b <= 127 {
        return 0;
    }
    if a == 169 && b == 254 {
        return 0;
    }
    if a == 172 && b >= 16 && b <= 31 {
        return 0;
    }
    if a == 192 && b == 168 {
        return 0;
    }
    1
}

/// `1` iff IPv4 octets `(a, b, c)` are in range and outside protocol,
/// documentation, 6to4 relay, and benchmarking special-purpose ranges.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(a) > 255 || old(b) > 255 || old(c) > 255 -> result == 0")]
#[ensures("old(a) == 192 && old(b) == 0 && (old(c) == 0 || old(c) == 2) -> result == 0")]
#[ensures("old(a) == 192 && old(b) == 88 && old(c) == 99 -> result == 0")]
#[ensures("old(a) == 198 && (old(b) == 18 || old(b) == 19) -> result == 0")]
#[ensures("old(a) == 198 && old(b) == 51 && old(c) == 100 -> result == 0")]
#[ensures("old(a) == 203 && old(b) == 0 && old(c) == 113 -> result == 0")]
#[input(a, trusted)]
#[input(b, trusted)]
#[input(c, trusted)]
pub(crate) fn is_public_ipv4_special(a: u64, b: u64, c: u64) -> u64 {
    if a > 255 || b > 255 || c > 255 {
        return 0;
    }
    if a == 192 && b == 0 && (c == 0 || c == 2) {
        return 0;
    }
    if a == 192 && b == 88 && c == 99 {
        return 0;
    }
    if a == 198 && (b == 18 || b == 19) {
        return 0;
    }
    if a == 198 && b == 51 && c == 100 {
        return 0;
    }
    if a == 203 && b == 0 && c == 113 {
        return 0;
    }
    1
}

/// `1` only when IPv6 leading 16-bit segments `(seg0, seg1)` are public global
/// unicast (`2000::/3`, excluding protocol/documentation/6to4 ranges).
/// Embedded IPv4-mapped and NAT64 prefixes are checked separately by `public_v6`.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(seg0) > 65535 || old(seg1) > 65535 -> result == 0")]
#[ensures("old(seg0) < 8192 || old(seg0) > 16383 -> result == 0")]
#[ensures("old(seg0) == 8194 -> result == 0")]
#[ensures("old(seg0) == 8193 && old(seg1) == 3512 -> result == 0")]
#[input(seg0, trusted)]
#[input(seg1, trusted)]
pub(crate) fn is_public_ipv6_head(seg0: u64, seg1: u64) -> u64 {
    if seg0 > 65535 || seg1 > 65535 || seg0 < 8192 || seg0 > 16383 {
        return 0;
    }
    // 2001:0000::/23 (0x2001 = 8193, seg1 < 0x0200 = 512)
    if seg0 == 8193 && seg1 < 512 {
        return 0;
    }
    // 2001:0db8::/32 documentation (0x0db8 = 3512)
    if seg0 == 8193 && seg1 == 3512 {
        return 0;
    }
    // 2002::/16 6to4 (0x2002 = 8194)
    if seg0 == 8194 {
        return 0;
    }
    // 3fff::/20 documentation (0x3fff = 16383, seg1 < 0x1000 = 4096)
    if seg0 == 16383 && seg1 < 4096 {
        return 0;
    }
    1
}

/// `1` only when `max_redirects <= 5` and `redirects < max_redirects`.
#[unhackable]
#[noninterference]
#[trusted]
#[ensures("old(max_redirects) > 5 -> result == 0")]
#[ensures("old(redirects) >= old(max_redirects) -> result == 0")]
#[ensures("old(redirects) >= 5 -> result == 0")]
#[ensures("old(max_redirects) <= 5 && old(redirects) < old(max_redirects) -> result == 1")]
#[input(redirects, trusted)]
#[input(max_redirects, trusted)]
pub(crate) fn allow_redirect(redirects: u64, max_redirects: u64) -> u64 {
    if max_redirects > 5 {
        return 0;
    }
    if redirects >= max_redirects {
        return 0;
    }
    1
}

pub(crate) fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    let (a, b, c) = (u64::from(a), u64::from(b), u64::from(c));
    is_public_ipv4_private(a, b) == 1 && is_public_ipv4_special(a, b, c) == 1
}

pub(crate) fn public_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return public_v4(v4);
    }
    let s = ip.segments();
    // NAT64 (64:ff9b::/96) reaches the embedded IPv4 address.
    if s[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return public_v4(Ipv4Addr::from((u32::from(s[6]) << 16) | u32::from(s[7])));
    }
    is_public_ipv6_head(u64::from(s[0]), u64::from(s[1])) == 1
}

pub(crate) fn can_redirect(redirects: usize, max_redirects: usize) -> bool {
    allow_redirect(redirects as u64, max_redirects as u64) == 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_loopback_metadata_and_reserved_v4_fail_closed() {
        for blocked in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.254",
            "192.0.0.1",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
        ] {
            let ip: Ipv4Addr = blocked.parse().unwrap();
            assert!(!public_v4(ip), "{blocked}");
        }
        for allowed in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "172.32.0.1",
            "100.128.0.1",
        ] {
            let ip: Ipv4Addr = allowed.parse().unwrap();
            assert!(public_v4(ip), "{allowed}");
        }
        assert_eq!(is_public_ipv4_private(256, 0), 0);
        assert_eq!(is_public_ipv4_special(256, 0, 0), 0);
    }

    #[test]
    fn v6_and_redirect_bounds_match_ssrf_policy() {
        for blocked in [
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::169.254.169.254",
            "fc00::1",
            "fe80::1",
            "ff02::1",
            "2001:db8::1",
            "2002:7f00:1::1",
            "3fff::1",
        ] {
            let ip: Ipv6Addr = blocked.parse().unwrap();
            assert!(!public_v6(ip), "{blocked}");
        }
        let public: Ipv6Addr = "2606:2800:220:1:248:1893:25c8:1946".parse().unwrap();
        assert!(public_v6(public));

        assert!(can_redirect(0, 5));
        assert!(can_redirect(4, 5));
        assert!(!can_redirect(5, 5));
        assert!(!can_redirect(0, 6));
    }
}
