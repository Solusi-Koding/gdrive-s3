use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Mutex,
};

use axum::http::HeaderMap;

use crate::util::now;

/// Fixed-window counters kept in memory; enough for throttling sign-ins on a single instance.
#[derive(Default)]
pub struct Limiter {
    hits: Mutex<HashMap<String, (i64, u32)>>,
}

impl Limiter {
    pub fn blocked(&self, key: &str, max: u32) -> bool {
        let hits = self.hits.lock().unwrap();
        hits.get(key)
            .is_some_and(|(until, n)| *until > now() && *n >= max)
    }

    pub fn hit(&self, key: &str, window_secs: i64) {
        let ts = now();
        let mut hits = self.hits.lock().unwrap();
        if hits.len() > 50_000 {
            hits.retain(|_, (until, _)| *until > ts);
        }
        let entry = hits.entry(key.to_string()).or_insert((ts + window_secs, 0));
        if entry.0 <= ts {
            *entry = (ts + window_secs, 0);
        }
        entry.1 += 1;
    }

    pub fn clear(&self, key: &str) {
        self.hits.lock().unwrap().remove(key);
    }
}

/// A network whose forwarded headers are believed, e.g. `172.16.0.0/12`.
#[derive(Clone, Copy, Debug)]
pub struct Cidr {
    net: IpAddr,
    bits: u32,
}

impl Cidr {
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.net, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                (u32::from(net) ^ u32::from(ip))
                    .checked_shr(32 - self.bits)
                    .unwrap_or(0)
                    == 0
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                (u128::from(net) ^ u128::from(ip))
                    .checked_shr(128 - self.bits)
                    .unwrap_or(0)
                    == 0
            }
            _ => false,
        }
    }
}

impl std::str::FromStr for Cidr {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> anyhow::Result<Self> {
        let (net, bits) = match s.split_once('/') {
            Some((net, bits)) => (net, Some(bits.parse::<u32>()?)),
            None => (s, None),
        };
        let net: IpAddr = net.parse()?;
        let max = if net.is_ipv4() { 32 } else { 128 };
        let bits = bits.unwrap_or(max);
        anyhow::ensure!(bits <= max, "prefix length is too long");
        Ok(Self { net, bits })
    }
}

/// The address to throttle on. Forwarded headers are only read when the peer is a trusted proxy
/// (loopback always is). X-Forwarded-For is walked from the right up to the first hop that isn't
/// a trusted proxy, because anything left of that is client-supplied.
pub fn client_ip(headers: &HeaderMap, peer: SocketAddr, trusted: &[Cidr]) -> String {
    let peer = peer.ip().to_canonical();
    let is_trusted = |ip: IpAddr| ip.is_loopback() || trusted.iter().any(|c| c.contains(ip));
    if !is_trusted(peer) {
        return peer.to_string();
    }
    let hops: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    let mut client = None;
    for hop in hops.iter().rev() {
        let Ok(ip) = hop.parse::<IpAddr>() else { break };
        client = Some(ip.to_canonical());
        if !is_trusted(ip.to_canonical()) {
            break;
        }
    }
    client
        .or_else(|| {
            let v = headers.get("x-real-ip")?.to_str().ok()?;
            v.trim().parse().ok()
        })
        .unwrap_or(peer)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_max_hits() {
        let l = Limiter::default();
        for _ in 0..3 {
            assert!(!l.blocked("k", 3));
            l.hit("k", 60);
        }
        assert!(l.blocked("k", 3));
        l.clear("k");
        assert!(!l.blocked("k", 3));
    }

    #[test]
    fn forwarded_headers_only_trusted_from_loopback() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "1.1.1.1, 2.2.2.2".parse().unwrap());
        let remote: SocketAddr = "9.9.9.9:1234".parse().unwrap();
        let local: SocketAddr = "127.0.0.1:1234".parse().unwrap();
        assert_eq!(client_ip(&h, remote, &[]), "9.9.9.9");
        assert_eq!(client_ip(&h, local, &[]), "2.2.2.2");
    }

    #[test]
    fn skips_trusted_proxy_hops() {
        let trusted: Vec<Cidr> = vec!["172.16.0.0/12".parse().unwrap()];
        let peer: SocketAddr = "172.18.0.7:1234".parse().unwrap();
        let mut h = HeaderMap::new();
        h.insert(
            "x-forwarded-for",
            "6.6.6.6, 8.8.4.4, 172.18.0.1".parse().unwrap(),
        );
        assert_eq!(client_ip(&h, peer, &trusted), "8.8.4.4");
        assert_eq!(client_ip(&h, peer, &[]), "172.18.0.7");
        assert_eq!(client_ip(&HeaderMap::new(), peer, &trusted), "172.18.0.7");
        assert!("10.0.0.0/33".parse::<Cidr>().is_err());
        assert!("::/0".parse::<Cidr>().unwrap().contains("2001:db8::1".parse().unwrap()));
    }
}
