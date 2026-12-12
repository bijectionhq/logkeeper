//! Member addresses (R128): trusted Cell traffic is IPv6 only.
//!
//! Every member VPC reuses one identical local IPv4 block, which exists only
//! for NAT/NAT64 and for IPv4-only AWS endpoints, so a member's IPv4 address
//! names nothing across members. It is never advertised and never admitted.
//! This module is the one rule every path applies: the keeper's listener and
//! accept loop, the transport's dialer, the hint codec and the keeper's
//! configuration.

use std::{
    fmt,
    net::{SocketAddr, SocketAddrV6},
};

/// Why an address is not a member address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MemberAddressError {
    /// An IPv4 address.
    Ipv4,
    /// An IPv4-mapped IPv6 address (`::ffff:a.b.c.d`): IPv4 on an IPv6
    /// socket.
    Ipv4Mapped,
    /// Not a literal `[v6]:port` socket address: a host name or malformed
    /// text.
    NotLiteral,
    /// Not an endpoint a peer can dial: the unspecified or a multicast
    /// address, port 0, or a zone (scope) id.
    NotEndpoint,
}

impl fmt::Display for MemberAddressError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ipv4 => "member networking is IPv6 only: an IPv4 address is refused",
            Self::Ipv4Mapped => {
                "member networking is IPv6 only: an IPv4-mapped IPv6 address is refused"
            }
            Self::NotLiteral => "a member endpoint is a literal [ipv6]:port",
            Self::NotEndpoint => {
                "a member endpoint names one unicast IPv6 address, a nonzero port and no zone id"
            }
        })
    }
}

impl std::error::Error for MemberAddressError {}

/// `address` as a member address: IPv6, never IPv4 or IPv4-mapped IPv6.
/// Listeners, accepted peers and dialed addresses all pass through it.
pub fn member_address(address: SocketAddr) -> Result<SocketAddrV6, MemberAddressError> {
    match address {
        SocketAddr::V4(_) => Err(MemberAddressError::Ipv4),
        SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some() => {
            Err(MemberAddressError::Ipv4Mapped)
        }
        SocketAddr::V6(v6) => Ok(v6),
    }
}

/// An advertised member endpoint: the literal `[v6]:port` `text`, a
/// [`member_address`] a peer can dial (unicast, nonzero port, no zone id).
/// The canonical text of the endpoint is its `to_string()`.
pub fn member_endpoint(text: &str) -> Result<SocketAddrV6, MemberAddressError> {
    let parsed: SocketAddr = text
        .parse()
        .map_err(|_| MemberAddressError::NotLiteral)?;
    let v6 = member_address(parsed)?;
    if v6.ip().is_unspecified() || v6.ip().is_multicast() || v6.port() == 0 || v6.scope_id() != 0
    {
        return Err(MemberAddressError::NotEndpoint);
    }
    Ok(v6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ipv6_is_a_member_address() {
        let at = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert_eq!(member_address(at("10.0.1.17:5448")), Err(MemberAddressError::Ipv4));
        assert_eq!(member_address(at("0.0.0.0:5448")), Err(MemberAddressError::Ipv4));
        assert_eq!(
            member_address(at("[::ffff:10.0.1.17]:5448")),
            Err(MemberAddressError::Ipv4Mapped)
        );
        assert_eq!(
            member_address(at("[fd00::17]:5448")).unwrap().to_string(),
            "[fd00::17]:5448"
        );
        assert!(member_address(at("[::]:5448")).is_ok());
        assert!(member_address(at("[::1]:0")).is_ok());
    }

    #[test]
    fn an_endpoint_is_a_dialable_ipv6_literal() {
        assert!(member_endpoint("[fd00::17]:5448").is_ok());
        assert!(member_endpoint("[::1]:1").is_ok());
        for (text, refusal) in [
            ("10.0.1.17:5448", MemberAddressError::Ipv4),
            ("[::ffff:10.0.1.17]:5448", MemberAddressError::Ipv4Mapped),
            ("keeper-a:5448", MemberAddressError::NotLiteral),
            ("fd00::17", MemberAddressError::NotLiteral),
            ("", MemberAddressError::NotLiteral),
            ("[::]:5448", MemberAddressError::NotEndpoint),
            ("[ff02::1]:5448", MemberAddressError::NotEndpoint),
            ("[fd00::17]:0", MemberAddressError::NotEndpoint),
        ] {
            assert_eq!(member_endpoint(text), Err(refusal), "{text}");
        }
    }
}
