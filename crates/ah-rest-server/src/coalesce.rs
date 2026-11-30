// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Point reads by session id that arrive together, answered by one batch
//! read (HHP-M6, the restart batch). After a restart every WebUI reconnects
//! at once, and each watch card's first read asked the database for one
//! session's row: 60 cards made 120 reads on a 4-connection read pool, and
//! the batch waited ~250 ms for them. A [`Coalescer`] keeps a batch open for
//! [`BATCH_WINDOW`] after its first id. The ids that arrive meanwhile join
//! it, and one read answers all of them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, Shared};

/// How long a batch stays open for more ids after its first one: what a
/// lone read pays, against the restart batch's queue it saves.
pub(crate) const BATCH_WINDOW: Duration = Duration::from_millis(2);

/// A batch read's answer, by id (`None`: the read failed).
type Loaded<V> = Option<Arc<HashMap<String, V>>>;

struct Open<V> {
    ids: Arc<Mutex<Vec<String>>>,
    loaded: Shared<BoxFuture<'static, Loaded<V>>>,
}

/// Coalesces point reads that arrive within [`BATCH_WINDOW`] of each other
/// into one batch read, per scope (the database a read goes to, so two
/// databases never share a batch).
pub(crate) struct Coalescer<V: Clone + Send + Sync + 'static> {
    open: Mutex<HashMap<usize, Open<V>>>,
    batches: AtomicU64,
}

impl<V: Clone + Send + Sync + 'static> Default for Coalescer<V> {
    fn default() -> Self {
        Self {
            open: Mutex::new(HashMap::new()),
            batches: AtomicU64::new(0),
        }
    }
}

impl<V: Clone + Send + Sync + 'static> Coalescer<V> {
    /// The value of `id` in `scope`, read with the other ids that arrive
    /// within [`BATCH_WINDOW`] by one call of `read` (the batch's first
    /// caller's: it reads every id the batch holds when it closes). `None`:
    /// the read holds no value for `id`, or it failed.
    pub(crate) async fn load<F>(&'static self, scope: usize, id: &str, read: F) -> Option<V>
    where
        F: FnOnce(Vec<String>) -> BoxFuture<'static, Option<HashMap<String, V>>> + Send + 'static,
    {
        let loaded = {
            let mut open = self.open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            match open.get(&scope) {
                Some(batch) => {
                    batch
                        .ids
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push(id.to_string());
                    batch.loaded.clone()
                }
                None => {
                    let ids = Arc::new(Mutex::new(vec![id.to_string()]));
                    let taken = Arc::clone(&ids);
                    let loaded = async move {
                        tokio::time::sleep(BATCH_WINDOW).await;
                        let ids = {
                            // Close this batch: ids from now on open the next.
                            let mut open =
                                self.open.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                            if open.get(&scope).is_some_and(|batch| Arc::ptr_eq(&batch.ids, &taken))
                            {
                                open.remove(&scope);
                            }
                            std::mem::take(
                                &mut *taken.lock().unwrap_or_else(|poisoned| poisoned.into_inner()),
                            )
                        };
                        self.batches.fetch_add(1, Ordering::Relaxed);
                        read(ids).await.map(Arc::new)
                    }
                    .boxed()
                    .shared();
                    open.insert(
                        scope,
                        Open {
                            ids,
                            loaded: loaded.clone(),
                        },
                    );
                    loaded
                }
            }
        };
        loaded.await.and_then(|values| values.get(id).cloned())
    }

    /// The batch reads made so far.
    #[cfg(test)]
    pub(crate) fn batches(&self) -> u64 {
        self.batches.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    fn numbers(ids: Vec<String>) -> BoxFuture<'static, Option<HashMap<String, u32>>> {
        async move {
            Some(
                ids.into_iter()
                    .filter_map(|id| Some((id.clone(), id.strip_prefix('s')?.parse().ok()?)))
                    .collect(),
            )
        }
        .boxed()
    }

    /// HHP-M6: 60 reads that arrive together are answered by one batch read,
    /// each with its own value; a read after the batch closed opens the next
    /// one; another scope never shares a batch; an id the read holds no
    /// value for gets none.
    ///
    /// @tag ah-rest-server
    /// @tag performance
    /// @tag unit
    #[tokio::test]
    async fn reads_that_arrive_together_share_one_batch_read() {
        static NUMBERS: LazyLock<Coalescer<u32>> = LazyLock::new(Coalescer::default);
        let ids: Vec<String> = (0..60).map(|n| format!("s{n}")).collect();
        let got =
            futures::future::join_all(ids.iter().map(|id| NUMBERS.load(1, id, numbers))).await;
        assert_eq!(
            got,
            (0..60).map(Some).collect::<Vec<_>>(),
            "each its own value"
        );
        assert_eq!(NUMBERS.batches(), 1, "one batch read for the 60");

        assert_eq!(NUMBERS.load(1, "s7", numbers).await, Some(7));
        assert_eq!(NUMBERS.batches(), 2, "a later read opens the next batch");

        let (one, other) = futures::future::join(
            NUMBERS.load(1, "s1", numbers),
            NUMBERS.load(2, "s2", numbers),
        )
        .await;
        assert_eq!((one, other), (Some(1), Some(2)));
        assert_eq!(NUMBERS.batches(), 4, "two scopes, two batches");

        assert_eq!(
            NUMBERS.load(1, "unknown", numbers).await,
            None,
            "no value: none"
        );
    }
}
