use memchr::memmem::Finder;
use ropey::Rope;
use std::ops::Range;

/// Find a literal, wrapping once. Matches may span any number of rope chunks.
pub fn find(rope: &Rope, query: &str, from: usize, backward: bool) -> Option<Range<usize>> {
    if query.is_empty() {
        return None;
    }
    let needle = Finder::new(query.as_bytes());
    let mut window = Vec::new();
    let mut consumed = 0;
    let threshold = rope.char_to_byte(from.min(rope.len_chars()));
    let mut best = None;
    let mut wrapped = None;
    for chunk in rope.chunks() {
        let base = consumed - window.len();
        window.extend_from_slice(chunk.as_bytes());
        let mut offset = 0;
        while let Some(hit) = needle.find(&window[offset..]) {
            let start = base + offset + hit;
            if backward {
                if start < threshold {
                    best = Some(start)
                } else {
                    wrapped = Some(start)
                }
            } else if start >= threshold {
                return Some(rope.byte_to_char(start)..rope.byte_to_char(start + query.len()));
            } else {
                wrapped.get_or_insert(start);
            }
            offset += hit + 1;
        }
        consumed += chunk.len();
        let keep = window.len().min(query.len() - 1);
        let tail = window.len() - keep;
        window.copy_within(tail.., 0);
        window.truncate(keep);
    }
    best.or(wrapped)
        .map(|i| rope.byte_to_char(i)..rope.byte_to_char(i + query.len()))
}
