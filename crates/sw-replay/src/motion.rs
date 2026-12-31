//! Plain motion under a mask.

use sw_geom::CellMask;

use crate::Verdict;

/// Cells of the motion grid along each side of one of the stored grid's squares.
const STEP: u16 = 4;

/// What masking `added` (the motion grid's cells that weren't masked that day) does to a motion event with the stored grid
/// `squares`: gone when all of where it moved is masked now, there as before when none of it is, and not known between.
pub fn motion_under(squares: &CellMask, added: &CellMask) -> Verdict {
    let (mut hidden, mut open) = (false, false);
    for row in 0..squares.rows() {
        for col in (0..squares.cols()).filter(|&col| squares.get(col, row)) {
            for y in (row * STEP..(row + 1) * STEP).take_while(|&y| y < added.rows()) {
                for x in (col * STEP..(col + 1) * STEP).take_while(|&x| x < added.cols()) {
                    if added.get(x, y) {
                        hidden = true;
                    } else {
                        open = true;
                    }
                }
            }
        }
    }
    match (hidden, open) {
        (true, false) => Verdict::Goes,
        (false, _) => Verdict::Stays,
        (true, true) => Verdict::Unsure,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn motion_goes_only_when_all_of_it_is_masked() {
        let mut squares = CellMask::empty(20, 12);
        squares.set(2, 11, true);
        squares.set(3, 11, true);
        let mut added = CellMask::empty(80, 45);
        assert_eq!(motion_under(&squares, &added), Verdict::Stays);
        // The last row of squares has one row of cells.
        (8..12).for_each(|x| added.set(x, 44, true));
        assert_eq!(motion_under(&squares, &added), Verdict::Unsure);
        (12..16).for_each(|x| added.set(x, 44, true));
        assert_eq!(motion_under(&squares, &added), Verdict::Goes);
    }
}
