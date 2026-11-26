use blaze::{
    backend::DirectoryListing,
    render::{
        screen::Screen,
        style::{Color, Modifiers, Style},
    },
};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};
use unicode_width::UnicodeWidthChar;

pub struct Node {
    pub path: PathBuf,
    pub name: OsString,
    pub directory: bool,
    pub expanded: bool,
    depth: usize,
}

#[derive(Default)]
pub struct Browser {
    pub root: Option<PathBuf>,
    pub visible: bool,
    pub nodes: Vec<Node>,
    pub selected: usize,
    pub expanding: Option<usize>,
    top: usize,
}

impl Browser {
    pub fn selected(&self) -> Option<&Node> {
        self.nodes.get(self.selected)
    }

    pub fn load(&mut self, listing: DirectoryListing) {
        let parent = self.expanding.take();
        let (start, depth) = if let Some(index) = parent {
            self.nodes[index].expanded = true;
            (index + 1, self.nodes[index].depth + 1)
        } else {
            self.root = Some(listing.path.clone());
            self.nodes.clear();
            self.top = 0;
            (0, 0)
        };
        let empty = listing.entries.is_empty();
        let children = listing.entries.into_iter().map(|(name, directory)| Node {
            path: listing.path.join(&name),
            name,
            directory,
            expanded: false,
            depth,
        });
        self.nodes.splice(start..start, children);
        self.selected = if empty { parent.unwrap_or(0) } else { start };
        self.visible = true;
    }

    pub fn collapse(&mut self) {
        let node = &mut self.nodes[self.selected];
        node.expanded = false;
        let depth = node.depth;
        let start = self.selected + 1;
        let count = self.nodes[start..]
            .iter()
            .take_while(|node| node.depth > depth)
            .count();
        self.nodes.drain(start..start + count);
    }

    pub fn left(&mut self) {
        if let Some(node) = self.selected() {
            if node.expanded {
                self.collapse();
            } else if let Some(parent) = self.nodes[..self.selected]
                .iter()
                .rposition(|parent| parent.depth < node.depth)
            {
                self.selected = parent;
            }
        }
    }

    pub fn select_first_child(&mut self) {
        if let (Some(parent), Some(next)) = (self.selected(), self.nodes.get(self.selected + 1)) {
            if next.depth > parent.depth {
                self.selected += 1;
            }
        }
    }

    pub fn add_file(&mut self, path: &Path) {
        let Some((parent, name)) = path.parent().zip(path.file_name()) else {
            return;
        };
        let (start, depth) = if self.root.as_deref() == Some(parent) {
            (0, 0)
        } else if let Some(index) = self
            .nodes
            .iter()
            .position(|node| node.path == parent && node.expanded)
        {
            (index + 1, self.nodes[index].depth + 1)
        } else {
            return;
        };
        let mut index = start;
        while let Some(node) = self.nodes.get(index) {
            if node.depth < depth {
                break;
            }
            if node.depth == depth && !node.directory && node.name.as_os_str() >= name {
                if node.name == name {
                    return;
                }
                break;
            }
            index += 1;
        }
        self.nodes.insert(
            index,
            Node {
                path: path.to_owned(),
                name: name.to_owned(),
                directory: false,
                expanded: false,
                depth,
            },
        );
        if index <= self.selected && self.nodes.len() > 1 {
            self.selected += 1;
        }
    }

    pub fn draw(
        &mut self,
        screen: &mut Screen,
        width: usize,
        top_edge: usize,
        focused: bool,
    ) -> usize {
        let (_, height) = screen.size();
        let rows = height.saturating_sub(2 + top_edge);
        let base = Style {
            fg: Color::Indexed(250),
            bg: Color::Indexed(235),
            ..Default::default()
        };
        let border = Style {
            fg: Color::Indexed(240),
            ..Default::default()
        };
        let limit = width.saturating_sub(1);
        for y in top_edge..height.saturating_sub(1) {
            for x in 0..limit {
                screen.put(x, y, ' ', base);
            }
            if width > 0 {
                screen.put(limit, y, '│', border);
            }
        }
        if let Some(root) = &self.root {
            text(screen, 1, top_edge, limit, &root.to_string_lossy(), base);
        }
        self.top = self.top.clamp(
            self.selected.saturating_sub(rows.saturating_sub(1)),
            self.selected,
        );
        for (offset, node) in self.nodes.iter().skip(self.top).take(rows).enumerate() {
            let y = top_edge + offset + 1;
            let mut style = base;
            if focused && offset + self.top == self.selected {
                style.mods = Modifiers(Modifiers::REVERSED);
                for x in 0..limit {
                    screen.put(x, y, ' ', style);
                }
            } else if node.directory {
                style.fg = Color::Indexed(75);
            }
            let indent = (1 + node.depth * 2).min(limit.saturating_sub(4));
            if node.directory {
                screen.put(indent, y, if node.expanded { '▾' } else { '▸' }, style);
            }
            let end = text(
                screen,
                indent + 2,
                y,
                limit,
                &node.name.to_string_lossy(),
                style,
            );
            if node.directory && end < limit {
                screen.put(end, y, '/', style);
            }
        }
        top_edge + self.selected.saturating_sub(self.top) + 1
    }
}

fn text(
    screen: &mut Screen,
    mut x: usize,
    y: usize,
    limit: usize,
    value: &str,
    style: Style,
) -> usize {
    for ch in value.chars() {
        let ch = if ch.is_control() { '�' } else { ch };
        if x >= limit || x + ch.width().unwrap_or(0) > limit {
            break;
        }
        x += screen.put(x, y, ch, style);
    }
    x
}
