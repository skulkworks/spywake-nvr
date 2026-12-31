//! Tests for cadence wake hints from camera-side events.
use sw_cadence::{BaseRate, Cadence, Cause, Schedule};

fn us(s: f64) -> i64 {
    (s * 1e6).round() as i64
}

#[test]
fn hint_wakes_gate_schedule_without_motion_regions() {
    let mut c = Cadence::new(Schedule::Gate, 0, 1);
    // Initial refresh at t=0.
    let t0 = c.frame(us(0.0), &[], None).ticket.unwrap();
    assert_eq!(t0.cause, Cause::Refresh);
    // Quiet at 0.5 s: no ticket on gate.
    assert!(c.frame(us(0.5), &[], None).ticket.is_none());

    // Wake hint at 1.0 s triggers urgent tickets for 1 s without motion regions.
    assert!(c.hint(us(1.0), us(1.0)));
    let t1 = c.frame(us(1.0), &[], None).ticket.expect("hint wakes gate");
    assert_eq!(t1.cause, Cause::Hint);
    assert!(t1.urgent());
    let t2 = c.frame(us(1.5), &[], None).ticket.expect("hint holds 1 s");
    assert_eq!(t2.cause, Cause::Hint);

    // After the 1 s window expires at 2.0 s, gate goes quiet again.
    assert!(c.frame(us(2.0), &[], None).ticket.is_none());
}

#[test]
fn hint_raises_steady_1_cadence_and_never_lowers_it() {
    let mut c = Cadence::new(Schedule::named("steady-1").unwrap(), 0, 1);
    let t0 = c.frame(us(0.0), &[], None).ticket.unwrap();
    assert_eq!(t0.cause, Cause::Base);
    // Without hint, 0.1 s is skipped on steady-1.
    assert!(c.frame(us(0.1), &[], None).ticket.is_none());

    // Hint at 0.2 s raises cadence to 10 Hz for 1 s, while base ticks remain Base (never lowered).
    assert!(c.hint(us(0.2), us(0.2)));
    let mut causes = Vec::new();
    for i in 2..=12 {
        if let Some(t) = c.frame(us(i as f64 / 10.0), &[], None).ticket {
            causes.push((i, t.cause));
        }
    }
    // Ticks 2..11 are boosted (with tick 10 being Base), tick 12 (1.2 s) is quiet again.
    assert!(
        causes
            .iter()
            .any(|&(i, cause)| i == 2 && cause == Cause::Hint)
    );
    assert!(
        causes
            .iter()
            .any(|&(i, cause)| i == 10 && cause == Cause::Base)
    );
    assert!(!causes.iter().any(|&(i, _)| i == 12));
    assert_eq!(causes.len(), 10);
}

#[test]
fn hint_does_not_alter_fixed_or_always_10_schedules() {
    let mut fixed = Cadence::fixed(BaseRate::new(1).unwrap(), 0, 1);
    assert!(fixed.frame(us(0.0), &[], None).ticket.is_some());
    assert!(fixed.hint(us(0.2), us(0.2)));
    assert!(fixed.frame(us(0.2), &[], None).ticket.is_none());

    let mut fast = Cadence::new(Schedule::named("always-10").unwrap(), 0, 1);
    assert!(fast.hint(us(0.0), us(0.0)));
    let t = fast.frame(us(0.0), &[], None).ticket.unwrap();
    assert_eq!(t.cause, Cause::Base);
}

#[test]
fn late_hint_past_boost_window_is_rejected_and_not_applied() {
    let mut c = Cadence::new(Schedule::Gate, 0, 1);
    assert!(c.frame(us(0.0), &[], None).ticket.is_some());

    // Event happened at 1.0 s, arrives at 2.0 s (at/past the 1 s boost window) -> late!
    assert!(!c.hint(us(1.0), us(2.0)));
    // Event happened at 1.0 s, arrives at 2.5 s -> late!
    assert!(!c.hint(us(1.0), us(2.5)));
    // Next frame at 1.5 s (even if frame timestamp were earlier) has no hint because it was rejected!
    assert!(c.frame(us(1.5), &[], None).ticket.is_none());

    // Event happened at 1.0 s, arrives at 1.9 s (still inside 1 s boost window) -> applied!
    assert!(c.hint(us(1.0), us(1.9)));
    let t = c
        .frame(us(1.9), &[], None)
        .ticket
        .expect("timely hint wakes gate");
    assert_eq!(t.cause, Cause::Hint);
}

#[test]
fn future_hint_lasts_one_second_from_receive_time() {
    let mut c = Cadence::new(Schedule::Gate, 0, 1);
    assert!(c.frame(us(0.0), &[], None).ticket.is_some());
    // Event dated 1 hour ahead arriving at 1.0 s: boost must run on receive time (1.0..2.0 s).
    assert!(c.hint(us(3601.0), us(1.0)));
    assert_eq!(
        c.frame(us(1.5), &[], None).ticket.unwrap().cause,
        Cause::Hint
    );
    assert!(
        c.frame(us(2.0), &[], None).ticket.is_none(),
        "future-dated hint must expire 1 s after receive time, not 1 hour later"
    );
}
