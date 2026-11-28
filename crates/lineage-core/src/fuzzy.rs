//! Bounded typo tolerance shared by date and place hints.
//!
//! Distances are optimal-string-alignment Damerau–Levenshtein: one edit is
//! an insertion, deletion, substitution or a swap of two adjacent
//! characters (`"Febuary"`, `"Septmeber"` and `"Chicgao"` are each one edit
//! from the intended word). Matching is deliberately conservative: words
//! shorter than [`MIN_FUZZY_LEN`] never match fuzzily, the first letter must
//! be right, and the allowed number of edits grows only slowly with length.

/// Shortest word (in characters) that may match with a typo.
pub(crate) const MIN_FUZZY_LEN: usize = 4;

/// Edits tolerated in a typed word of `len` characters: none below
/// [`MIN_FUZZY_LEN`], one for 4–5 characters and two from 6 characters.
pub(crate) fn max_typos(len: usize) -> usize {
    match len {
        n if n < MIN_FUZZY_LEN => 0,
        4 | 5 => 1,
        _ => 2,
    }
}

/// Optimal-string-alignment Damerau–Levenshtein distance between `a` and
/// `b`, by characters.
pub(crate) fn distance(a: &[char], b: &[char]) -> usize {
    if a.is_empty() || b.is_empty() {
        return a.len().max(b.len());
    }
    let width = b.len() + 1;
    // Three rows: i-2, i-1 and i.
    let mut rows = vec![0usize; 3 * width];
    for (j, cell) in rows[..width].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        let (cur, prev, prev2) = (i % 3, (i + 2) % 3, (i + 1) % 3);
        rows[cur * width] = i;
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut d = (rows[prev * width + j] + 1)
                .min(rows[cur * width + j - 1] + 1)
                .min(rows[prev * width + j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(rows[prev2 * width + j - 2] + 1);
            }
            rows[cur * width + j] = d;
        }
    }
    rows[(a.len() % 3) * width + b.len()]
}

/// [`distance`] between two strings.
#[cfg(test)]
fn str_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    distance(&a, &b)
}

/// The value of the single closest candidate to `word` (both lower case)
/// within [`max_typos`], or `None` when nothing is that close or the
/// closest candidates disagree. Candidates shorter than [`MIN_FUZZY_LEN`]
/// or starting with a different letter are ignored; several candidates
/// may share a value (`"jan"`, `"january"`).
///
/// A word under six letters is stricter still: it may only drop one
/// letter (`"aprl"`, `"circ"`) or swap two adjacent ones (`"juen"`,
/// `"abotu"`), so real words one substitution away (`"junk"`, `"jury"`,
/// `"match"`) are not taken for `june`, `july` or `march`.
pub(crate) fn unique_best<'a, T: Copy + PartialEq>(
    word: &str,
    candidates: impl IntoIterator<Item = (&'a str, T)>,
) -> Option<T> {
    let word: Vec<char> = word.chars().collect();
    let budget = max_typos(word.len());
    if budget == 0 {
        return None;
    }
    let mut best: Option<(usize, T, bool)> = None;
    for (candidate, value) in candidates {
        let candidate: Vec<char> = candidate.chars().collect();
        if candidate.len() < MIN_FUZZY_LEN || candidate[0] != word[0] {
            continue;
        }
        let d = distance(&word, &candidate);
        if d > budget || (word.len() < 6 && !dropped_or_swapped(&word, &candidate, d)) {
            continue;
        }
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
        let words = [("june", 6), ("july", 7), ("jun", 6), ("march", 3)];
        assert_eq!(unique_best("juen", words), Some(6), "swap");
        assert_eq!(unique_best("mrch", words), Some(3), "dropped letter");
        assert_eq!(unique_best("juny", words), None, "june and july tie");
        assert_eq!(unique_best("jun", words), None, "too short");
        assert_eq!(unique_best("marhc", words), Some(3));
        assert_eq!(unique_best("narch", words), None, "first letter differs");
        assert_eq!(unique_best("mxyzh", words), None, "too far");
        // Short words: no substitutions or extra letters.
        assert_eq!(unique_best("junk", words), None);
        assert_eq!(unique_best("jury", words), None);
        assert_eq!(unique_best("match", words), None);
        assert_eq!(unique_best("junee", words), None);
        // From six letters any two edits are allowed.
        let long = [("september", 9), ("november", 11)];
        assert_eq!(unique_best("septmeber", long), Some(9));
        assert_eq!(unique_best("sebtembr", long), Some(9), "two edits");
        assert_eq!(unique_best("novmbr", long), Some(11));
        // Ties between candidates with the same value are not ambiguous.
        assert_eq!(unique_best("abdc", [("abcd", 1), ("abcde", 1)]), Some(1));
    }
}
