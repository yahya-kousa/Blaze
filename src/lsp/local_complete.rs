use super::identifier_character;
use ropey::Rope;
use std::{collections::BTreeSet, ops::Range};

pub fn prefix(rope: &Rope, cursor: usize) -> Range<usize> {
    let start = cursor.saturating_sub(256);
    let extent = rope.slice(start..cursor);
    let word = extent
        .chars_at(extent.len_chars())
        .reversed()
        .take_while(|ch| identifier_character(*ch))
        .count();
    cursor - word..cursor
}
pub fn words(rope: &Rope, range: Range<usize>) -> Vec<String> {
    let prefix = rope.slice(range.clone()).to_string();
    if prefix.is_empty() {
        return Vec::new();
    }
    let start = range.start.saturating_sub(200_000);
    let end = rope.len_chars().min(range.end.saturating_add(200_000));
    let mut choices = BTreeSet::new();
    let mut word = String::new();
    for ch in rope.slice(start..end).chars().chain(std::iter::once(' ')) {
        if identifier_character(ch) {
            if word.len() < 1024 {
                word.push(ch);
            }
        } else {
            if word.starts_with(&prefix) && word != prefix && word.len() < 1024 {
                choices.insert(word.clone());
            }
            word.clear();
            if choices.len() >= 32 {
                break;
            }
        }
    }
    choices.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn completes_distinct_words_at_unicode_cursor() {
        let rope = Rope::from_str("έψιλον έψιλον έξω έψ");
        let range = prefix(&rope, rope.len_chars());
        assert_eq!(rope.slice(range.clone()), "έψ");
        assert_eq!(words(&rope, range), ["έψιλον"]);
    }
}
