use super::Target;
use blaze::{
    backend::DirectoryListing,
    render::{
        screen::Screen,
        status_line,
        style::{Color, Style},
    },
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

#[derive(Clone, Copy)]
pub(super) enum PathAction {
    Complete,
    Open,
}

pub(super) fn draw_prompt(screen: &mut Screen, input: &str, status: &str) -> (usize, usize) {
    let (width, height) = screen.size();
    let prompt = "Open path: ";
    let available = width.saturating_sub(prompt.len() + 1);
    let mut tail = input;
    let mut elision = "";
    if available > 0 && input.width() > available {
        let mut columns = 1;
        let mut start = input.len();
        for (index, ch) in input.char_indices().rev() {
            columns += ch.width().unwrap_or(0);
            if columns > available {
                break;
            }
            start = index;
        }
        tail = &input[start..];
        elision = "…";
    }
    status_line(
        screen,
        format_args!("{prompt}{elision}{tail} {status}"),
        format_args!("Tab complete  ↑↓ choose"),
    );
    (
        prompt.len() + elision.width() + tail.width(),
        height.saturating_sub(1),
    )
}

#[derive(Default)]
pub(super) struct PathCompletion {
    pub request: Option<(u64, Target)>,
    pub next_id: u64,
    pub pending_action: Option<PathAction>,
    pub return_to_tree: bool,
    directory: Option<Target>,
    entries: Vec<Entry>,
    choices: Vec<usize>,
    selected: usize,
}

struct Entry {
    name: String,
    folded: String,
    directory: bool,
}

impl PathCompletion {
    pub fn reset(&mut self) {
        *self = Self {
            next_id: self.next_id,
            ..Self::default()
        };
    }

    pub fn split(input: &str) -> Option<(&str, &str)> {
        if input.starts_with("ssh://") {
            return None;
        }
        let path = input.strip_prefix("file://").unwrap_or(input);
        let name = path.rsplit('/').next().unwrap_or_default();
        Some(input.split_at(input.len() - name.len()))
    }

    pub fn clear_choices(&mut self) {
        self.choices.clear();
        self.selected = 0;
    }

    pub fn filter(&mut self, directory: &Target, prefix: &str) -> bool {
        self.clear_choices();
        if self.directory.as_ref() != Some(directory) {
            return false;
        }
        let folded = prefix.to_lowercase();
        self.choices
            .extend(self.entries.iter().enumerate().filter_map(|(i, entry)| {
                (entry.folded.starts_with(&folded)
                    && (!entry.name.starts_with('.') || prefix.starts_with('.')))
                .then_some(i)
            }));
        true
    }

    pub fn set_entries(&mut self, directory: Target, listing: Option<DirectoryListing>) {
        self.directory = Some(directory);
        self.entries = listing
            .into_iter()
            .flat_map(|listing| listing.entries)
            .filter_map(|(name, directory)| {
                let name = name.into_string().ok()?;
                (!name.chars().any(char::is_control)).then(|| Entry {
                    folded: name.to_lowercase(),
                    name,
                    directory,
                })
            })
            .collect();
    }

    pub fn select(&mut self, next: bool) {
        self.selected = if next {
            (self.selected + 1).min(self.choices.len().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
    }

    pub fn apply(&self, input: &mut String) -> bool {
        let Some(&index) = self.choices.get(self.selected) else {
            return false;
        };
        let entry = &self.entries[index];
        let parent_len = Self::split(input).map_or(0, |(parent, _)| parent.len());
        input.truncate(parent_len);
        input.push_str(&entry.name);
        if entry.directory {
            input.push('/');
        }
        true
    }

    pub fn draw(&self, screen: &mut Screen, top_edge: usize) {
        let (width, height) = screen.size();
        let width = width.min(60);
        let count = self
            .choices
            .len()
            .min(6)
            .min(height.saturating_sub(1 + top_edge));
        let first = self.selected.saturating_sub(count.saturating_sub(1));
        for (offset, &index) in self.choices.iter().skip(first).take(count).enumerate() {
            let row = height - 1 - count + offset;
            let entry = &self.entries[index];
            let style = Style {
                fg: Color::Indexed(255),
                bg: Color::Indexed(if first + offset == self.selected {
                    24
                } else {
                    236
                }),
                ..Default::default()
            };
            for x in 0..width {
                screen.put(x, row, ' ', style);
            }
            let mut col = 1;
            for ch in entry.name.chars().chain(entry.directory.then_some('/')) {
                if col >= width || col + ch.width().unwrap_or(0) > width {
                    break;
                }
                col += screen.put(col, row, ch, style);
            }
        }
    }
}
