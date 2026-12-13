//! Wi-Fi addresses and the saved `<udid>.addr`.

use std::fmt;
use std::net::{IpAddr, SocketAddr, SocketAddrV6};

use crate::paths;

/// An iPhone's address on the LAN: a unicast IP and, for IPv6, an interface
/// scope (0 = none).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiAddr {
    pub ip: IpAddr,
    pub scope: u32,
}

pub const UNICAST: &str = "use a unicast iPhone address";
pub const V4_SCOPE: &str = "an IPv4 address cannot have an interface scope";
pub const LINK_LOCAL: &str = "a link-local IPv6 address needs a numeric interface, e.g. fe80::1%12";

/// An IP address for `connect`: IPv4, IPv6, or link-local IPv6 with a
/// numeric scope. Returned as given (trimmed).
pub fn parse_ip(s: &str) -> Result<String, String> {
    let s = s.trim();
    let (addr, scope) = match s.rsplit_once('%') {
        Some((a, sc)) => (a, Some(sc)),
        None => (s, None),
    };
    let ip: IpAddr = addr.parse().map_err(|_| format!("`{s}` is not an IP address"))?;
    if ip.is_unspecified() || ip.is_multicast() {
        return Err(UNICAST.into());
    }
    match ip {
        IpAddr::V4(_) if scope.is_some() => Err(V4_SCOPE.into()),
        IpAddr::V6(v6) => {
            let link_local = (v6.segments()[0] & 0xffc0) == 0xfe80;
            let numeric = scope.is_some_and(|sc| !sc.is_empty() && sc.parse::<u32>().is_ok());
            if (link_local || scope.is_some()) && !numeric {
                return Err(LINK_LOCAL.into());
            }
            Ok(s.to_string())
        }
        IpAddr::V4(_) => Ok(s.to_string()),
    }
}

fn link_local(ip: &IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80)
}

impl WifiAddr {
    /// Check the rules of an iPhone address.
    pub fn new(ip: IpAddr, scope: u32) -> Result<WifiAddr, String> {
        if ip.is_unspecified() || ip.is_multicast() {
            return Err(UNICAST.into());
        }
        if ip.is_ipv4() && scope != 0 {
            return Err(V4_SCOPE.into());
        }
        if link_local(&ip) && scope == 0 {
            return Err(LINK_LOCAL.into());
        }
        Ok(WifiAddr { ip, scope })
    }

    /// `192.0.2.1`, `2001:db8::1` or `fe80::1234%12`.
    pub fn parse(s: &str) -> Result<WifiAddr, String> {
        let s = s.trim();
        let (host, scope) = match s.split_once('%') {
            Some((h, sc)) => (h, Some(sc)),
            None => (s, None),
        };
        let ip: IpAddr = host.parse().map_err(|_| format!("not an IP address: {s}"))?;
        let scope = match scope {
            None => 0,
            Some(_) if ip.is_ipv4() => return Err(V4_SCOPE.into()),
            Some(sc) => match sc.parse::<u32>() {
                Ok(n) => n,
                Err(_) if link_local(&ip) || !sc.is_empty() => {
                    return Err(format!("the interface scope must be a number: {s}"));
                }
                Err(_) => 0,
            },
        };
        WifiAddr::new(ip, scope)
    }

    /// The socket address for a port, with the IPv6 scope.
    pub fn socket(&self, port: u16) -> SocketAddr {
        match self.ip {
            IpAddr::V4(_) => SocketAddr::new(self.ip, port),
            IpAddr::V6(v6) => SocketAddr::V6(SocketAddrV6::new(v6, port, 0, self.scope)),
        }
    }

    pub fn is_v4(&self) -> bool {
        self.ip.is_ipv4()
    }
}

impl fmt::Display for WifiAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.ip {
            IpAddr::V6(_) if self.scope != 0 => write!(f, "{}%{}", self.ip, self.scope),
            _ => write!(f, "{}", self.ip),
        }
    }
}

impl std::str::FromStr for WifiAddr {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        WifiAddr::parse(s)
    }
}

/// `<state dir>/<udid>.addr`.
pub fn saved_path(udid: &str) -> std::path::PathBuf {
    paths::state_file(udid, ".addr")
}

/// The saved address of a phone; none for an invalid UDID or a bad file.
pub fn load_saved(udid: &str) -> Option<WifiAddr> {
    if !paths::valid_udid(udid) {
        return None;
    }
    let text = std::fs::read_to_string(newest_in_any_case(udid)?).ok()?;
    WifiAddr::parse(text.trim()).ok()
}

/// The most recently saved file of any spelling of the UDID (on a
/// case-sensitive volume, one phone's daemon serves every spelling, and
/// `connect` may have saved under another).
fn newest_in_any_case(udid: &str) -> Option<std::path::PathBuf> {
    let want = format!("{udid}.addr");
    std::fs::read_dir(paths::state_dir())
        .ok()?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&want))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}

/// Save an address atomically (temp file `<udid>.addr.<uuid>.tmp`, rename).
pub fn save(udid: &str, addr: &WifiAddr) -> std::io::Result<()> {
    if !paths::valid_udid(udid) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid UDID"));
    }
    paths::ensure_state_dir()?;
    paths::write_atomic_named(&saved_path(udid), addr.to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_protocol_t4_wifi_addresses() {
        for (s, want) in [
            ("0.0.0.0", Some(UNICAST)),
            ("::", Some(UNICAST)),
            ("224.0.0.251", Some(UNICAST)),
            ("ff02::fb%12", Some(UNICAST)),
            ("fe80::1", Some(LINK_LOCAL)),
            ("fe80::1%0", Some(LINK_LOCAL)),
            ("192.0.2.1%12", Some(V4_SCOPE)),
            ("fe80::1%name", None),
            ("host.local", None),
        ] {
            let e = WifiAddr::parse(s).unwrap_err();
            if let Some(w) = want {
                assert_eq!(e, w, "{s}");
            }
        }
        for s in ["192.0.2.1", "2001:db8::1", "fe80::1234%12"] {
            assert_eq!(WifiAddr::parse(s).unwrap().to_string(), s);
        }
        assert_eq!(WifiAddr::parse("fe80::1234%12").unwrap().socket(62078).to_string(), "[fe80::1234%12]:62078");
    }
}
