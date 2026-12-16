//! Mesh-only bind guard.
//!
//! The server must listen only on a tpt-mesh address (spec section 2C).
//! The mesh uses the RFC 6598 shared range 100.64.0.0/10, for example 100.64.0.1.

use std::net::{IpAddr, SocketAddr};

#[derive(Debug, PartialEq, Eq)]
pub enum BindError {
    NotMeshAddress(IpAddr),
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BindError::NotMeshAddress(ip) => {
                write!(f, "refusing to bind to {ip}: not a tpt-mesh address (100.64.0.0/10)")
            }
        }
    }
}

/// True when the address is inside 100.64.0.0/10.
pub fn is_mesh_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (o[1] & 0xC0) == 64
        }
        IpAddr::V6(_) => false,
    }
}

/// Returns the address when it is a mesh address, otherwise refuses it.
pub fn check_bind_addr(addr: SocketAddr) -> Result<SocketAddr, BindError> {
    if is_mesh_ip(addr.ip()) {
        Ok(addr)
    } else {
        Err(BindError::NotMeshAddress(addr.ip()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sa(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn bind_rejects_public_addresses() {
        // Refused: wildcard, public, private LAN, loopback, and mesh-adjacent ranges.
        for refused in [
            "0.0.0.0:8080",
            "8.8.8.8:8080",
            "203.0.113.5:8080",
            "192.168.1.10:8080",
            "127.0.0.1:8080",
            "100.63.255.255:8080",
            "100.128.0.1:8080",
            "[::]:8080",
        ] {
            assert!(
                matches!(check_bind_addr(sa(refused)), Err(BindError::NotMeshAddress(_))),
                "expected {refused} to be refused"
            );
        }

        // Accepted: the configured mesh IP and the edges of the range.
        for accepted in ["100.64.0.1:8080", "100.64.0.0:8080", "100.127.255.255:8080"] {
            assert_eq!(check_bind_addr(sa(accepted)), Ok(sa(accepted)), "expected {accepted} accepted");
        }
    }
}
