//! Bounded concurrent queries: a [`QueryPool`] answers a fixed number of
//! queries at once, each on threads of its own, and makes the others wait or
//! turns them away.
//!
//! An engine is shared as it is ([`crate::RoutingEngine`] is `Sync`): its
//! package, topology and metrics are read by every thread, and each search
//! takes scratch state from the package. What a host has to bound is how many
//! searches run together. Past one per core they only slow each other down,
//! and each holds scratch memory; and the small parallel jobs of a route (its
//! alternatives, a long route's recosts) otherwise share rayon's global pool
//! with every other query's.

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

/// How many queries a [`QueryPool`] answers at once, and how many may wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueryPoolOptions {
    /// Queries answered at once (at least 1; default: one per core).
    pub workers: usize,
    /// Threads each query runs on (at least 1, the default). A route gains
    /// little from more; a matrix or an isochrone raster uses all it gets.
    pub threads_per_query: usize,
    /// Queries that may wait for a worker before [`QueryPool::run`] refuses
    /// more (default: 16 per core).
    pub max_waiting: usize,
}

impl Default for QueryPoolOptions {
    fn default() -> Self {
        let cores = std::thread::available_parallelism().map_or(4, usize::from);
        Self {
            workers: cores,
            threads_per_query: 1,
            max_waiting: 16 * cores,
        }
    }
}

wayfarer_package::with_setters!(QueryPoolOptions {
    with_workers(workers: usize),
    with_threads_per_query(threads_per_query: usize),
    with_max_waiting(max_waiting: usize),
});

/// Every worker is busy and [`QueryPoolOptions::max_waiting`] queries wait
/// already: the query was not run. A server answers "try again later".
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("every query worker is busy and the queue is full")]
pub struct QueryPoolBusy;

/// What a [`QueryPool`] is doing, for monitoring.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct QueryPoolStats {
    /// Queries running now.
    pub running: usize,
    /// Queries waiting for a worker now.
    pub waiting: usize,
    /// Queries refused since the pool was made ([`QueryPoolBusy`]).
    pub refused: u64,
}

/// A fixed set of workers queries run on, each with threads of its own.
///
/// - At most [`QueryPoolOptions::workers`] queries run at once. The next
///   ones wait, first come first served, and past
///   [`QueryPoolOptions::max_waiting`] they are refused.
/// - A query's parallel work stays on its worker's threads: no query waits
///   for another one's.
/// - The packages queried keep a search state per worker between queries,
///   so a steady load allocates none.
/// - What the first query of a kind builds for all later ones (the potentials'
///   topology, a metric, a cost column) is built on as many threads as the
///   machine has, not on the worker's. [`crate::RoutingPackage::prefetch`]
///   builds a default drive's ahead of the first request.
///
/// The pool isn't tied to an engine: one serves every package a host has open.
/// Answers are the ones the engine gives without it.
///
/// ```no_run
/// use wayfarer::{GeoPoint, MobilityProfile, QueryPool, RouteRequest, RoutingEngine};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let engine = RoutingEngine::open("routing.mrt".as_ref())?;
/// let pool = QueryPool::new(Default::default())?;
/// // From any number of threads:
/// let request = RouteRequest::through(
///     [GeoPoint::new(43.7397, 7.4275), GeoPoint::new(43.7290, 7.4160)],
///     MobilityProfile::Wheeled,
/// );
/// let route = pool.run(|| engine.route(request))??;
/// # let _ = route;
/// # Ok(())
/// # }
/// ```
pub struct QueryPool {
    id: usize,
    workers: Vec<rayon::ThreadPool>,
    max_waiting: usize,
    queue: Mutex<Queue>,
    refused: AtomicU64,
}

#[derive(Default)]
struct Queue {
    /// Workers without a query, the one freed last at the end: it is taken
    /// first, its caches being the warmest.
    idle: Vec<usize>,
    /// Callers waiting, the first to come at the front. Empty while a worker
    /// is idle.
    waiting: VecDeque<SyncSender<usize>>,
}

/// The query worker a thread belongs to.
#[derive(Clone, Copy)]
struct Worker {
    pool: usize,
    /// Search states the pool's queries use at once.
    states: usize,
    /// Threads for what one query builds for all of them.
    build_threads: usize,
}

thread_local! {
    static WORKER: Cell<Option<Worker>> = const { Cell::new(None) };
}

impl std::fmt::Debug for QueryPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryPool")
            .field("workers", &self.workers.len())
            .field("max_waiting", &self.max_waiting)
            .field("stats", &self.stats())
            .finish()
    }
}

impl QueryPool {
    /// Starts the workers' threads. Fails where threads can't be started
    /// (`wasm32-unknown-unknown` has none).
    pub fn new(options: QueryPoolOptions) -> std::io::Result<Self> {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let workers = options.workers.max(1);
        let threads = options.threads_per_query.max(1);
        let worker = Worker {
            pool: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            states: workers.saturating_mul(threads),
            build_threads: rayon::current_num_threads(),
        };
        let pools = (0..workers)
            .map(|index| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .thread_name(move |thread| format!("wayfarer-query-{index}-{thread}"))
                    .start_handler(move |_| WORKER.with(|cell| cell.set(Some(worker))))
                    .build()
                    .map_err(std::io::Error::other)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            id: worker.pool,
            workers: pools,
            max_waiting: options.max_waiting,
            queue: Mutex::new(Queue {
                idle: (0..workers).rev().collect(),
                waiting: VecDeque::new(),
            }),
            refused: AtomicU64::new(0),
        })
    }

    /// Runs `query` on a worker and returns its answer, waiting for a free
    /// worker first; the calling thread blocks meanwhile. A request's
    /// timeout counts from when it was set, so it covers the wait.
    ///
    /// A query that calls `run` on the pool it runs on goes on in place. A
    /// panic in `query` goes on in the caller, and the worker is free again.
    pub fn run<T: Send>(&self, query: impl FnOnce() -> T + Send) -> Result<T, QueryPoolBusy> {
        if WORKER
            .with(Cell::get)
            .is_some_and(|own| own.pool == self.id)
        {
            return Ok(query());
        }
        let lease = self.lease()?;
        Ok(self.workers[lease.worker].install(query))
    }

    /// How many queries run and wait.
    pub fn stats(&self) -> QueryPoolStats {
        let queue = self.queue();
        QueryPoolStats {
            running: self.workers.len() - queue.idle.len(),
            waiting: queue.waiting.len(),
            refused: self.refused.load(Ordering::Relaxed),
        }
    }

    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lease(&self) -> Result<Lease<'_>, QueryPoolBusy> {
        let handed = {
            let mut queue = self.queue();
            if let Some(worker) = queue.idle.pop() {
                return Ok(Lease { pool: self, worker });
            }
            if queue.waiting.len() >= self.max_waiting {
                self.refused.fetch_add(1, Ordering::Relaxed);
                return Err(QueryPoolBusy);
            }
            let (hand, handed) = sync_channel(1);
            queue.waiting.push_back(hand);
            handed
        };
        // A running query's lease hands its worker over when it ends; the
        // sender stays in the queue until then.
        let worker = handed.recv().expect("a waiting query is handed a worker");
        Ok(Lease { pool: self, worker })
    }
}

/// A worker taken for one query, handed on when dropped.
struct Lease<'a> {
    pool: &'a QueryPool,
    worker: usize,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let mut queue = self.pool.queue();
        match queue.waiting.pop_front() {
            // The channel holds one message and its receiver waits for it.
            Some(next) => {
                let _ = next.send(self.worker);
            }
            None => queue.idle.push(self.worker),
        }
    }
}

/// Search states to keep for the query pool this thread works for (0
/// outside one).
pub(crate) fn pooled_search_states() -> usize {
    WORKER.with(Cell::get).map_or(0, |worker| worker.states)
}

/// Runs `build`, whose result every later query shares, on as many threads
/// as the machine has when a query worker runs it, and in place elsewhere.
///
/// The threads are started for the build: in a pool other work uses, it
/// could wait behind a matrix, or for ever behind threads that themselves
/// wait for a query worker.
pub(crate) fn build_shared<T: Send>(build: impl FnOnce() -> T + Send) -> T {
    let threads = WORKER
        .with(Cell::get)
        .map_or(0, |worker| worker.build_threads);
    if threads <= rayon::current_num_threads() {
        return build();
    }
    match rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|index| format!("wayfarer-build-{index}"))
        .build()
    {
        Ok(pool) => pool.install(build),
        Err(_) => build(),
    }
}

/// Which shared results are being built, so that queries that need the same
/// one at once build it once: the others wait and find it in its cache.
pub(crate) struct Builds<K> {
    keys: Mutex<Vec<K>>,
    ended: Condvar,
}

impl<K> Default for Builds<K> {
    fn default() -> Self {
        Self {
            keys: Mutex::new(Vec::new()),
            ended: Condvar::new(),
        }
    }
}

impl<K: Copy + PartialEq> Builds<K> {
    /// Waits until no other thread builds `key`, then takes it until the
    /// result is dropped. Look the key up again before building it.
    ///
    /// `None`, at once, on a thread that shares a rayon pool with others: it
    /// may hold work the build waits for, or be building the key itself
    /// further up its stack, and would then wait for ever. Such a thread
    /// builds its own copy, as if it had come first.
    pub(crate) fn turn(&self, key: K) -> Option<Turn<'_, K>> {
        let alone = match rayon::current_thread_index() {
            None => true,
            Some(_) => WORKER.with(Cell::get).is_some() && rayon::current_num_threads() == 1,
        };
        if !alone {
            return None;
        }
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        while keys.contains(&key) {
            keys = self
                .ended
                .wait(keys)
                .unwrap_or_else(PoisonError::into_inner);
        }
        keys.push(key);
        Some(Turn { builds: self, key })
    }
}

/// See [`Builds::turn`].
pub(crate) struct Turn<'a, K: Copy + PartialEq> {
    builds: &'a Builds<K>,
    key: K,
}

impl<K: Copy + PartialEq> Drop for Turn<'_, K> {
    fn drop(&mut self) {
        self.builds
            .keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|key| *key != self.key);
        self.builds.ended.notify_all();
    }
}
