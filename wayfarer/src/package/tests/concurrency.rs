//! Queries side by side on one package.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};
use std::time::Duration;

use super::*;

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
