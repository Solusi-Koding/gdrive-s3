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

/// The address to throttle on. Forwarded headers are only trusted from a proxy on loopback,
/// and the last X-Forwarded-For hop is used because earlier ones are client-supplied.
pub fn client_ip(headers: &HeaderMap, peer: SocketAddr) -> String {
    if !peer.ip().is_loopback() {
        return peer.ip().to_string();
    }
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    header("x-forwarded-for")
        .and_then(|v| v.rsplit(',').next())
        .or_else(|| header("x-real-ip"))
        .map(str::trim)
        .and_then(|v| v.parse::<IpAddr>().ok())
        .unwrap_or(peer.ip())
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
        assert_eq!(client_ip(&h, remote), "9.9.9.9");
        assert_eq!(client_ip(&h, local), "2.2.2.2");
    }
}
