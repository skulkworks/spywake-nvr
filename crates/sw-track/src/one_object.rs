//! One object, one track, when the detector calls it an animal and a car at once.
//!
//! A detector may score two classes for one box: a black dog on a lead was a car and a dog in the very same box, and had a
//! track as each. The tracker keeps animals and vehicles apart, rightly: a dog in front of a car is two
//! things. But those have two boxes; nothing true was found in the same one. So before the tracker sees a run,
//! [`OneObject`] leaves one detection of each such box, of the kind its track already is.
//!
//! What it is in the end: a car never scores as an animal in its own box (none of the vehicles measured did, near or far,
//! moving or parked), so a vehicle that keeps doing so is an animal, and its track goes on as one, whichever name had the
//! better scores.

use std::collections::HashMap;

use sw_geom::{ANIMAL, BICYCLE, ClassCode, MOTORCYCLE, VEHICLE, parent};

use crate::tracker::{Detection, Place, TrackKey};

/// An animal the detector called only a vehicle at this run: it keeps the animal's track, and says nothing of its species.
/// Never a track's class.
pub(crate) const CALLED_VEHICLE: ClassCode = 300;

/// The overlap from which two boxes of one run are the same box. Two classes of one answer of the detector have equal ones.
const SAME: f32 = 0.95;
/// The overlap of a box and the place a track is expected at from which it may be that track's. A dog in front of a parked
/// car fills little of the car's box.
const THERE: f32 = 0.5;
/// The same for an animal already known to be called a car: such a box may hold what is round it too (a black dog before a
/// heap of snow). A car that passes has a track of its own nearer to its box.
const KNOWN: f32 = 0.3;
/// How long ago such an animal may have been seen for a box that is only a car's to be it. A car can't take a dog's place
/// from one run to the next, but it can drive to where one that lay still was lost, whose track waits there. The dogs measured were never unseen for more than
/// 0.7 s.
const LATELY_US: i128 = 1_500_000;
/// The part of an animal's box that lies in such a wider one when it is the animal in it.
const INSIDE: f32 = 0.8;
/// The fewest runs with an animal score in its box that make a vehicle an animal.
const RUNS: u32 = 3;
/// The least share of the scores in its box that has to be an animal's.
const SHARE: f32 = 0.05;

/// What a tracker track's box was scored as.
#[derive(Default)]
struct Both {
    /// Runs that scored an animal and a vehicle in its box, or the other than what it is.
    runs: u32,
    animal: f32,
    /// Every sighting as a vehicle counts, those before the first animal score too: hours as a car outweigh a bad minute.
    vehicle: f32,
}

/// What one run has settled so far.
#[derive(Default)]
struct Run {
    /// The tracks a box of this run was counted for: one run is one sighting, however many boxes it has there.
    counted: Vec<TrackKey>,
    /// The vehicle tracks that turned into animals.
    turned: Vec<TrackKey>,
}

impl Run {
    fn first_for(&mut self, key: TrackKey) -> bool {
        let first = !self.counted.contains(&key);
        if first {
            self.counted.push(key);
        }
        first
    }
}

/// The cars' tracks, and the animals' whose box is, or was, a vehicle's at once.
#[derive(Default)]
pub struct OneObject {
    tracks: HashMap<TrackKey, Both>,
}

/// A car, bus or truck, or a vehicle with no kind. Two-wheelers are the rider rule's.
fn is_car(class: ClassCode) -> bool {
    parent(class) == VEHICLE && class != BICYCLE && class != MOTORCYCLE
}

fn is_animal(class: ClassCode) -> bool {
    parent(class) == ANIMAL
}

impl OneObject {
    /// Forgets every track.
    pub fn reset(&mut self) {
        self.tracks.clear();
    }

    /// Leaves one detection of every box `found` both as an animal and a car, before the tracker, whose tracks are expected
    /// at `places` ([`crate::tracker::Tracker::places`]), takes them. Returns the vehicle tracks that are animals from this
    /// run on, for [`crate::tracker::Tracker::turn_to_animal`].
    pub fn settle(&mut self, places: &[Place], found: &mut Vec<Detection>) -> Vec<TrackKey> {
        self.tracks
            .retain(|key, _| places.iter().any(|p| p.key == *key));
        let mut run = Run::default();
        let mut out: Vec<Detection> = Vec::with_capacity(found.len());
        let mut settled = vec![false; found.len()];
        let mut cars: Vec<usize> = (0..found.len())
            .filter(|&i| is_car(found[i].class))
            .collect();
        cars.sort_by(|&i, &j| found[j].confidence.total_cmp(&found[i].confidence));
        // Each box with a car, surest first: a van is a car and a truck in one box, which is one answer, by the surer
        // name, with the surest animal in it. Then the animals left.
        for i in cars {
            if settled[i] {
                continue;
            }
            let car = found[i];
            let mut animal: Option<Detection> = None;
            for (d, settled) in found.iter().zip(&mut settled) {
                if *settled || d.rect.iou(car.rect) < SAME {
                    continue;
                }
                if is_animal(d.class) {
                    *settled = true;
                    if animal.is_none_or(|a| d.confidence > a.confidence) {
                        animal = Some(*d);
                    }
                } else if is_car(d.class) {
                    *settled = true;
                }
            }
            out.extend(self.one(places, car, animal, found, &mut run));
        }
        for (&d, _) in found.iter().zip(&settled).filter(|(_, done)| !**done) {
            out.push(if is_animal(d.class) {
                self.lone_animal(places, d, &mut run)
            } else {
                d
            });
        }
        *found = out;
        run.turned
    }

    /// What `car`, found with `animal` in its box or alone, is given to the tracker as; nothing when it is an animal that
    /// was `found` as one beside it.
    fn one(
        &mut self,
        places: &[Place],
        car: Detection,
        animal: Option<Detection>,
        found: &[Detection],
        run: &mut Run,
    ) -> Option<Detection> {
        let Some(place) = self.there(places, car) else {
            // Nothing is there yet: what it looks like most.
            return Some(match animal {
                Some(a) if a.confidence >= car.confidence => a,
                _ => car,
            });
        };
        let counts = run.first_for(place.key);
        if is_animal(place.class) || run.turned.contains(&place.key) {
            if let Some(animal) = animal {
                self.tracks.entry(place.key).or_default().runs += u32::from(counts);
                return Some(animal);
            }
            // An animal that was called a car before is again; any other car here is a car.
            if !self.called_a_car(&place) {
                return Some(car);
            }
            let seen = found
                .iter()
                .any(|d| is_animal(d.class) && d.rect.contained_fraction(car.rect) >= INSIDE);
            return (!seen).then_some(Detection {
                class: CALLED_VEHICLE,
                ..car
            });
        }
        // Every sighting counts, from the first, which had no track yet and counts as much as the second.
        let both = self.tracks.entry(place.key).or_insert(Both {
            vehicle: car.confidence,
            ..Both::default()
        });
        if !counts {
            return Some(car);
        }
        both.vehicle += car.confidence;
        let Some(animal) = animal else {
            return Some(car);
        };
        if both.scored(animal) {
            run.turned.push(place.key);
            Some(animal)
        } else {
            Some(car)
        }
    }

    /// What `animal`, with no car in its box, is given to the tracker as: a car's still when the track there was both
    /// before and isn't known to be an animal.
    fn lone_animal(&mut self, places: &[Place], animal: Detection, run: &mut Run) -> Detection {
        let Some(place) = self.there(places, animal) else {
            return animal;
        };
        if is_animal(place.class) || run.turned.contains(&place.key) {
            return animal;
        }
        let Some(both) = self.tracks.get_mut(&place.key).filter(|b| b.runs > 0) else {
            return animal;
        };
        if run.first_for(place.key) && both.scored(animal) {
            run.turned.push(place.key);
            animal
        } else {
            Detection {
                class: place.class,
                ..animal
            }
        }
    }

    /// Whether the track at `place`, an animal's, was called a car too and was seen just now.
    fn called_a_car(&self, place: &Place) -> bool {
        place.unseen_us <= LATELY_US && self.tracks.get(&place.key).is_some_and(|b| b.runs > 0)
    }

    /// The animal or car expected where `d` is.
    fn there(&self, places: &[Place], d: Detection) -> Option<Place> {
        places
            .iter()
            .filter(|p| is_animal(p.class) || is_car(p.class))
            .map(|p| (p.rect.iou(d.rect), p))
            .filter(|(iou, p)| {
                *iou >= if is_animal(p.class) && self.called_a_car(p) {
                    KNOWN
                } else {
                    THERE
                }
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, p)| *p)
    }
}

impl Both {
    /// Counts an animal score in a vehicle's box, and says whether it is enough.
    fn scored(&mut self, animal: Detection) -> bool {
        self.runs += 1;
        self.animal += animal.confidence;
        self.runs >= RUNS && self.animal >= SHARE * (self.animal + self.vehicle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::{Lifecycle, Report, ReportSettings};
    use crate::tracker::{Lifetime, Tracker, TrackerSettings};
    use sw_geom::Rect;
    use uuid::Uuid;

    const CAR: ClassCode = 201;
    const TRUCK: ClassCode = 205;
    const DOG: ClassCode = 303;

    fn found(x: f32, w: f32, class: ClassCode, confidence: f32) -> Detection {
        Detection {
            rect: Rect::new(x, 0.4, w, w).unwrap(),
            confidence,
            class,
        }
    }

    /// The classes each sent track had, in order, over runs a tenth of a second apart.
    fn tracks(runs: &[Vec<Detection>]) -> Vec<Vec<ClassCode>> {
        let mut tracker = Tracker::new(Lifetime::Steady, TrackerSettings::default());
        let mut report = Report::new(ReportSettings::default(), 16.0 / 9.0, vec![]);
        let mut one = OneObject::default();
        let mut ids = 0;
        let mut sent: Vec<(Uuid, Vec<ClassCode>)> = Vec::new();
        for (i, run) in runs.iter().enumerate() {
            let at_us = 1_000_000 + 100_000 * i as i64;
            let mut run = run.clone();
            report.set_animals(run.clone());
            for key in one.settle(&tracker.places(at_us), &mut run) {
                tracker.turn_to_animal(key);
            }
            let update = tracker.update(at_us, run, false);
            let out = report.step(&update, &mut || {
                ids += 1;
                Uuid::from_u128(ids)
            });
            for event in out.lifecycle {
                let (Lifecycle::Started(t)
                | Lifecycle::Confirmed(t)
                | Lifecycle::Changed(t)
                | Lifecycle::Ended(t)) = event;
                match sent.iter_mut().find(|(id, _)| *id == t.id) {
                    Some((_, classes)) if classes.last() == Some(&t.class) => {}
                    Some((_, classes)) => classes.push(t.class),
                    None => sent.push((t.id, vec![t.class])),
                }
            }
        }
        sent.into_iter().map(|(_, classes)| classes).collect()
    }

    /// One dog was tracked as a dog and as a car at the same time. The car had the stronger and the longer track.
    #[test]
    fn a_dog_that_is_also_a_car_is_one_track_and_a_dog() {
        let at = |i: usize| 0.2 + 0.005 * i as f32;
        let runs: Vec<Vec<Detection>> = (0..40)
            .map(|i| {
                let mut run = vec![found(at(i), 0.05, CAR, 0.5)];
                if i > 4 && i % 2 == 0 {
                    run.push(found(at(i), 0.05, DOG, 0.3));
                }
                run
            })
            .collect();
        assert_eq!(tracks(&runs), [[CAR, ANIMAL, DOG]]);

        // Known as a dog first, it stays the one dog, also at the runs that see only a car.
        let runs: Vec<Vec<Detection>> = (0..40)
            .map(|i| {
                let car = found(at(i), 0.05, CAR, 0.45);
                let dog = found(at(i), 0.05, DOG, 0.6);
                match i {
                    0..10 => vec![dog],
                    10..20 => vec![dog, car],
                    _ => vec![car],
                }
            })
            .collect();
        assert_eq!(tracks(&runs), [[ANIMAL, DOG]]);
    }

    #[test]
    fn a_dog_called_a_car_with_what_is_behind_it_is_still_the_dog() {
        // The same dog: for a second, the only box is a car's twice as wide, or there is one beside the dog's own.
        let runs: Vec<Vec<Detection>> = (0..40)
            .map(|i| {
                let dog = found(0.4, 0.05, DOG, 0.6);
                let heap = Detection {
                    rect: Rect::new(0.4, 0.4, 0.1, 0.055).unwrap(),
                    ..found(0.4, 0.05, CAR, 0.55)
                };
                match i {
                    0..10 => vec![dog, found(0.4, 0.05, CAR, 0.4)],
                    20..24 => vec![heap],
                    24..30 => vec![heap, dog],
                    _ => vec![dog],
                }
            })
            .collect();
        assert_eq!(tracks(&runs), [[ANIMAL, DOG]]);
    }

    #[test]
    fn a_car_where_such_a_dog_was_lost_is_a_car() {
        // A dog that lay still keeps its place for a while after it went. What is only a car there is the dog while it
        // was seen just now, and a car once it wasn't.
        let (dog, car) = (found(0.4, 0.05, DOG, 0.6), found(0.4, 0.055, CAR, 0.6));
        let place = |unseen_us| Place {
            key: TrackKey(1),
            rect: dog.rect,
            class: DOG,
            confirmed: true,
            still: true,
            unseen_us,
        };
        let mut one = OneObject::default();
        one.settle(
            &[place(100_000)],
            &mut vec![dog, Detection { class: CAR, ..dog }],
        );
        for (unseen_us, class) in [(700_000, CALLED_VEHICLE), (2_000_000, CAR)] {
            let mut run = vec![car];
            assert!(one.settle(&[place(unseen_us)], &mut run).is_empty());
            assert_eq!(run, [Detection { class, ..car }]);
        }
    }

    #[test]
    fn a_dog_in_front_of_a_car_is_two_and_a_car_stays_a_car() {
        // The dog walks past a parked car, inside its box, at times as high as half of it.
        let both: Vec<Vec<Detection>> = (0..40)
            .map(|i| {
                vec![
                    found(0.4, 0.2, CAR, 0.8),
                    found(0.35 + 0.006 * i as f32, 0.1, DOG, 0.7),
                ]
            })
            .collect();
        let mut classes = tracks(&both);
        classes.sort();
        assert_eq!(classes, [vec![ANIMAL, DOG], vec![CAR]]);

        // Two odd scores in a car's own box change nothing, and make no second track.
        let mut odd: Vec<Vec<Detection>> = (0..40)
            .map(|i| vec![found(0.2 + 0.01 * i as f32, 0.1, CAR, 0.8)])
            .collect();
        for run in &mut odd[10..12] {
            let car = run[0];
            run.push(Detection {
                class: DOG,
                confidence: 0.4,
                ..car
            });
        }
        assert_eq!(tracks(&odd), [[CAR]]);
    }

    #[test]
    fn a_van_that_is_a_car_and_a_truck_counts_once_a_run() {
        let labels = |car: f32, truck: f32, dog: f32| {
            vec![
                found(0.4, 0.2, CAR, car),
                found(0.4, 0.2, TRUCK, truck),
                found(0.4, 0.2, DOG, dog),
            ]
        };
        // New, and a dog between the two: one object, by its surest name.
        let mut run = labels(0.5, 0.3, 0.4);
        OneObject::default().settle(&[], &mut run);
        assert_eq!(run, [found(0.4, 0.2, CAR, 0.5)]);

        // Two runs with an animal score are two, not four.
        let mut runs = vec![labels(0.5, 0.4, 0.0)[..2].to_vec(); 20];
        runs[3] = labels(0.5, 0.4, 0.4);
        runs[4] = labels(0.4, 0.5, 0.4);
        assert_eq!(tracks(&runs), [[CAR]]);
    }

    #[test]
    fn a_car_seen_for_long_is_no_animal_for_a_bad_moment() {
        let mut runs = vec![vec![found(0.4, 0.2, CAR, 0.6)]; 200];
        for run in &mut runs[100..104] {
            run.push(found(0.4, 0.2, DOG, 0.2));
        }
        assert_eq!(tracks(&runs), [[CAR]]);
    }

    #[test]
    fn people_and_two_wheelers_are_left_as_they_are() {
        let mut run = vec![
            found(0.2, 0.1, sw_geom::PERSON, 0.6),
            found(0.2, 0.1, BICYCLE, 0.5),
            found(0.2, 0.1, DOG, 0.4),
        ];
        let before = run.clone();
        assert!(OneObject::default().settle(&[], &mut run).is_empty());
        assert_eq!(run, before);
    }
}
