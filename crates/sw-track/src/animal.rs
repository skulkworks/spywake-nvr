//! What an animal is called: [`ANIMAL`] until the detector's scores over the visit say one species clearly enough, and
//! again when the rest of the visit says otherwise.
//!
//! A detector knows a few species and gives every animal one of them: a deer was Bird, Dog and Cat within one visit, each
//! with scores as high as a real dog's (30 December 2026). What tells them apart is what else it scored in the same box: a
//! dog is a dog and little more, a deer is a bit of everything. So all the animal scores in the track's box count, at every
//! sighting.

use sw_geom::{ANIMAL, ClassCode, parent};

use crate::one_object::CALLED_VEHICLE;
use crate::tracker::Detection;

/// The share of all the animal scores so far a species needs to become the name.
const SURE: f32 = 0.75;
/// The share below which it no longer is: well under [`SURE`], so a name doesn't come and go.
const UNSURE: f32 = 0.6;
/// A score that counts against every species from the start, so one or two good sightings are not enough.
const DOUBT: f32 = 0.5;
/// The fewest sightings that give a name.
const SIGHTINGS: u32 = 3;
/// Sightings without a name after which more of them a second won't bring one: a name goes by shares, which are the same
/// however often the animal is looked at, and by now [`DOUBT`] is a small part of them.
const NAMELESS: u32 = 20;
/// How much two boxes of one run must overlap to be the detector's scores for one thing.
const SAME_BOX: f32 = 0.8;

/// The scores an animal has had, and the name they give it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct AnimalName {
    /// The sum of the scores of each class, the highest of a class at each sighting.
    scores: Vec<(ClassCode, f32)>,
    sightings: u32,
    name: Option<ClassCode>,
}

impl AnimalName {
    /// Counts a sighting: the box the track took, `own`, and with it every animal score of `run` in the same box. Nothing
    /// is counted when it was no animal's box, or a vehicle's only ([`CALLED_VEHICLE`]).
    pub(crate) fn saw(&mut self, own: Detection, run: &[Detection]) {
        let mut here = Vec::new();
        if parent(own.class) == ANIMAL && own.class != CALLED_VEHICLE {
            here.push((own.class, own.confidence));
        }
        for d in run {
            if parent(d.class) != ANIMAL || d.rect.iou(own.rect) < SAME_BOX {
                continue;
            }
            match here.iter_mut().find(|(class, _)| *class == d.class) {
                Some((_, best)) => *best = best.max(d.confidence),
                None => here.push((d.class, d.confidence)),
            }
        }
        if here.is_empty() {
            return;
        }
        for (class, score) in here {
            let score = if score.is_finite() {
                score.max(0.0)
            } else {
                0.0
            };
            match self.scores.iter_mut().find(|(known, _)| *known == class) {
                Some((_, sum)) => *sum += score,
                None => self.scores.push((class, score)),
            }
        }
        self.sightings = self.sightings.saturating_add(1);
        self.decide();
    }

    fn decide(&mut self) {
        let all: f32 = self.scores.iter().map(|(_, sum)| sum).sum();
        if let Some(name) = self.name
            && self.sum(name) < UNSURE * all
        {
            self.name = None;
        }
        if self.name.is_none() && self.sightings >= SIGHTINGS {
            self.name = self
                .scores
                .iter()
                .find(|(class, sum)| *class != ANIMAL && *sum >= SURE * (all + DOUBT))
                .map(|(class, _)| *class);
        }
    }

    fn sum(&self, class: ClassCode) -> f32 {
        self.scores
            .iter()
            .find(|(known, _)| *known == class)
            .map_or(0.0, |(_, sum)| *sum)
    }

    /// Whether what was seen in the box so far leaves the name of a track of class `of` open: an animal with no species yet
    /// that hasn't been seen for long, or anything else scored as an animal too.
    pub(crate) fn open(&self, of: ClassCode) -> bool {
        if parent(of) == ANIMAL {
            self.name.is_none() && self.sightings < NAMELESS
        } else {
            self.sightings > 0
        }
    }

    /// The species, or [`ANIMAL`] while it isn't sure.
    pub(crate) fn class(&self) -> ClassCode {
        self.name.unwrap_or(ANIMAL)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_geom::Rect;

    const BIRD: ClassCode = 301;
    const CAT: ClassCode = 302;
    const DOG: ClassCode = 303;

    /// The names after each sighting, given as the scores in the track's box, the highest first.
    fn names(sightings: &[&[(ClassCode, f32)]]) -> Vec<ClassCode> {
        let rect = Rect::new(0.4, 0.4, 0.1, 0.1).unwrap();
        let mut name = AnimalName::default();
        sightings
            .iter()
            .map(|scores| {
                let run: Vec<Detection> = scores
                    .iter()
                    .map(|&(class, confidence)| Detection {
                        rect,
                        confidence,
                        class,
                    })
                    .collect();
                name.saw(run[0], &run);
                name.class()
            })
            .collect()
    }

    /// An animal that is a cat at one moment and a bird at the next is no more than an animal.
    #[test]
    fn a_deer_that_is_dog_bird_and_cat_in_turn_stays_an_animal() {
        let deer: [&[(ClassCode, f32)]; 6] = [
            &[(DOG, 0.6), (ANIMAL, 0.4), (CAT, 0.2)],
            &[(BIRD, 0.8), (DOG, 0.3)],
            &[(CAT, 0.7), (DOG, 0.4), (ANIMAL, 0.2)],
            &[(ANIMAL, 0.5), (DOG, 0.4)],
            &[(DOG, 0.7), (BIRD, 0.4)],
            &[(DOG, 0.6), (ANIMAL, 0.5)],
        ];
        assert_eq!(names(&deer), [ANIMAL; 6]);
    }

    #[test]
    fn a_label_that_never_changes_is_no_name_while_other_species_score_in_the_same_box() {
        // A deer seen from behind on 30 December 2026: Dog at all 13 sightings, but never Dog alone.
        let deer: &[(ClassCode, f32)] = &[(DOG, 0.35), (ANIMAL, 0.2), (304, 0.18), (CAT, 0.11)];
        assert_eq!(names(&[deer; 13]), [ANIMAL; 13]);
    }

    #[test]
    fn a_steady_dog_is_a_dog_from_the_third_sighting_and_stays_one() {
        let dog: &[(ClassCode, f32)] = &[(DOG, 0.8)];
        let odd: &[(ClassCode, f32)] = &[(CAT, 0.5), (DOG, 0.4)];
        let seen = [dog, dog, dog, dog, odd, dog, odd, dog];
        assert_eq!(names(&seen), [ANIMAL, ANIMAL, DOG, DOG, DOG, DOG, DOG, DOG]);
    }

    #[test]
    fn a_faint_or_short_sighting_needs_more_than_the_label() {
        assert_eq!(names(&[&[(BIRD, 0.9)][..]; 2]), [ANIMAL; 2]);
        let faint = names(&[&[(DOG, 0.3)][..]; 6]);
        assert_eq!(faint, [ANIMAL, ANIMAL, ANIMAL, ANIMAL, DOG, DOG]);
    }

    #[test]
    fn a_name_the_rest_of_the_visit_contradicts_goes_and_does_not_flicker() {
        let dog: &[(ClassCode, f32)] = &[(DOG, 0.7)];
        let deer: &[(ClassCode, f32)] = &[(ANIMAL, 0.8), (DOG, 0.3)];
        let mut seen = vec![dog; 4];
        seen.extend([deer; 20]);
        let names = names(&seen);
        assert_eq!((names[3], names[23]), (DOG, ANIMAL));
        assert_eq!(names.windows(2).filter(|w| w[0] != w[1]).count(), 2);
    }

    #[test]
    fn another_animal_in_the_picture_says_nothing_about_this_one() {
        let at = |x: f32, class| Detection {
            rect: Rect::new(x, 0.4, 0.1, 0.1).unwrap(),
            confidence: 0.7,
            class,
        };
        let mut name = AnimalName::default();
        for _ in 0..3 {
            name.saw(at(0.2, DOG), &[at(0.2, DOG), at(0.6, CAT), at(0.27, BIRD)]);
        }
        assert_eq!(name.class(), DOG);
    }
}
