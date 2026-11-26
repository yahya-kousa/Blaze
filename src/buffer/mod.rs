pub mod search;
use ropey::{Rope, RopeSlice};
use std::ops::Range;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

#[derive(Clone, Default)]
pub struct Snapshot {
    pub rope: Rope,
    pub version: u64,
    pub state: u64,
    pub last_edit: Option<ByteDelta>,
}
impl Snapshot {
    pub fn utf16_position(&self, pos: usize) -> (usize, usize) {
        let line = self.rope.char_to_line(pos);
        (
            line,
            self.rope.char_to_utf16_cu(pos)
                - self.rope.char_to_utf16_cu(self.rope.line_to_char(line)),
        )
    }
}
#[derive(Clone, Default, Copy)]
pub struct Cursor {
    pub pos: usize,
    pub anchor: Option<usize>,
}
impl Cursor {
    pub fn selection(self) -> Range<usize> {
        let a = self.anchor.unwrap_or(self.pos);
        a.min(self.pos)..a.max(self.pos)
    }
}
#[derive(Clone)]
pub struct ByteDelta {
    pub start_byte: usize,
    pub end_byte: usize,
    pub replacement: Rope,
}
// Rope copies share unchanged subtrees, including large undo replacements.
struct History {
    rope: Rope,
    state: u64,
    cursor: Cursor,
    start: usize,
    end: usize,
    previous_end: usize,
}
#[derive(Default)]
pub struct Buffer {
    pub doc: Snapshot,
    pub cursor: Cursor,
    undo: Vec<History>,
    redo: Vec<History>,
    pub deltas: Vec<ByteDelta>,
    typing: bool,
}
impl Buffer {
    pub fn from_rope(rope: Rope) -> Self {
        Self {
            doc: Snapshot {
                rope,
                ..Default::default()
            },
            ..Default::default()
        }
    }
    pub fn break_group(&mut self) {
        self.typing = false;
    }
    pub fn replace(&mut self, range: Range<usize>, text: &str, typing: bool) {
        if range.is_empty() && text.is_empty() {
            return;
        }
        let start = self.doc.rope.char_to_byte(range.start);
        let end = self.doc.rope.char_to_byte(range.end);
        let next = start + text.len();
        let grouped = typing
            && self.typing
            && range.is_empty()
            && self.undo.last().is_some_and(|h| h.end == start);
        if grouped {
            if let Some(h) = self.undo.last_mut() {
                h.end = next;
            }
        } else {
            self.undo.push(History {
                rope: self.doc.rope.clone(),
                state: self.doc.state,
                cursor: self.cursor,
                start,
                end: next,
                previous_end: end,
            });
        }
        self.typing = typing;
        self.redo.clear();
        self.doc.rope.remove(range.clone());
        self.doc.rope.insert(range.start, text);
        self.doc.version += 1;
        self.doc.state = self.doc.version;
        self.cursor = Cursor {
            pos: range.start + text.chars().count(),
            anchor: None,
        };
        self.push_delta(ByteDelta {
            start_byte: start,
            end_byte: end,
            replacement: Rope::from_str(text),
        });
    }
    pub fn history(&mut self, redo: bool) {
        self.typing = false;
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(h) = from.pop() {
            let delta = ByteDelta {
                start_byte: h.start,
                end_byte: h.end,
                replacement: h.rope.byte_slice(h.start..h.previous_end).into(),
            };
            to.push(History {
                rope: std::mem::replace(&mut self.doc.rope, h.rope),
                state: std::mem::replace(&mut self.doc.state, h.state),
                cursor: std::mem::replace(&mut self.cursor, h.cursor),
                start: h.start,
                end: h.previous_end,
                previous_end: h.end,
            });
            self.doc.version += 1;
            self.push_delta(delta);
        }
    }
    fn push_delta(&mut self, delta: ByteDelta) {
        self.doc.last_edit = Some(delta.clone());
        self.deltas.push(delta);
    }
    pub fn line_slice_bounded(&self, line: usize, offset: usize, max: usize) -> RopeSlice<'_> {
        let s = self.doc.rope.line(line);
        s.slice(offset.min(s.len_chars())..offset.saturating_add(max).min(s.len_chars()))
    }
}
pub fn boundary(r: &Rope, pos: usize, forward: bool) -> usize {
    let byte = r.char_to_byte(pos);
    if (forward && byte == r.len_bytes()) || (!forward && byte == 0) {
        return pos;
    }
    let mut cursor = GraphemeCursor::new(byte, r.len_bytes(), true);
    let mut chunk = r.chunk_at_byte(if forward { byte } else { byte - 1 });
    loop {
        let result = if forward {
            cursor.next_boundary(chunk.0, chunk.1)
        } else {
            cursor.prev_boundary(chunk.0, chunk.1)
        };
        match result {
            Ok(Some(n)) => return r.byte_to_char(n),
            Err(GraphemeIncomplete::NextChunk) => chunk = r.chunk_at_byte(chunk.1 + chunk.0.len()),
            Err(GraphemeIncomplete::PrevChunk) => chunk = r.chunk_at_byte(chunk.1 - 1),
            Err(GraphemeIncomplete::PreContext(n)) => {
                let (s, start, ..) = r.chunk_at_byte(n - 1);
                cursor.provide_context(&s[..n - start], start);
            }
            _ => return pos,
        }
    }
}
