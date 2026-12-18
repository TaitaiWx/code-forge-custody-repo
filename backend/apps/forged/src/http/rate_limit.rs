use std::{
    collections::HashMap,
    hash::Hash,
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{Next, from_fn},
};
use forged_store::Store;

use super::{
    api_error,
    write_auth::{self, BrowserTransport},
};

const USER_MULTIPLIER: f64 = 4.0;

pub(super) fn protect(router: Router, config: &crate::Config, store: Store) -> Router {
    if config.disable_rate_limit {
        eprintln!(
            "FORGED_DISABLE_RATE_LIMIT is set; application API rate limiting is disabled for tests"
        );
        return router;
    }
    let ip = Arc::new(IpRateLimiter::new(
        config.rate_limit_rps,
        config.rate_limit_burst,
    ));
    let account = Arc::new(RateLimiter::new(
        config.rate_limit_rps.min(f64::MAX / USER_MULTIPLIER) * USER_MULTIPLIER,
        config.rate_limit_burst.min(f64::MAX / USER_MULTIPLIER) * USER_MULTIPLIER,
    ));
    let transport = Arc::new(BrowserTransport::new(config));
    router.layer(from_fn(move |mut request: Request, next: Next| {
        let ip = Arc::clone(&ip);
        let account = Arc::clone(&account);
        let transport = Arc::clone(&transport);
        let store = store.clone();
        async move {
            if !request.uri().path().starts_with("/api/") {
                return next.run(request).await;
            }
            let identity = match write_auth::identify(&store, request.headers()).await {
                Ok(viewer) => write_auth::RequestIdentity(viewer),
                Err(response) => return response,
            };
            let allowed = match &identity.0 {
                Some((actor, _)) => actor.is_admin || account.take(actor.id),
                None => ip.take(transport.client_ip(&request)),
            };
            if allowed {
                request.extensions_mut().insert(identity);
                next.run(request).await
            } else {
                let mut response = api_error(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded");
                response.headers_mut().insert(
                    axum::http::header::RETRY_AFTER,
                    axum::http::HeaderValue::from_static("1"),
                );
                response
            }
        }
    }))
}

const MAX_ACTORS: usize = 65_536;
const BUCKET_RETENTION: Duration = Duration::from_secs(5 * 60);

pub(super) type IpRateLimiter = RateLimiter<Option<IpAddr>>;

pub(super) struct RateLimiter<K> {
    rate: f64,
    burst: f64,
    state: Mutex<Buckets<K>>,
}

struct Buckets<K> {
    buckets: HashMap<K, Bucket>,
    sweep_at: Instant,
}

struct Bucket {
    tokens: f64,
    updated: Instant,
}

impl<K: Eq + Hash> RateLimiter<K> {
    pub(super) fn new(rate: f64, burst: f64) -> Self {
        Self {
            rate,
            burst,
            state: Mutex::new(Buckets {
                buckets: HashMap::new(),
                sweep_at: Instant::now(),
            }),
        }
    }

    pub(super) fn take(&self, actor: K) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let now = Instant::now();
        if now >= state.sweep_at {
            state
                .buckets
                .retain(|_, bucket| now.duration_since(bucket.updated) < BUCKET_RETENTION);
            state.sweep_at = now + Duration::from_secs(60);
        }
        if state.buckets.len() >= MAX_ACTORS && !state.buckets.contains_key(&actor) {
            return false;
        }
        let bucket = state.buckets.entry(actor).or_insert(Bucket {
            tokens: self.burst,
            updated: now,
        });
        bucket.tokens = (bucket.tokens
            + now.duration_since(bucket.updated).as_secs_f64() * self.rate)
            .min(self.burst);
        bucket.updated = now;
        if bucket.tokens < 1.0 {
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }
}
