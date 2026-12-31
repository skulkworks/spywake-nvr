//! Settling a reserved idempotency key: `settle_receipt` for work that changed nothing outside the database,
//! which releases the key when its answer is refused, and `keep_receipt` for an action that already ran, which never
//! does.
use super::*;

fn open() -> (tempfile::TempDir, Control) {
    let dir = tempfile::tempdir().unwrap();
    let c = Control::open(dir.path()).unwrap();
    (dir, c)
}

fn receipt(key: &Id) -> Receipt<'_> {
    Receipt {
        key,
        method: "POST",
        target: "/v0/notification-channels/c/test",
        content_type: "application/json",
        body: b"{}",
    }
}

/// Reserve `key` as the owner, as a route does before its work: the reservation its settle names.
fn reserve(c: &mut Control, key: &Id) -> Reservation {
    c.authorized(Credential::Owner, "unix", |a| {
        assert!(a.replayed::<String>(&receipt(key))?.is_none());
        a.reservation(key)
    })
    .unwrap()
}

/// The key's reservation as it stands, made by a request that found it free ([`look`]).
fn reservation(c: &mut Control, key: &Id) -> Reservation {
    c.authorized(Credential::Owner, "unix", |a| a.reservation(key))
        .unwrap()
}

/// What a request with `key` finds now: the stored outcome, `None` once the key is free (the request then reserves it
/// again), or the refusal of a key still reserved.
fn look(c: &mut Control, key: &Id) -> Result<Option<String>> {
    c.authorized(Credential::Owner, "unix", |a| a.replayed(&receipt(key)))
}

/// Fill `principal`'s room for kept outcomes, so the next outcome is refused by the storage limits.
fn fill(c: &mut Control, principal: &Id) {
    c.db.execute(
        "INSERT INTO control_receipts(principal,key,digest,created) VALUES(?1,'fill',x'00',?2)",
        params![principal.as_str(), now_us().unwrap()],
    )
    .unwrap();
    c.db.execute(
        "INSERT INTO control_outcomes VALUES(?1,'fill',?2)",
        params![principal.as_str(), "x".repeat(8 * 1024 * 1024)],
    )
    .unwrap();
}

#[test]
fn a_kept_outcome_replays() {
    let (_dir, mut c) = open();
    for keep in [true, false] {
        let key = id().unwrap();
        let r = reserve(&mut c, &key);
        let outcome = "sent".to_owned();
        let settled = if keep {
            c.keep_receipt(&r, &outcome)
        } else {
            c.settle_receipt(&r, Some(&outcome))
        };
        assert!(matches!(settled, Ok(Settled::Kept)), "{settled:?}");
        assert_eq!(look(&mut c, &key).unwrap().as_deref(), Some("sent"));
        // Kept again (a settle that ran but whose caller never heard so): still kept, nothing else changes.
        assert!(matches!(
            c.keep_receipt(&r, &"other".to_owned()),
            Ok(Settled::Kept)
        ));
        assert_eq!(look(&mut c, &key).unwrap().as_deref(), Some("sent"));
    }
}

#[test]
fn a_refused_outcome_releases_a_settled_key_and_leaves_a_kept_one_reserved() {
    let (_dir, mut c) = open();
    let (answer, action) = (id().unwrap(), id().unwrap());
    let answering = reserve(&mut c, &answer);
    let acting = reserve(&mut c, &action);
    fill(&mut c, &answering.principal);
    let outcome = "sent".to_owned();
    // Work that did nothing outside the database: its key is released, so a retry runs it again.
    let settled = c.settle_receipt(&answering, Some(&outcome));
    assert!(
        matches!(settled, Ok(Settled::Refused(Error::Rule("rate_limited")))),
        "{settled:?}"
    );
    assert_eq!(look(&mut c, &answer).unwrap(), None);
    // An action that already ran: its key stays reserved, so a retry answers conflict and runs nothing.
    let settled = c.keep_receipt(&acting, &outcome);
    assert!(
        matches!(settled, Ok(Settled::Refused(Error::Rule("rate_limited")))),
        "{settled:?}"
    );
    assert!(matches!(
        look(&mut c, &action),
        Err(Error::Rule("conflict"))
    ));
}

#[test]
fn an_outcome_for_a_key_no_longer_reserved_is_dropped_and_stores_nothing() {
    let (_dir, mut c) = open();
    let key = id().unwrap();
    let r = reserve(&mut c, &key);
    assert!(matches!(
        c.settle_receipt::<String>(&r, None),
        Ok(Settled::Released)
    ));
    for settled in [
        c.keep_receipt(&r, &"sent".to_owned()),
        c.settle_receipt(&r, Some(&"sent".to_owned())),
        c.settle_receipt::<String>(&r, None),
    ] {
        assert!(matches!(settled, Ok(Settled::Lost)), "{settled:?}");
    }
    // Free, with no outcome: a request with the key runs.
    assert_eq!(look(&mut c, &key).unwrap(), None);
}

/// A settle held past its receipt's expiry runs after a new request reserved the same key again. It
/// acts only on its own reservation: a release, a kept outcome or an answer finds it gone and leaves the new one alone.
#[test]
fn a_settle_that_runs_after_its_key_was_reserved_again_leaves_the_new_reservation_alone() {
    let (_dir, mut c) = open();
    let key = id().unwrap();
    let old = reserve(&mut c, &key);
    // The receipt ages past a day (as if the clock had moved on), and the next request with the key prunes it and
    // reserves it anew.
    c.db.execute(
        "UPDATE control_receipts SET created=created-86400000001 WHERE key=?",
        [key.as_str()],
    )
    .unwrap();
    let new = reserve(&mut c, &key);
    for settled in [
        c.settle_receipt::<String>(&old, None),
        c.keep_receipt(&old, &"old".to_owned()),
        c.settle_receipt(&old, Some(&"old".to_owned())),
    ] {
        assert!(matches!(settled, Ok(Settled::Lost)), "{settled:?}");
    }
    // The new reservation is still there, with no outcome: its own request is still running.
    assert!(matches!(look(&mut c, &key), Err(Error::Rule("conflict"))));
    assert!(matches!(
        c.keep_receipt(&new, &"new".to_owned()),
        Ok(Settled::Kept)
    ));
    assert_eq!(look(&mut c, &key).unwrap().as_deref(), Some("new"));
}

/// A replacement reserved with the same `created` time as the old reservation (the clock stepped
/// back, or both fell in the same tick). The old reservation's release, keep and settle each find it gone and touch
/// nothing: not the replacement's reservation while its request still runs, and not the answer it has already kept
/// (the old settle must not report it as its own `Kept`).
#[test]
fn a_settle_whose_key_was_reserved_again_at_the_same_time_leaves_the_replacement_alone() {
    let (_dir, mut c) = open();
    for answered in [false, true] {
        let key = id().unwrap();
        let old = reserve(&mut c, &key);
        let created: i64 =
            c.db.query_row(
                "SELECT created FROM control_receipts WHERE key=?",
                [key.as_str()],
                |r| r.get(0),
            )
            .unwrap();
        // The receipt ages past a day and the next request with the key prunes it and reserves it anew; the new receipt
        // then carries the old one's time.
        c.db.execute(
            "UPDATE control_receipts SET created=created-86400000001 WHERE key=?",
            [key.as_str()],
        )
        .unwrap();
        let new = reserve(&mut c, &key);
        if answered {
            assert!(matches!(
                c.keep_receipt(&new, &"new".to_owned()),
                Ok(Settled::Kept)
            ));
        }
        c.db.execute(
            "UPDATE control_receipts SET created=?1 WHERE key=?2",
            params![created, key.as_str()],
        )
        .unwrap();
        for settled in [
            c.settle_receipt::<String>(&old, None),
            c.keep_receipt(&old, &"old".to_owned()),
            c.settle_receipt(&old, Some(&"old".to_owned())),
        ] {
            assert!(matches!(settled, Ok(Settled::Lost)), "{settled:?}");
        }
        if !answered {
            // Still reserved with no outcome: its own request is still running, and its own keep still works.
            assert!(matches!(look(&mut c, &key), Err(Error::Rule("conflict"))));
            assert!(matches!(
                c.keep_receipt(&new, &"new".to_owned()),
                Ok(Settled::Kept)
            ));
        }
        assert_eq!(look(&mut c, &key).unwrap().as_deref(), Some("new"));
    }
}

/// `settle_receipt_while` asks `good` inside its transaction, once it holds the write lock (while
/// `good` runs, another connection cannot take the lock), so time spent waiting for the lock counts against the
/// answer. An answer no longer good releases the key, and drops an answer already stored for it; a reservation that is
/// gone is left alone.
#[test]
fn an_answer_no_longer_good_inside_the_transaction_releases_its_key_even_once_kept() {
    let (dir, mut c) = open();
    let path = dir.path().join("config.db");
    let locked = || {
        let other = Connection::open(&path).unwrap();
        other.busy_timeout(std::time::Duration::ZERO).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").is_err()
    };
    assert!(!locked());
    let key = id().unwrap();
    let r = reserve(&mut c, &key);
    let mut asked_locked = None;
    let settled = c.settle_receipt_while(&r, Some(&"a".to_owned()), || {
        asked_locked = Some(locked());
        false
    });
    assert!(matches!(settled, Ok(Settled::Released)), "{settled:?}");
    assert_eq!(
        asked_locked,
        Some(true),
        "good was asked outside the write lock"
    );
    // Free: a request with the key reserves it again.
    assert_eq!(look(&mut c, &key).unwrap(), None);
    // Kept in time, then no longer good: the stored answer goes with the key.
    let r = reservation(&mut c, &key);
    assert!(matches!(
        c.settle_receipt(&r, Some(&"b".to_owned())),
        Ok(Settled::Kept)
    ));
    assert_eq!(look(&mut c, &key).unwrap().as_deref(), Some("b"));
    let settled = c.settle_receipt_while(&r, Some(&"b".to_owned()), || false);
    assert!(matches!(settled, Ok(Settled::Released)), "{settled:?}");
    // Free, and reserved again by that request: the old reservation leaves the new one alone.
    assert_eq!(look(&mut c, &key).unwrap(), None);
    let settled = c.settle_receipt_while(&r, Some(&"b".to_owned()), || false);
    assert!(matches!(settled, Ok(Settled::Lost)), "{settled:?}");
    assert!(matches!(look(&mut c, &key), Err(Error::Rule("conflict"))));
}
