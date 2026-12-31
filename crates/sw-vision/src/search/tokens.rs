//! SigLIP 2's tokenizer: a word list in which every piece has the rank at which its two halves may be joined, written by
//! `tools/models/search/build.py` from the model's own `tokenizer.json`.

use crate::VisionError;
use std::collections::HashMap;
use std::path::Path;

/// How many token numbers the model takes for a line.
pub const TOKENS: usize = 64;
/// The number the first single-byte token has; the other 255 follow it.
const FIRST_BYTE: u32 = 217;
/// The token that ends a line.
const END: u32 = 1;
/// The rank of a piece that is never made by joining.
const NO_RANK: u32 = u32::MAX;
/// A space, as the word list writes it.
const SPACE: &str = "\u{2581}";

/// The word list: each piece's number and rank.
pub struct Tokens(HashMap<Box<str>, (u32, u32)>);

impl Tokens {
    /// Reads a package's `words.table`.
    pub fn read(path: &Path) -> Result<Tokens, VisionError> {
        let data = std::fs::read(path)
            .map_err(|err| VisionError::BadPackage(format!("reading the word list: {err}")))?;
        Tokens::parse(&data)
            .ok_or_else(|| VisionError::BadPackage("the word list is damaged".into()))
    }

    /// Each entry is the piece's number and rank (`u32`, little-endian), its length in bytes and its bytes.
    fn parse(data: &[u8]) -> Option<Tokens> {
        let mut rest = data;
        let mut map = HashMap::with_capacity(data.len() / 16);
        while !rest.is_empty() {
            let (number, tail) = rest.split_first_chunk::<4>()?;
            let (rank, tail) = tail.split_first_chunk::<4>()?;
            let (length, tail) = tail.split_first()?;
            let (piece, tail) = tail.split_at_checked(usize::from(*length))?;
            let entry = (u32::from_le_bytes(*number), u32::from_le_bytes(*rank));
            map.insert(std::str::from_utf8(piece).ok()?.into(), entry);
            rest = tail;
        }
        Some(Tokens(map))
    }

    /// The token numbers of `line`, cut to [`TOKENS`] with the end token kept and filled up with zeros.
    ///
    /// The line is put in lower case. Then the two neighbours whose join has the lowest rank are joined, the leftmost
    /// first, until no neighbours make a piece. A character the list doesn't have becomes its bytes.
    pub fn encode(&self, line: &str) -> [u32; TOKENS] {
        let line = line.to_lowercase().replace(' ', SPACE);
        // Where each piece starts, and the end.
        let mut at: Vec<usize> = line
            .char_indices()
            .map(|(k, _)| k)
            .chain([line.len()])
            .collect();
        loop {
            let best = at
                .windows(3)
                .enumerate()
                .filter_map(|(k, w)| Some((self.0.get(line.get(w[0]..w[2])?)?.1, k)))
                .filter(|(rank, _)| *rank != NO_RANK)
                .min();
            let Some((_, k)) = best else { break };
            at.remove(k + 1);
        }
        let mut numbers = Vec::with_capacity(TOKENS);
        for piece in at.windows(2).filter_map(|w| line.get(w[0]..w[1])) {
            match self.0.get(piece) {
                Some((number, _)) => numbers.push(*number),
                None => numbers.extend(piece.bytes().map(|b| FIRST_BYTE + u32::from(b))),
            }
        }
        let mut out = [0; TOKENS];
        for (to, number) in out
            .iter_mut()
            .zip(numbers.into_iter().take(TOKENS - 1).chain([END]))
        {
            *to = number;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 40 lines in several languages, against the numbers the model's own tokenizer gives them
    /// (`tools/models/search/lines.py`, which also cut the word list down to the pieces these lines can touch).
    #[test]
    fn forty_lines_get_the_references_numbers() {
        let tokens = Tokens::parse(include_bytes!("tokens.table")).unwrap();
        let mut lines = 0;
        for row in include_str!("tokens.tsv").lines() {
            let (line, numbers) = row.split_once('\t').unwrap();
            let line: String = serde_json::from_str(line).unwrap();
            let numbers: Vec<u32> = numbers.split(' ').map(|n| n.parse().unwrap()).collect();
            assert_eq!(tokens.encode(&line)[..], numbers[..], "{line:?}");
            lines += 1;
        }
        assert_eq!(lines, 40);
        assert!(Tokens::parse(b"cut short").is_none());
    }
}
