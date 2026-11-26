mod themes;

use crate::{buffer::Snapshot, render::style::Color};
use ropey::Rope;
use std::{ops::Range, path::Path};
use streaming_iterator::StreamingIterator;
use tree_sitter::{InputEdit, Language, Node, Parser, Point, Query, QueryCursor, Tree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Grammar {
    Rust,
    C,
    Cpp,
    Python,
}
impl Grammar {
    pub fn for_path(path: &Path) -> Option<Self> {
        Some(match path.extension()?.to_str()? {
            "rs" => Self::Rust,
            "c" | "h" => Self::C,
            "cpp" | "cc" | "cxx" | "hpp" | "hh" => Self::Cpp,
            "py" | "pyi" => Self::Python,
            _ => return None,
        })
    }
    pub fn server(self) -> (&'static str, &'static str, &'static [&'static str]) {
        match self {
            Self::Rust => ("rust", "rust-analyzer", &[]),
            Self::C => ("c", "clangd", &[]),
            Self::Cpp => ("cpp", "clangd", &[]),
            Self::Python => ("python", "pyright-langserver", &["--stdio"]),
        }
    }
    fn syntax(self) -> (Language, String) {
        match self {
            Self::Rust => (
                tree_sitter_rust::LANGUAGE.into(),
                tree_sitter_rust::HIGHLIGHTS_QUERY.into(),
            ),
            Self::C => (
                tree_sitter_c::LANGUAGE.into(),
                tree_sitter_c::HIGHLIGHT_QUERY.into(),
            ),
            Self::Cpp => (
                tree_sitter_cpp::LANGUAGE.into(),
                format!(
                    "{}\n{}",
                    tree_sitter_c::HIGHLIGHT_QUERY,
                    tree_sitter_cpp::HIGHLIGHT_QUERY
                ),
            ),
            Self::Python => (
                tree_sitter_python::LANGUAGE.into(),
                tree_sitter_python::HIGHLIGHTS_QUERY.into(),
            ),
        }
    }
}

type Spans = Vec<(Range<usize>, Color)>;
pub struct Highlight {
    pub lines: Range<usize>,
    pub version: u64,
    pub spans: Vec<Spans>,
}
pub struct Syntax {
    parser: Parser,
    query: Query,
    previous: Option<(Snapshot, Tree)>,
}
impl Syntax {
    pub fn new(grammar: Grammar) -> Option<Self> {
        let (language, pattern) = grammar.syntax();
        let mut parser = Parser::new();
        parser.set_language(&language).ok()?;
        let query = Query::new(&language, &pattern).ok()?;
        Some(Self {
            parser,
            query,
            previous: None,
        })
    }
    pub fn highlight(&mut self, doc: Snapshot, lines: Range<usize>) -> Option<Highlight> {
        let rope = &doc.rope;
        if self
            .previous
            .as_ref()
            .is_none_or(|(old, _)| old.version != doc.version)
        {
            let old_tree = self.previous.take().and_then(|(old, mut tree)| {
                let edit = doc
                    .last_edit
                    .as_ref()
                    .filter(|_| old.version + 1 == doc.version)?;
                let new_end = edit.start_byte + edit.replacement.len_bytes();
                tree.edit(&InputEdit {
                    start_byte: edit.start_byte,
                    old_end_byte: edit.end_byte,
                    new_end_byte: new_end,
                    start_position: point(&old.rope, edit.start_byte),
                    old_end_position: point(&old.rope, edit.end_byte),
                    new_end_position: point(rope, new_end),
                });
                Some(tree)
            });
            let tree = self.parser.parse_with(
                &mut |offset, _| {
                    let (chunk, start, ..) = rope.chunk_at_byte(offset);
                    &chunk.as_bytes()[offset - start..]
                },
                old_tree.as_ref(),
            )?;
            self.previous = Some((doc.clone(), tree));
        }
        let (_, tree) = self.previous.as_ref()?;
        let lines = lines.start.min(rope.len_lines())..lines.end.min(rope.len_lines());
        let mut cursor = QueryCursor::new();
        let start_byte = rope.line_to_byte(lines.start);
        let end_byte = rope.line_to_byte(lines.end);
        cursor.set_byte_range(start_byte..end_byte);
        let mut spans = vec![Vec::new(); lines.len()];
        let mut matches = cursor.matches(&self.query, tree.root_node(), |node: Node| {
            rope.byte_slice(node.byte_range())
                .chunks()
                .map(str::as_bytes)
        });
        while let Some(found) = matches.next() {
            for cap in found.captures {
                let bytes = cap.node.byte_range();
                let color = themes::color(self.query.capture_names()[cap.index as usize]);
                if bytes.start >= end_byte || bytes.end <= start_byte || color == Color::Reset {
                    continue;
                }
                let first = rope.byte_to_line(bytes.start).max(lines.start);
                let end = rope
                    .byte_to_line(bytes.end)
                    .saturating_add(1)
                    .min(lines.end);
                for line in first..end {
                    let row = &mut spans[line - lines.start];
                    if row.len() >= 512 {
                        continue;
                    }
                    let start = bytes.start.max(rope.line_to_byte(line));
                    let end = bytes.end.min(rope.line_to_byte(line + 1));
                    if start < end {
                        row.push((rope.byte_to_char(start)..rope.byte_to_char(end), color));
                    }
                }
            }
        }
        for row in &mut spans {
            row.sort_by_key(|(range, _)| (range.start, std::cmp::Reverse(range.end)));
        }
        Some(Highlight {
            lines,
            version: doc.version,
            spans,
        })
    }
}
fn point(rope: &Rope, byte: usize) -> Point {
    let row = rope.byte_to_line(byte);
    Point::new(row, byte - rope.line_to_byte(row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::Buffer;

    #[test]
    fn grammar_queries_compile_and_highlight_viewport() {
        for (grammar, code) in [
            (Grammar::Rust, "fn main() {}"),
            (Grammar::C, "int main() {}"),
            (Grammar::Cpp, "class Thing {};"),
            (Grammar::Python, "def main(): pass"),
        ] {
            let mut syntax = Syntax::new(grammar).expect("valid highlight query");
            let mut buffer = Buffer::from_rope(Rope::from_str(&format!("\n{code}\n{code}\n")));
            let first = syntax.highlight(buffer.doc.clone(), 1..2).unwrap();
            assert_eq!(first.lines, 1..2);
            assert!(!first.spans[0].is_empty(), "{grammar:?}");
            buffer.replace(0..0, "\n", false);
            let edited = syntax.highlight(buffer.doc.clone(), 2..3).unwrap();
            assert_eq!(edited.version, 1);
            assert_eq!(edited.spans[0][0].0.start, first.spans[0][0].0.start + 1);
        }
    }
}
