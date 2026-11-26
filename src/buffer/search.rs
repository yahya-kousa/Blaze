use memchr::memmem::{Finder, FinderRev};
use ropey::Rope;
use std::ops::Range;

/// Scratch storage retained by the search worker across queries.
#[derive(Default)]
pub struct Search {
    window: Vec<u8>,
}

impl Search {
    /// Find a literal, wrapping once. Matches may span any number of rope chunks.
    pub fn find(
        &mut self,
        rope: &Rope,
        query: &str,
        from: usize,
        backward: bool,
    ) -> Option<Range<usize>> {
        if query.is_empty() {
            return None;
        }
        let needle = Finder::new(query.as_bytes());
        let reverse = FinderRev::new(query.as_bytes());
        let threshold = rope.char_to_byte(from.min(rope.len_chars()));
        let mut consumed = 0;
        let mut best = None;
        let mut wrapped = None;

        self.window.clear();
        for chunk in rope.chunks() {
            let base = consumed - self.window.len();
            self.window.extend_from_slice(chunk.as_bytes());
            let bytes = self.window.as_slice();
            // These are the possible match starts below the threshold. The
            // search itself must also include the remainder of the needle.
            let split = threshold.saturating_sub(base).min(bytes.len());
            let before = &bytes[..split.saturating_add(query.len() - 1).min(bytes.len())];
            if backward {
                if let Some(i) = reverse.rfind(before).filter(|&i| i < split) {
                    best = Some(base + i);
                }
                if let Some(i) = reverse.rfind(&bytes[split..]) {
                    wrapped = Some(base + split + i);
                }
            } else {
                if let Some(i) = needle.find(&bytes[split..]) {
                    best = Some(base + split + i);
                    break;
                }
                if wrapped.is_none() {
                    wrapped = needle.find(before).filter(|&i| i < split).map(|i| base + i);
                }
            }
            consumed += chunk.len();
            let keep = bytes.len().min(query.len() - 1);
            let tail = bytes.len() - keep;
            self.window.copy_within(tail.., 0);
            self.window.truncate(keep);
        }
        best.or(wrapped)
            .map(|i| rope.byte_to_char(i)..rope.byte_to_char(i + query.len()))
    }
}

pub fn find(rope: &Rope, query: &str, from: usize, backward: bool) -> Option<Range<usize>> {
    Search::default().find(rope, query, from, backward)
}
