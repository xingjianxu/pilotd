//! Best-effort PTR display names, never identity or authorization evidence.
use super::{require_session, HeaderMap, IntoResponse, Json, Query, Response, State, WebState};
use serde::Deserialize;
use std::{
    collections::HashMap,
    ffi::CStr,
    net::IpAddr,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{watch, Semaphore};

fn external(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            x != 0
                && x < 224
                && !a.is_private()
                && !a.is_loopback()
                && !a.is_link_local()
                && !a.is_documentation()
                && !matches!(
                    (x, y, z),
                    (100, 64..=127, _) | (198, 18..=19, _) | (192, 0, 0) | (192, 88, 99)
                )
        }
        IpAddr::V6(a) => {
            let [x, y, ..] = a.segments();
            (0x2000..0x4000).contains(&x)
                && !matches!(
                    (x, y),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

fn reverse(ip: IpAddr) -> Option<String> {
    let mut host = [0; 1025];
    // SAFETY: zeroed socket structs have valid integer fields. The selected
    // family determines the concrete address and size passed to getnameinfo.
    unsafe {
        let mut v4: libc::sockaddr_in = std::mem::zeroed();
        let mut v6: libc::sockaddr_in6 = std::mem::zeroed();
        let (ptr, len) = match ip {
            IpAddr::V4(ip) => {
                v4.sin_family = libc::AF_INET as _;
                v4.sin_addr.s_addr = u32::from_ne_bytes(ip.octets());
                (std::ptr::addr_of!(v4).cast(), std::mem::size_of_val(&v4))
            }
            IpAddr::V6(ip) => {
                v6.sin6_family = libc::AF_INET6 as _;
                v6.sin6_addr.s6_addr = ip.octets();
                (std::ptr::addr_of!(v6).cast(), std::mem::size_of_val(&v6))
            }
        };
        if libc::getnameinfo(
            ptr,
            len as _,
            host.as_mut_ptr(),
            host.len() as _,
            std::ptr::null_mut(),
            0,
            libc::NI_NAMEREQD,
        ) != 0
        {
            return None;
        }
        let name = CStr::from_ptr(host.as_ptr())
            .to_str()
            .ok()?
            .trim_end_matches('.');
        (!name.is_empty()
            && name.len() <= 253
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b)))
        .then(|| name.to_ascii_lowercase())
    }
}

struct Cached {
    expires: Instant,
    result: watch::Receiver<Option<String>>,
}
static CACHE: LazyLock<Mutex<HashMap<IpAddr, Cached>>> = LazyLock::new(Default::default);
static WORKERS: Semaphore = Semaphore::const_new(8);

fn start(
    ip: IpAddr,
    lookup: fn(IpAddr) -> Option<String>,
) -> Option<watch::Receiver<Option<String>>> {
    let mut cache = CACHE.lock().ok()?;
    let now = Instant::now();
    if let Some(hit) = cache.get(&ip).filter(|hit| hit.expires > now) {
        return Some(hit.result.clone());
    }
    // Hold the permit through the blocking NSS call even if HTTP times out.
    let permit = WORKERS.try_acquire().ok()?;
    if cache.len() >= 4096 {
        if let Some(old) = cache.iter().min_by_key(|(_, v)| v.expires).map(|(k, _)| *k) {
            cache.remove(&old);
        }
    }
    let (tx, rx) = watch::channel(None);
    cache.insert(
        ip,
        Cached {
            expires: now + Duration::from_secs(60),
            result: rx.clone(),
        },
    );
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let name = lookup(ip);
        if name.is_some() {
            if let Some(entry) = CACHE.lock().unwrap().get_mut(&ip) {
                entry.expires = Instant::now() + Duration::from_secs(3600);
            }
        }
        tx.send_replace(name);
    });
    Some(rx)
}

#[derive(Deserialize)]
pub(super) struct Selection {
    ips: String,
}

pub(super) async fn names(
    State(state): State<WebState>,
    headers: HeaderMap,
    Query(q): Query<Selection>,
) -> Response {
    if let Err(resp) = require_session(&state, &headers) {
        return resp;
    }
    let mut results = HashMap::new();
    let requests: Vec<_> = q
        .ips
        .split(',')
        .take(8)
        .filter_map(|s| {
            let ip = s.parse::<IpAddr>().ok()?;
            if !external(ip) {
                return None;
            }
            Some((s, start(ip, reverse)?))
        })
        .collect();
    let until = tokio::time::Instant::now() + Duration::from_secs(2);
    for (s, mut result) in requests {
        // A completed sender has dropped. All waiters share a single deadline.
        let _ = tokio::time::timeout_at(until, result.changed()).await;
        results.insert(s, result.borrow().clone());
    }
    Json(results).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_public_unicast() {
        for ip in [
            "10.0.0.1",
            "127.1.1.1",
            "100.64.1.1",
            "192.168.0.1",
            "198.51.100.1",
            "224.0.0.1",
            "::1",
            "::ffff:10.1.2.3",
            "fe80::1",
            "fc01::1",
            "2001:db8::1",
        ] {
            assert!(!external(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "2606:4700:4700::1111"] {
            assert!(external(ip.parse().unwrap()));
        }
    }
    #[tokio::test]
    async fn positive_and_negative_cache() {
        for n in [1, 2] {
            let ip = IpAddr::from([192, 0, 2, n]);
            let mut rx = start(ip, |ip| {
                (ip == IpAddr::from([192, 0, 2, 1])).then(|| "one.test".into())
            })
            .unwrap();
            rx.changed().await.unwrap();
            let cached = start(ip, |_| panic!("duplicate lookup")).unwrap();
            assert!(cached.same_channel(&rx));
            assert_eq!(cached.borrow().is_some(), n == 1);
        }
    }
}
