//! One async lock per key, created on demand and dropped when unused.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

/// A set of async locks, one per key.
///
/// Holders of different keys never wait for each other. The map itself is
/// only locked for an insert or a remove, never across an `.await`.
#[derive(Debug)]
pub(crate) struct KeyedLocks<K> {
    locks: Mutex<HashMap<K, Arc<AsyncMutex<()>>>>,
}

impl<K: Eq + Hash + Clone> KeyedLocks<K> {
    pub(crate) fn new() -> Self {
        Self {
            locks: Mutex::new(HashMap::new()),
        }
    }

    /// Waits until no one else holds `key`, then holds it until the guard drops.
    pub(crate) async fn lock(&self, key: K) -> KeyGuard<'_, K> {
        let lock = Arc::clone(self.map().entry(key.clone()).or_default());
        let guard = lock.lock_owned().await;
        KeyGuard {
            locks: self,
            key,
            guard: Some(guard),
        }
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<K, Arc<AsyncMutex<()>>>> {
        // Every critical section is a single map call, so a panic can't leave
        // the map half-updated: a poisoned lock is still safe to use.
        self.locks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Holds one key of a [`KeyedLocks`]; releases it on drop.
#[derive(Debug)]
pub(crate) struct KeyGuard<'a, K: Eq + Hash + Clone> {
    locks: &'a KeyedLocks<K>,
    key: K,
    guard: Option<OwnedMutexGuard<()>>,
}

impl<K: Eq + Hash + Clone> Drop for KeyGuard<'_, K> {
    fn drop(&mut self) {
        // Release first, so our own `Arc` doesn't count below.
        drop(self.guard.take());
        let mut map = self.locks.map();
        // Waiters hold a clone of the `Arc` (taken under the map lock), so a
        // count of 1 means only the map knows this lock: forget it.
        if map
            .get(&self.key)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            map.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::pin;
    use std::task::Poll;

    use super::*;

    /// Polls `fut` once: `Some` if it finished, `None` if it would wait.
    async fn poll_once<F: Future>(fut: std::pin::Pin<&mut F>) -> Option<F::Output> {
        let mut fut = fut;
        std::future::poll_fn(|cx| match fut.as_mut().poll(cx) {
            Poll::Ready(value) => Poll::Ready(Some(value)),
            Poll::Pending => Poll::Ready(None),
        })
        .await
    }

    #[tokio::test]
    async fn same_key_waits_for_the_holder() {
        let locks = KeyedLocks::new();
        let first = locks.lock(1).await;

        let mut second = pin!(locks.lock(1));
        assert!(poll_once(second.as_mut()).await.is_none());

        drop(first);
        assert!(poll_once(second.as_mut()).await.is_some());
    }

    #[tokio::test]
    async fn different_keys_do_not_wait() {
        let locks = KeyedLocks::new();
        let _first = locks.lock(1).await;
        let mut other = pin!(locks.lock(2));
        assert!(poll_once(other.as_mut()).await.is_some());
    }

    #[tokio::test]
    async fn unused_locks_are_forgotten() {
        let locks = KeyedLocks::new();
        let first = locks.lock(1).await;
        {
            let mut waiter = pin!(locks.lock(1));
            assert!(poll_once(waiter.as_mut()).await.is_none());
            drop(first);
            // The waiter still needs the lock: it stays in the map.
            assert_eq!(locks.map().len(), 1);
            let held = poll_once(waiter.as_mut()).await;
            assert!(held.is_some());
        }
        assert!(locks.map().is_empty());
    }
}
