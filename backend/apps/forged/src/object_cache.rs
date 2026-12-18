use lru::LruCache;
use std::{
    num::NonZeroUsize,
    sync::{Arc, LazyLock, Mutex},
};
use tokio::sync::OnceCell;

pub(crate) struct Slots<T, const N: usize>(LazyLock<Mutex<LruCache<String, Arc<OnceCell<T>>>>>);

impl<T, const N: usize> Slots<T, N> {
    pub(crate) const fn new() -> Self {
        Self(LazyLock::new(|| {
            Mutex::new(LruCache::new(NonZeroUsize::new(N).unwrap()))
        }))
    }

    pub(crate) fn get(&self, key: String) -> Arc<OnceCell<T>> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert(key, Arc::default)
            .clone()
    }
}
