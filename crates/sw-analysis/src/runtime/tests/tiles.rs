//! Native tiles while the detector is short of time: whole pictures come first, and tiles take what is left at once, with
//! no swinging between all and none.

use super::*;

/// One second of a [`Sim`]: over every camera, tile calls and tickets lost (replaced or gone stale).
type Second = (u64, u64);

fn sim(cameras: &[(&'static str, u8)], cost_us: Us, tile_cost_us: Us) -> Sim {
    let sim = Sim::new(SimOptions {
        cameras: cameras.len(),
        schedules: cameras.iter().map(|c| c.0).collect(),
        tiles: cameras.iter().map(|c| c.1).collect(),
        cost_us,
        ..SimOptions::default()
    });
    sim.detector
        .tile_cost_us
        .store(tile_cost_us, Ordering::Release);
    sim
}

fn quiet(sim: &Sim, camera: usize) -> bool {
    let cam = sim.shared.cam(camera);
    let slot = cam.lock_slot();
    slot.config.tiles == 0 && slot.config.schedule == Schedule::named("steady-1").unwrap()
}

fn totals(sim: &Sim) -> Second {
    (0..sim.ids.len())
        .map(|i| sim.counters(i))
        .fold((0, 0), |(tiles, lost), c| {
            (
                tiles + c.tile_calls,
                lost + c.tickets_merged + c.stale_routine + c.stale_urgent,
            )
        })
}

/// Runs `sim` for `seconds`, 10 pictures a second from each camera and the cameras `apart_us` after each other, with
/// `each` called at the start of every second.
fn seconds(sim: &mut Sim, seconds: i64, apart_us: Us, each: impl Fn(&Sim, i64)) -> Vec<Second> {
    let mut before = totals(sim);
    let quiet: Vec<bool> = (0..sim.ids.len()).map(|i| quiet(sim, i)).collect();
    (0..seconds)
        .map(|n| {
            each(sim, n);
            for _ in 0..100 {
                let t = sim.now();
                for (camera, &quiet) in quiet.iter().enumerate() {
                    let since = t - T0 - apart_us * camera as Us;
                    if since >= 0 && since % (100 * MS) == 0 {
                        // Someone walks past all the time, so every run with tiles has one to look at, but nothing moves on a
                        // `steady-1` camera with none, or it would be looked at more often.
                        let walker = walker(t, T0, 4 * SEC, 4 * SEC).filter(|_| !quiet);
                        sim.frame(camera, walker);
                    }
                }
                // Pictures are handled at the time they carry.
                sim.settle();
                sim.set_time(t + 10 * MS);
            }
            let now = totals(sim);
            let second = (now.0 - before.0, now.1 - before.1);
            before = now;
            second
        })
        .collect()
}

/// Looks at whole pictures that `camera` missed: tickets that were replaced or went stale, or that were not issued because
/// the cameras are slowed down.
fn lost(sim: &Sim, camera: usize) -> u64 {
    let c = sim.counters(camera);
    c.tickets_merged + c.stale_routine + c.stale_urgent + c.tickets_held
}

/// Whole pictures take 60% of the detector, and with every tile wanted it would be 120%. The tiles take what is left, much
/// the same from one second to the next, and no run is lost to them.
#[test]
fn tiles_take_what_whole_pictures_leave_and_do_not_swing() {
    let mut cameras = vec![("always-10", 0); 4];
    cameras.extend([("always-10", 1); 2]);
    let mut sim = sim(&cameras, 20 * MS, 60 * MS);
    let seen = seconds(&mut sim, 40, 10 * MS, |_, _| {});
    assert!(seen.iter().all(|s| (5..=15).contains(&s.0)), "{seen:?}");
    assert!(seen.iter().map(|s| s.1).sum::<u64>() <= 2, "{seen:?}");
}

/// On one GPU, where two looks at once take twice as long each, the same whole pictures are more than it can do. Cameras
/// lose no more of them than they do where nobody has tiles.
#[test]
fn whole_pictures_lose_nothing_to_tiles_on_a_full_gpu() {
    let run = |tiles: u8| {
        let mut cameras = vec![("always-10", 0); 4];
        cameras.extend([("always-10", tiles); 2]);
        let mut sim = sim(&cameras, 20 * MS, 60 * MS);
        sim.detector.one_gpu.store(true, Ordering::Release);
        seconds(&mut sim, 20, 10 * MS, |_, _| {});
        (0..6).map(|i| lost(&sim, i)).collect::<Vec<_>>()
    };
    let (without, with) = (run(0), run(1));
    assert!(without.iter().sum::<u64>() > 100, "{without:?}");
    for (a, b) in without.iter().zip(&with) {
        assert!(*b <= a + 5, "{without:?} {with:?}");
    }
}

/// A camera looked at once a second gets every look, however long the tiles of others take.
#[test]
fn a_camera_looked_at_once_a_second_loses_nothing_to_tiles() {
    let mut cameras = vec![("steady-1", 0)];
    cameras.extend([("always-10", 1); 3]);
    let mut sim = sim(&cameras, 40 * MS, 400 * MS);
    seconds(&mut sim, 20, 10 * MS, |_, _| {});
    let c = sim.counters(0);
    assert!(c.tickets_issued >= 19, "{c:?}");
    assert_eq!(lost(&sim, 0), 0, "{c:?}");
    assert!(totals(&sim).0 > 0);
}

/// While a worker has nothing else to do no tile is left out: neither where everything fits, though only just, nor where
/// another camera is slower than its own schedule, so that a ticket of its always waits for its own last run.
#[test]
fn a_worker_with_nothing_else_to_do_looks_at_every_tile() {
    let mut fits = sim(
        &[("always-10", 0), ("always-10", 1), ("always-10", 1)],
        20 * MS,
        60 * MS,
    );
    seconds(&mut fits, 20, 10 * MS, |_, _| {});
    for i in [1, 2] {
        let c = fits.counters(i);
        assert!(c.tile_calls > 150, "{c:?}");
        assert_eq!(c.tiles_dropped, 0, "{c:?}");
    }
    let mut slow = sim(&[("always-10", 0), ("steady-1", 1)], 160 * MS, 160 * MS);
    // Nothing is found, so the camera with tiles stays at one run a second.
    slow.detector.blind.store(true, Ordering::Release);
    seconds(&mut slow, 20, 10 * MS, |_, _| {});
    assert!(lost(&slow, 0) > 50, "{:?}", slow.counters(0));
    let c = slow.counters(1);
    assert!(c.tile_calls >= 19, "{c:?}");
    assert_eq!(c.tiles_dropped, 0, "{c:?}");
}

/// A change to a model too slow for the whole pictures alone ends the tiles with it, and a change to a fast one brings them
/// all back, both within the second.
#[test]
fn a_model_change_takes_effect_at_once() {
    let mut sim = sim(&[("always-10", 1); 6], 5 * MS, 5 * MS);
    let seen = seconds(&mut sim, 15, 10 * MS, |sim, n| {
        if n == 5 || n == 10 {
            let cost = if n == 5 { 40 * MS } else { 5 * MS };
            sim.detector.cost_us.store(cost, Ordering::Release);
            sim.detector.tile_cost_us.store(cost, Ordering::Release);
            sim.detector.set_version(&n.to_string());
            sim.rt().set_detector(sim.detector.factory());
        }
    });
    let tiles: Vec<u64> = seen.iter().map(|s| s.0).collect();
    assert!(tiles[..5].iter().all(|&n| n >= 40), "{seen:?}");
    assert!(tiles[5] <= 6, "{seen:?}");
    assert!(tiles[6..10].iter().all(|&n| n <= 1), "{seen:?}");
    assert!(tiles[10..].iter().all(|&n| n >= 40), "{seen:?}");
}

/// Where whole pictures alone are more than the detector can do there are no tiles, and none are tried now and then. They
/// are back at once when the load is gone.
#[test]
fn more_runs_than_the_detector_can_do_leave_no_tiles_until_they_stop() {
    let mut cameras = vec![("always-10", 0); 8];
    cameras.push(("steady-1", 1));
    let mut sim = sim(&cameras, 30 * MS, 30 * MS);
    let seen = seconds(&mut sim, 20, 10 * MS, |sim, n| {
        if n == 10 {
            for i in 0..8 {
                sim.rt().set_enabled(&format!("cam{i}"), false).unwrap();
            }
        }
    });
    assert!(seen[1..10].iter().all(|s| s.0 == 0), "{seen:?}");
    assert!(seen[10..].iter().all(|s| s.0 >= 7), "{seen:?}");
}

/// A look at a place that changed too little to count as motion waits while the cameras are slowed down, isn't counted as one
/// dropped, and comes at once when they aren't. Where nothing changed there is none.
#[test]
fn a_slight_change_gets_its_look_only_while_the_cameras_are_not_slowed() {
    let mut cameras = vec![("always-10", 0); 8];
    cameras.push(("steady-1", 1));
    let mut sim = sim(&cameras, 30 * MS, 30 * MS);
    let faint = Arc::clone(&sim.decoders[8]);
    let slowed: Vec<_> = (0..20).map(|_| AtomicBool::new(false)).collect();
    let seen = seconds(&mut sim, 20, 10 * MS, |sim, n| {
        slowed[n as usize].store(sim.rt().slowed().is_some(), Ordering::Release);
        // Someone so faint that no cell counts as motion, for two seconds while slowed and two when not.
        let there = (6..8).contains(&n) || (15..17).contains(&n);
        let brightness = BACKGROUND + if there { 8 } else { 0 };
        faint.brightness.store(brightness, Ordering::Release);
        if n == 10 {
            for i in 0..8 {
                sim.rt().set_enabled(&format!("cam{i}"), false).unwrap();
            }
        }
    });
    let slowed = |n: usize| slowed[n].load(Ordering::Acquire);
    assert!((6..=8).all(slowed) && !(15..20).any(slowed));
    let tiles: Vec<u64> = seen.iter().map(|s| s.0).collect();
    assert_eq!(tiles[..15].iter().sum::<u64>(), 0, "{seen:?}");
    assert!(
        (2..=3).contains(&tiles[15..18].iter().sum::<u64>()),
        "{seen:?}"
    );
    assert_eq!(tiles[18..].iter().sum::<u64>(), 0, "{seen:?}");
    let c = sim.counters(8);
    assert_eq!((c.tiles_dropped, lost(&sim, 8)), (0, 0), "{c:?}");
}
