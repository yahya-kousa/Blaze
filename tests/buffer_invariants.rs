use blaze::{
    buffer::{boundary, search, Buffer},
    editor::Editor,
};
use crossterm::event::KeyCode;
use ropey::Rope;
use unicode_segmentation::UnicodeSegmentation;
#[test]
fn graphemes_across_chunks_and_crlf() {
    let text = "a👩‍💻e\u{301}火\r\n".repeat(600);
    let r = Rope::from_str(&text);
    let mut pos = 0;
    for g in text.graphemes(true) {
        let end = pos + g.chars().count();
        assert_eq!(boundary(&r, pos, true), end);
        assert_eq!(boundary(&r, end, false), pos);
        pos = end;
    }
}
#[test]
fn selection_history_and_delta_replay() {
    let mut e = Editor::default();
    e.edit("火", None, true);
    e.edit("🔥", None, true);
    let snap = e.buffer.doc.clone();
    e.movement(KeyCode::Left, true, 1);
    e.edit("x", None, true);
    e.buffer.history(false);
    assert_eq!(e.buffer.doc.rope, snap.rope);
    assert_eq!(e.buffer.cursor.selection(), 1..2);
    e.buffer.history(false);
    assert_eq!(e.buffer.doc.rope, "");
    e.buffer.history(true);
    e.buffer.history(true);
    let mut replay = String::new();
    for d in &e.buffer.deltas {
        replay.replace_range(d.start_byte..d.end_byte, &d.replacement.to_string())
    }
    assert_eq!(replay, "火x");
    assert_eq!(snap.rope, "火🔥");
    assert_eq!(e.buffer.doc.version, 7);
}
#[test]
fn long_line_and_wrapped_multichunk_search() {
    let needle = "火".repeat(1700);
    let text = format!("{}{}z{}", "x".repeat(100_000), needle, needle);
    let b = Buffer::from_rope(Rope::from_str(&text));
    assert_eq!(b.line_slice_bounded(0, 99996, 8), "xxxx火火火火");
    let r = &b.doc.rope;
    assert_eq!(
        search::find(r, &needle, 100001, false),
        Some(101701..103401)
    );
    assert_eq!(search::find(r, &needle, 0, true), Some(101701..103401));
    assert_eq!(
        search::find(r, &needle, 103401, false),
        Some(100000..101700)
    );
}

#[test]
fn search_matches_flat_reference_for_wrapping_and_overlaps() {
    let text = "éaaaa火aabaa".repeat(1200);
    let rope = Rope::from_str(&text);
    let mut scratch = search::Search::default();
    for query in ["aa", "aabaaé", "火", "missing", "éaaaa火aabaaéaaaa火"] {
        let starts: Vec<_> = text
            .char_indices()
            .enumerate()
            .filter_map(|(index, (byte, _))| text[byte..].starts_with(query).then_some(index))
            .collect();
        for pos in [0, 1, 1000, 1023, 2027, rope.len_chars()] {
            let forward = starts.iter().find(|&&i| i >= pos).or(starts.first());
            let back = starts.iter().rev().find(|&&i| i < pos).or(starts.last());
            for (backward, expected) in [(false, forward), (true, back)] {
                assert_eq!(
                    scratch.find(&rope, query, pos, backward),
                    expected.map(|&i| i..i + query.chars().count())
                );
            }
        }
    }
}
