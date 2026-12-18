use std::{
    collections::VecDeque,
    net::IpAddr,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use dashmap::{DashMap, mapref::entry::Entry};
use tracing::{debug, warn};

/// Sliding-window connection rate limiter backed by per-IP `DashMap` queues.
#[derive(Clone)]
pub struct RateLimiter {
    max_tokens: u64,
    window_duration: Duration,
    tokens: Arc<DashMap<IpAddr, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new(max_tokens: u64, window_duration_secs: u64) -> Self {
        Self {
            max_tokens,
            window_duration: Duration::from_secs(window_duration_secs),
            tokens: Arc::new(DashMap::new()),
        }
    }

    pub async fn check_rate_limit(&self, ip: IpAddr) -> bool {
        if self.max_tokens == 0 {
            return true;
        }
        let now = Instant::now();
        let window_start = now - self.window_duration;
        let mut timestamps = self.tokens.entry(ip).or_default();
        while timestamps.front().is_some_and(|&ts| ts <= window_start) {
            timestamps.pop_front();
        }
        if timestamps.len() < self.max_tokens as usize {
            timestamps.push_back(now);
            debug!(
                "Rate limit check passed for IP: {}, count: {}/{}",
                ip,
                timestamps.len(),
                self.max_tokens
            );
            true
        } else {
            warn!(
                "Rate limit exceeded for IP: {}, count: {}/{}",
                ip,
                timestamps.len(),
                self.max_tokens
            );
            false
        }
    }

    pub async fn cleanup_ip(&self, ip: IpAddr) {
        self.tokens.remove(&ip);
    }

    pub async fn periodic_cleanup(&self) {
        let window_start = Instant::now() - self.window_duration;
        self.tokens.retain(|_, ts| {
            while ts.front().is_some_and(|&t| t <= window_start) {
                ts.pop_front();
            }
            !ts.is_empty()
        });
    }
}

/// Limits concurrent connections per IP address.
#[derive(Clone)]
pub struct IpConnectionLimiter {
    max_connections_per_ip: usize,
    ip_connections: Arc<DashMap<IpAddr, usize>>,
}

impl IpConnectionLimiter {
    pub fn new(max_connections_per_ip: usize) -> Self {
        Self {
            max_connections_per_ip,
            ip_connections: Arc::new(DashMap::new()),
        }
    }

    pub fn check_connection_limit(&self, ip: IpAddr) -> bool {
        let mut count = self.ip_connections.entry(ip).or_insert(0);
        if *count < self.max_connections_per_ip {
            *count += 1;
            debug!(
                "Connection limit check passed for IP: {}, count: {}/{}",
                ip, *count, self.max_connections_per_ip
            );
            true
        } else {
            warn!(
                "Connection limit exceeded for IP: {}, count: {}/{}",
                ip, *count, self.max_connections_per_ip
            );
            false
        }
    }

    pub fn release_connection(&self, ip: IpAddr) {
        if let Entry::Occupied(mut entry) = self.ip_connections.entry(ip) {
            let remaining = entry.get().saturating_sub(1);
            if remaining == 0 {
                entry.remove();
            } else {
                *entry.get_mut() = remaining;
            }
            debug!(
                "Connection released for IP: {}, remaining count: {}",
                ip, remaining
            );
        }
    }

    pub fn get_connection_count(&self, ip: IpAddr) -> usize {
        self.ip_connections.get(&ip).map(|v| *v).unwrap_or(0)
    }
}

/// Combined rate limiter and per-IP concurrent connection limiter.
pub struct ConnectionLimiter {
    rate_limiter: Option<RateLimiter>,
    ip_limiter: Option<IpConnectionLimiter>,
}

pub(crate) struct ConnectionPermit {
    limiter: Arc<ConnectionLimiter>,
    ip: IpAddr,
}

#[derive(Default)]
pub(crate) struct ConnectionPermits {
    pub(crate) global: Option<Arc<AtomicUsize>>,
    pub(crate) per_ip: Option<ConnectionPermit>,
    pub(crate) observation:
        Option<crate::infrastructure::metrics::transport::ConnectionObservation>,
}

impl Drop for ConnectionPermits {
    fn drop(&mut self) {
        if let Some(count) = &self.global {
            count.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.limiter.release_connection(self.ip);
    }
}

impl ConnectionLimiter {
    pub(crate) async fn acquire(self: &Arc<Self>, ip: IpAddr) -> Option<ConnectionPermit> {
        self.check_connection(ip).await.then(|| ConnectionPermit {
            limiter: self.clone(),
            ip,
        })
    }

    pub fn new(rate_limit: u64, max_connections_per_ip: usize) -> Self {
        Self {
            rate_limiter: (rate_limit > 0).then(|| RateLimiter::new(rate_limit, 1)),
            ip_limiter: (max_connections_per_ip > 0)
                .then(|| IpConnectionLimiter::new(max_connections_per_ip)),
        }
    }

    pub async fn check_connection(&self, ip: IpAddr) -> bool {
        if let Some(rl) = &self.rate_limiter
            && !rl.check_rate_limit(ip).await
        {
            return false;
        }
        if let Some(ipl) = &self.ip_limiter
            && !ipl.check_connection_limit(ip)
        {
            return false;
        }
        true
    }

    pub fn release_connection(&self, ip: IpAddr) {
        if let Some(ipl) = &self.ip_limiter {
            ipl.release_connection(ip);
        }
    }

    pub async fn cleanup(self: Arc<Self>) {
        if let Some(rl) = &self.rate_limiter {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                rl.periodic_cleanup().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn final_ip_slot_release_finishes() {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let limiter = IpConnectionLimiter::new(1);
            let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
            assert!(limiter.check_connection_limit(ip));
            limiter.release_connection(ip);
            tx.send(limiter.get_connection_count(ip)).unwrap();
        });
        assert_eq!(rx.recv_timeout(Duration::from_millis(500)).unwrap(), 0);
    }

    #[test]
    fn concurrent_release_and_acquire_keep_active_counts() {
        let limiter = Arc::new(IpConnectionLimiter::new(8));
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let limiter = limiter.clone();
                scope.spawn(move || {
                    for _ in 0..200 {
                        assert!(limiter.check_connection_limit(ip));
                        limiter.release_connection(ip);
                    }
                });
            }
        });
        assert_eq!(limiter.get_connection_count(ip), 0);
        limiter.release_connection(ip);
        assert_eq!(limiter.get_connection_count(ip), 0);
    }

    #[tokio::test]
    async fn owned_connection_permit_returns_only_its_ip_slot() {
        let limiter = Arc::new(ConnectionLimiter::new(0, 1));
        let first_ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let second_ip = IpAddr::V6(Ipv6Addr::LOCALHOST);
        let first = limiter.acquire(first_ip).await.unwrap();
        let second = limiter.acquire(second_ip).await.unwrap();
        assert!(limiter.acquire(first_ip).await.is_none());
        drop(first);
        assert!(limiter.acquire(second_ip).await.is_none());
        assert!(limiter.acquire(first_ip).await.is_some());
        drop(second);
        assert!(limiter.acquire(second_ip).await.is_some());
    }

    #[tokio::test]
    async fn test_rate_limiter() {
        let limiter = RateLimiter::new(5, 1);
        let ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));

        // First 5 connections should succeed
        for i in 0..5 {
            assert!(
                limiter.check_rate_limit(ip).await,
                "Connection {} should succeed",
                i + 1
            );
        }

        // 6th connection should fail
        assert!(
            !limiter.check_rate_limit(ip).await,
            "6th connection should fail"
        );

        // Wait for window to expire
        tokio::time::sleep(Duration::from_secs(2)).await;

        // After window expires, should work again
        assert!(
            limiter.check_rate_limit(ip).await,
            "Connection after window should succeed"
        );
    }

    #[tokio::test]
    async fn test_ip_connection_limiter() {
        let limiter = IpConnectionLimiter::new(3);
        let ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));

        // First 3 connections should succeed
        for i in 0..3 {
            assert!(
                limiter.check_connection_limit(ip),
                "Connection {} should succeed",
                i + 1
            );
        }

        // 4th connection should fail
        assert!(
            !limiter.check_connection_limit(ip),
            "4th connection should fail"
        );

        // Release one connection
        limiter.release_connection(ip);

        // Now should work again
        assert!(
            limiter.check_connection_limit(ip),
            "Connection after release should succeed"
        );
    }

    #[tokio::test]
    async fn test_connection_limiter_combined() {
        let limiter = Arc::new(ConnectionLimiter::new(5, 3));
        let ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));

        // First 3 connections should succeed (limited by per-IP limit)
        for i in 0..3 {
            assert!(
                limiter.check_connection(ip).await,
                "Connection {} should succeed",
                i + 1
            );
        }

        // 4th connection should fail (exceeds per-IP limit)
        assert!(
            !limiter.check_connection(ip).await,
            "4th connection should fail (per-IP limit)"
        );
    }

    #[tokio::test]
    async fn test_rate_limit_disabled() {
        let limiter = RateLimiter::new(0, 1);
        let ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));

        // With rate limit disabled, all connections should succeed
        for i in 0..100 {
            assert!(
                limiter.check_rate_limit(ip).await,
                "Connection {} should succeed",
                i + 1
            );
        }
    }

    #[tokio::test]
    async fn test_ipv6_rate_limiting() {
        let limiter = RateLimiter::new(2, 1);
        let ip = IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0, 1));

        // Should work with IPv6 addresses
        assert!(limiter.check_rate_limit(ip).await);
        assert!(limiter.check_rate_limit(ip).await);
        assert!(!limiter.check_rate_limit(ip).await);
    }
}
