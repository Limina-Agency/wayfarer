//! Queries side by side on one package.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Barrier, Condvar, Mutex, mpsc};
use std::time::Duration;

use super::*;
use crate::{QueryPool, QueryPoolBusy, QueryPoolOptions};

/// A route hands its alternatives to rayon's global pool. A matrix that
/// keeps every one of its threads busy leaves that pool alone, so the route
/// doesn't wait for the matrix to end.
#[test]
fn a_route_does_not_wait_for_a_running_matrix() {
    let dir = tempdir().unwrap();
    let fixture = persist(&grid_graph(), &dir.path().join("grid.mrt"));
    let engine = RoutingEngine::from_package(fixture.package.clone());
    let points = grid_points();
    let mut request = LegRequest::new(points[0], points[1], MobilityProfile::Wheeled);
    request.options.max_correlation_distance_m = 60;
    request.options.alternatives.requested_alternative_count = 2;
    let expected = engine.route_leg(request.clone()).unwrap();
    assert!(!expected.alternatives.is_empty());

    let busy = AtomicUsize::new(0);
    let released = (Mutex::new(false), Condvar::new());
    let (answer, answered) = mpsc::channel();
    let route = std::thread::scope(|scope| {
        scope.spawn(|| {
            crate::package::test_mode::set_matrix_pool(true);
            fixture.package.in_matrix_pool(|| {
                rayon::broadcast(|_| {
                    busy.fetch_add(1, Ordering::SeqCst);
                    let mut done = released.0.lock().unwrap();
                    while !*done {
                        done = released.1.wait(done).unwrap();
                    }
                })
            })
        });
        while busy.load(Ordering::SeqCst) < rayon::current_num_threads() {
            std::thread::yield_now();
        }
        scope.spawn(|| {
            let _ = answer.send(engine.route_leg(request));
        });
        let route = answered.recv_timeout(Duration::from_secs(30));
        *released.0.lock().unwrap() = true;
        released.1.notify_all();
        route
    });
    let route = route.expect("the route waited for the matrix").unwrap();
    assert_eq!(route.edge_ids, expected.edge_ids);
    assert_eq!(route.alternatives.len(), expected.alternatives.len());
}

fn query_pool(workers: usize, max_waiting: usize) -> QueryPool {
    let options = QueryPoolOptions::default()
        .with_workers(workers)
        .with_max_waiting(max_waiting);
    QueryPool::new(options).unwrap()
}

/// Waits until `pool` has `running` queries running and `waiting` waiting.
fn settle(pool: &QueryPool, running: usize, waiting: usize) {
    while (pool.stats().running, pool.stats().waiting) != (running, waiting) {
        std::thread::yield_now();
    }
}

/// More clients than workers, on a package no query has warmed: every
/// answer is the one an engine gives alone, and no more queries run at once
/// than there are workers.
#[test]
fn pooled_queries_answer_as_an_engine_alone() {
    let dir = tempdir().unwrap();
    let alone =
        RoutingEngine::from_package(persist(&grid_graph(), &dir.path().join("alone.mrt")).package);
    let shared =
        RoutingEngine::from_package(persist(&grid_graph(), &dir.path().join("shared.mrt")).package);
    let mut requests = Vec::new();
    for origin in grid_points() {
        for destination in grid_points() {
            for profile in [MobilityProfile::Wheeled, MobilityProfile::OnFoot] {
                for avoid_motorways in [0.0, 0.7] {
                    let mut request = LegRequest::new(origin, destination, profile);
                    request.options.max_correlation_distance_m = 60;
                    request.options.costing.avoid_motorways = avoid_motorways;
                    request.options.alternatives.requested_alternative_count = 2;
                    requests.push(request);
                }
            }
        }
    }
    type Answer = Result<(Vec<u64>, u64, Vec<Vec<u64>>), crate::RouteError>;
    let answer = |engine: &RoutingEngine, request: &LegRequest| -> Answer {
        engine
            .route_leg(request.clone())
            .map(|route| {
                let alternatives = route.alternatives.into_iter();
                (
                    route.edge_ids,
                    route.cost.to_bits(),
                    alternatives.map(|other| other.edge_ids).collect(),
                )
            })
            .map_err(|failure| failure.error)
    };
    let cells = |engine: &RoutingEngine| {
        matrix(
            engine,
            grid_points(),
            grid_points(),
            MobilityProfile::Wheeled,
        )
        .cells
    };

    let pool = query_pool(3, 64);
    let next = AtomicUsize::new(0);
    let running = AtomicUsize::new(0);
    let most = AtomicUsize::new(0);
    let counted = |query: &(dyn Fn() + Sync)| {
        pool.run(|| {
            most.fetch_max(running.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            query();
            running.fetch_sub(1, Ordering::SeqCst);
        })
        .unwrap();
    };
    let answers = Mutex::new(vec![None; requests.len()]);
    let matrices = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some(request) = requests.get(index) else {
                        return;
                    };
                    counted(&|| {
                        let found = answer(&shared, request);
                        answers.lock().unwrap()[index] = Some(found);
                    });
                }
            });
        }
        for _ in 0..4 {
            scope.spawn(|| {
                counted(&|| {
                    let found = cells(&shared);
                    matrices.lock().unwrap().push(found);
                })
            });
        }
    });
    for (request, found) in requests.iter().zip(answers.into_inner().unwrap()) {
        assert_eq!(found, Some(answer(&alone, request)), "{request:?}");
    }
    let expected = cells(&alone);
    for found in matrices.into_inner().unwrap() {
        assert_eq!(found, expected);
    }
    assert!(most.into_inner() <= 3);
    assert_eq!(pool.stats(), Default::default());
}

/// Past the queue's length a query is refused; the ones waiting run in the
/// order they came.
#[test]
fn a_full_pool_refuses_and_a_waiting_query_keeps_its_place() {
    let pool = query_pool(1, 2);
    let (release, held) = mpsc::channel::<()>();
    let order = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        let (pool, order) = (&pool, &order);
        scope.spawn(move || pool.run(move || held.recv().unwrap()).unwrap());
        settle(pool, 1, 0);
        for index in 0..2 {
            scope.spawn(move || pool.run(|| order.lock().unwrap().push(index)).unwrap());
            settle(pool, 1, index + 1);
        }
        assert_eq!(pool.run(|| ()), Err(QueryPoolBusy));
        assert_eq!(pool.stats().refused, 1);
        release.send(()).unwrap();
    });
    assert_eq!(order.into_inner().unwrap(), [0, 1]);
    assert_eq!(pool.run(|| 7), Ok(7));
}

/// A query may ask the pool it runs on for another one, and one that panics
/// panics in its caller and gives its worker back.
#[test]
fn a_worker_survives_nested_and_panicking_queries() {
    let pool = query_pool(1, 0);
    assert_eq!(pool.run(|| pool.run(|| 1).unwrap() + 1), Ok(2));
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pool.run(|| panic!("a query's own"))
    }));
    assert_eq!(
        caught.unwrap_err().downcast_ref::<&str>(),
        Some(&"a query's own")
    );
    assert_eq!(pool.run(|| 3), Ok(3));
}

/// A package keeps a search state per worker of the pool its queries run on,
/// however many the memory profile would.
#[test]
fn a_package_pools_a_state_per_query_worker() {
    let dir = tempdir().unwrap();
    let package = persist(&grid_graph(), &dir.path().join("grid.mrt")).package;
    let workers = package.memory_profile().pooled_search_states() + 2;
    let pool = query_pool(workers, 0);
    let together = Barrier::new(workers);
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                pool.run(|| {
                    let state = package.take_state();
                    together.wait();
                    package.return_state(state);
                })
                .unwrap();
            });
        }
    });
    assert_eq!(package.state_pool.lock().unwrap().len(), workers);
}

/// Queries that need a cost column nobody has derived yet, all at once,
/// derive it once: one does, on as many threads as the machine has, and the
/// others take it.
#[test]
fn queries_at_once_derive_a_column_once() {
    let dir = tempdir().unwrap();
    let package = persist(&grid_graph(), &dir.path().join("grid.mrt")).package;
    let costing = crate::RouteCostingOptions {
        avoid_motorways: 0.7,
        ..Default::default()
    };
    let column = || {
        let handle = package.request_column_sar(MobilityProfile::Wheeled, &costing, true, None);
        match handle {
            crate::package::columns::ColumnHandle::Derived(column) => column,
            _ => panic!("the options have no stored column"),
        }
    };
    let workers = 8;
    let pool = query_pool(workers, 0);
    let together = Barrier::new(workers);
    let columns = std::thread::scope(|scope| {
        let threads = (0..workers)
            .map(|_| {
                scope.spawn(|| {
                    pool.run(|| {
                        together.wait();
                        column()
                    })
                    .unwrap()
                })
            })
            .collect::<Vec<_>>();
        threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(columns.iter().all(|other| Arc::ptr_eq(other, &columns[0])));
    assert_eq!(package.derived_columns.derived.load(Ordering::SeqCst), 1);

    let threads = pool
        .run(|| crate::query_pool::build_shared(rayon::current_num_threads))
        .unwrap();
    assert_eq!(threads, rayon::current_num_threads());
}
