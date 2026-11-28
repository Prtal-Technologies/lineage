//! Bounded typo tolerance shared by date and place hints.
//!
//! Distances are optimal-string-alignment Damerau–Levenshtein: one edit is
//! an insertion, deletion, substitution or a swap of two adjacent
//! characters (`"Febuary"`, `"Septmeber"` and `"Chicgao"` are each one edit
//! from the intended word). Matching is deliberately conservative: words
//! shorter than [`MIN_FUZZY_LEN`] or longer than [`MAX_FUZZY_LEN`] never
//! match fuzzily, the allowed number of edits grows only slowly with
//! length, and every comparison gives up as soon as it exceeds its budget,
//! so long pasted text costs next to nothing.

/// Shortest word (in characters) that may match with a typo.
pub(crate) const MIN_FUZZY_LEN: usize = 4;

/// Longest word (in characters) that is compared fuzzily at all.
pub(crate) const MAX_FUZZY_LEN: usize = 32;

/// Shortest word whose first letter may itself be the typo
/// (`"ebruary"`, `"hicgao"`).
pub(crate) const FIRST_LETTER_TYPO_LEN: usize = 6;

/// Edits tolerated in a typed word of `len` characters: none below
/// [`MIN_FUZZY_LEN`] or above [`MAX_FUZZY_LEN`], one for 4–5 characters
/// and two from 6 characters.
pub(crate) fn max_typos(len: usize) -> usize {
    match len {
        n if !(MIN_FUZZY_LEN..=MAX_FUZZY_LEN).contains(&n) => 0,
        4 | 5 => 1,
        _ => 2,
    }
}

/// How much a typo may be corrected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tolerance {
    /// Rewriting text without asking (auto-format on blur): only one
    /// dropped letter or one swap of adjacent letters, with the first
    /// letter right (`"febuary"`, `"septmeber"`), never an extra or
    /// substituted letter (`"augusts"`, `"junk"`).
    Fix,
    /// Offering a suggestion the user may ignore: up to [`max_typos`]
    /// edits; from [`FIRST_LETTER_TYPO_LEN`] letters any edits, or a
    /// mistyped first letter as the only typo (`"ebruary"`); below that
    /// only a dropped letter or a swap with the first letter right.
    Suggest,
}

/// Optimal-string-alignment Damerau–Levenshtein distance between `a` and
/// `b`, by characters, or `None` when it exceeds `max` (or either side is
/// longer than [`MAX_FUZZY_LEN`]). Gives up early: on a length difference
/// above `max`, and once two consecutive rows exceed `max` everywhere.
pub(crate) fn distance_within(a: &[char], b: &[char], max: usize) -> Option<usize> {
    if a.len() > MAX_FUZZY_LEN || b.len() > MAX_FUZZY_LEN || a.len().abs_diff(b.len()) > max {
        return None;
    }
    if a.is_empty() || b.is_empty() {
        return Some(a.len().max(b.len()));
    }
    let width = b.len() + 1;
    // Three rows: i-2, i-1 and i.
    let mut rows = vec![0usize; 3 * width];
    for (j, cell) in rows[..width].iter_mut().enumerate() {
        *cell = j;
    }
    let mut prev_row_over = false;
    for i in 1..=a.len() {
        let (cur, prev, prev2) = (i % 3, (i + 2) % 3, (i + 1) % 3);
        rows[cur * width] = i;
        let mut row_min = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut d = (rows[prev * width + j] + 1)
                .min(rows[cur * width + j - 1] + 1)
                .min(rows[prev * width + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(rows[prev2 * width + j - 2] + 1);
            }
            rows[cur * width + j] = d;
            row_min = row_min.min(d);
        }
        // Each later cell derives from the two rows above it plus at
        // least zero, so two rows over budget mean the result is too.
        let row_over = row_min > max;
        if row_over && prev_row_over {
            return None;
        }
        prev_row_over = row_over;
    }
    Some(rows[(a.len() % 3) * width + b.len()]).filter(|&d| d <= max)
}

/// The edits between `word` and `candidate` if `tolerance` accepts them.
pub(crate) fn typos(word: &[char], candidate: &[char], tolerance: Tolerance) -> Option<usize> {
    let budget = match tolerance {
        Tolerance::Fix => max_typos(word.len()).min(1),
        Tolerance::Suggest => max_typos(word.len()),
    };
    if budget == 0 || candidate.len() < MIN_FUZZY_LEN {
        return None;
    }
    let loose = tolerance == Tolerance::Suggest && word.len() >= FIRST_LETTER_TYPO_LEN;
    if !loose && word.first() != candidate.first() {
        return None;
    }
    let d = distance_within(word, candidate, budget)?;
    if word.first() != candidate.first() {
        // A mistyped first letter must be the only typo: "ebruary", but
        // not "easter" for "after".
        return (d == 1).then_some(d);
    }
    (loose || dropped_or_swapped(word, candidate, d)).then_some(d)
}

/// The value of the single closest candidate to `word` (both lower case)
/// that `tolerance` accepts (see [`typos`]), or `None` when nothing is
/// that close or the closest candidates disagree. Candidates shorter than
/// [`MIN_FUZZY_LEN`] are ignored; several candidates may share a value
/// (`"jan"`, `"january"`).
pub(crate) fn unique_best<'a, T: Copy + PartialEq>(
    word: &str,
    candidates: impl IntoIterator<Item = (&'a str, T)>,
    tolerance: Tolerance,
) -> Option<T> {
    // Bytes bound characters from above: skip collecting huge input.
    if word.len() > 4 * MAX_FUZZY_LEN {
        return None;
    }
    let word: Vec<char> = word.chars().collect();
    let mut best: Option<(usize, T, bool)> = None;
    for (candidate, value) in candidates {
        let candidate: Vec<char> = candidate.chars().collect();
        let Some(d) = typos(&word, &candidate, tolerance) else {
            continue;
        };
        best = match best {
            Some((bd, _, _)) if d < bd => Some((d, value, true)),
            None => Some((d, value, true)),
            Some((bd, bv, unique)) if d == bd => Some((bd, bv, unique && bv == value)),
            keep => keep,
        };
    }
    match best {
        Some((_, value, true)) => Some(value),
        _ => None,
    }
}

/// True when `word`, at `d` edits from `candidate`, is `candidate` with
/// one letter dropped or two adjacent letters swapped (or is equal).
fn dropped_or_swapped(word: &[char], candidate: &[char], d: usize) -> bool {
    match (d, candidate.len().checked_sub(word.len())) {
        (0, _) => true,
        (1, Some(1)) => true,
        (1, Some(0)) => {
            // A substitution changes the letters; a swap only their order.
            let (mut a, mut b) = (word.to_vec(), candidate.to_vec());
            a.sort_unstable();
            b.sort_unstable();
            a == b
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chars(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    fn str_distance(a: &str, b: &str) -> usize {
        distance_within(&chars(a), &chars(b), MAX_FUZZY_LEN).unwrap()
    }

    #[test]
    fn distance_counts_adjacent_swaps_as_one_edit() {
        assert_eq!(str_distance("", ""), 0);
        assert_eq!(str_distance("abc", ""), 3);
        assert_eq!(str_distance("", "ab"), 2);
        assert_eq!(str_distance("february", "february"), 0);
        assert_eq!(str_distance("febuary", "february"), 1, "deletion");
        assert_eq!(str_distance("februayr", "february"), 1, "swap");
        assert_eq!(str_distance("septmeber", "september"), 1, "swap");
        assert_eq!(str_distance("chicgao", "chicago"), 1, "swap");
        assert_eq!(str_distance("illnois", "illinois"), 1, "deletion");
        assert_eq!(str_distance("kitten", "sitting"), 3);
        assert_eq!(str_distance("ca", "abc"), 3, "OSA: no edit of a swap");
        assert_eq!(str_distance("zürich", "zurich"), 1, "by characters");
    }

    #[test]
    fn bounded_distance_gives_up_early_and_rejects_oversized_words() {
        let d = |a: &str, b: &str, max| distance_within(&chars(a), &chars(b), max);
        assert_eq!(d("chicgao", "chicago", 1), Some(1));
        assert_eq!(d("kitten", "sitting", 2), None, "3 > 2");
        assert_eq!(d("kitten", "sitting", 3), Some(3));
        assert_eq!(d("abcdefgh", "abc", 2), None, "length difference");
        assert_eq!(d("xxxxxxxx", "chicagoo", 2), None, "rows over budget");
        // The early exit never loses a match within budget.
        assert_eq!(d("abcdefgh", "bacdefhg", 2), Some(2));
        assert_eq!(d("xbcdefgh", "abcdefgy", 2), Some(2));
        // Exact text at the cap still compares; longer never does.
        let at_cap = "a".repeat(MAX_FUZZY_LEN);
        assert_eq!(d(&at_cap, &at_cap, 2), Some(0));
        let over = "a".repeat(MAX_FUZZY_LEN + 1);
        assert_eq!(d(&over, &over, 2), None);
        assert_eq!(max_typos(MAX_FUZZY_LEN + 1), 0);
        let pasted = "february ".repeat(10_000);
        assert_eq!(
            unique_best(&pasted, [("february", 2)], Tolerance::Suggest),
            None
        );
    }

    #[test]
    fn typo_budget_grows_with_length() {
        assert_eq!(max_typos(0), 0);
        assert_eq!(max_typos(3), 0);
        assert_eq!(max_typos(4), 1);
        assert_eq!(max_typos(5), 1);
        assert_eq!(max_typos(6), 2);
        assert_eq!(max_typos(12), 2);
    }

    #[test]
    fn unique_best_requires_one_clear_winner() {
        use Tolerance::{Fix, Suggest};
        let words = [("june", 6), ("july", 7), ("jun", 6), ("march", 3)];
        for t in [Fix, Suggest] {
            assert_eq!(unique_best("juen", words, t), Some(6), "swap");
            assert_eq!(unique_best("mrch", words, t), Some(3), "dropped letter");
            assert_eq!(unique_best("marhc", words, t), Some(3));
            assert_eq!(unique_best("juny", words, t), None, "june and july tie");
            assert_eq!(unique_best("jun", words, t), None, "too short");
            assert_eq!(unique_best("narch", words, t), None, "first letter");
            assert_eq!(unique_best("mxyzh", words, t), None, "too far");
            // Short words: no substitutions or extra letters.
            assert_eq!(unique_best("junk", words, t), None);
            assert_eq!(unique_best("jury", words, t), None);
            assert_eq!(unique_best("match", words, t), None);
            assert_eq!(unique_best("junee", words, t), None);
        }
        // Ties between candidates with the same value are not ambiguous.
        assert_eq!(
            unique_best("abdc", [("abcd", 1), ("abcde", 1)], Fix),
            Some(1)
        );
    }

    #[test]
    fn fixing_is_stricter_than_suggesting() {
        use Tolerance::{Fix, Suggest};
        let long = [("august", 8), ("september", 9), ("november", 11)];
        for (word, fix, suggest) in [
            ("septmeber", Some(9), Some(9)),
            ("setpember", Some(9), Some(9)),
            ("novmber", Some(11), Some(11)),
            // An extra or substituted letter is only suggested.
            ("augusts", None, Some(8)),
            ("auguat", None, Some(8)),
            // Two edits are only suggested.
            ("sebtembr", None, Some(9)),
            ("novmbr", None, Some(11)),
            // A wrong first letter on a long word is only suggested.
            ("eptember", None, Some(9)),
            ("xeptember", None, Some(9)),
            ("ugust", None, None),
            // A wrong first letter plus another typo is too much.
            ("eptembre", None, None),
            ("easter", None, None),
        ] {
            assert_eq!(unique_best(word, long, Fix), fix, "{word} fix");
            assert_eq!(unique_best(word, long, Suggest), suggest, "{word} suggest");
        }
    }
}
