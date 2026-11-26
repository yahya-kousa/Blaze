use blaze::{
    project::{Event, Match},
    render::{
        screen::Screen,
        status_line,
        style::{Color, Style},
    },
};
use std::path::{Component, Path, PathBuf};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

const QUICK_RESULTS: usize = 200;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Search,
    QuickOpen,
}

struct Entry {
    hit: Match,
    folded: String,
}

pub(super) struct Picker {
    pub mode: Mode,
    pub root: PathBuf,
    pub from_tree: bool,
    pub input: String,
    pub status: String,
    pub started: bool,
    scan: Option<mpsc::Receiver<Event>>,
    entries: Vec<Entry>,
    ranked: Vec<(usize, usize)>,
    selected: usize,
    limited: bool,
}

impl Picker {
    pub fn new(mode: Mode, root: PathBuf, from_tree: bool) -> Self {
        Self {
            mode,
            root,
            from_tree,
            input: String::new(),
            status: String::new(),
            started: false,
            scan: None,
            entries: Vec::new(),
            ranked: Vec::new(),
            selected: 0,
            limited: false,
        }
    }

    pub fn start(&mut self, scan: mpsc::Receiver<Event>) {
        self.started = true;
        self.scan = Some(scan);
        self.status.clear();
        self.entries.clear();
        self.ranked.clear();
        self.selected = 0;
        self.limited = false;
    }

    pub fn edited(&mut self) {
        self.selected = 0;
        self.status.clear();
        if self.mode == Mode::QuickOpen {
            self.ranked.clear();
            self.rank(0);
        } else {
            self.started = false;
            self.scan = None;
            self.entries.clear();
            self.limited = false;
        }
    }

    fn rank(&mut self, start: usize) {
        let query = self.input.to_lowercase();
        self.ranked.extend(
            self.entries
                .iter()
                .enumerate()
                .skip(start)
                .filter_map(|(index, entry)| {
                    score(&query, &entry.folded).map(|score| (score, index))
                }),
        );
        let compare = |left: &(usize, usize), right: &(usize, usize)| {
            left.0.cmp(&right.0).then_with(|| {
                self.entries[left.1]
                    .folded
                    .cmp(&self.entries[right.1].folded)
            })
        };
        if self.ranked.len() > QUICK_RESULTS {
            self.ranked.select_nth_unstable_by(QUICK_RESULTS, compare);
            self.ranked.truncate(QUICK_RESULTS);
        }
        self.ranked.sort_unstable_by(compare);
    }

    pub fn poll(&mut self) -> bool {
        let mut redraw = false;
        for _ in 0..4 {
            let Some(scan) = &mut self.scan else { break };
            let event = match scan.try_recv() {
                Ok(event) => event,
                Err(mpsc::error::TryRecvError::Empty) => break,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    Event::Error("Project scan stopped".into())
                }
            };
            redraw = true;
            match event {
                Event::Batch(batch) if !batch.is_empty() => {
                    let start = self.entries.len();
                    let selected = self.ranked.get(self.selected).map(|entry| entry.1);
                    self.entries.extend(
                        batch
                            .into_iter()
                            .filter(|hit| {
                                !hit.path.is_empty()
                                    && Path::new(&hit.path)
                                        .components()
                                        .all(|component| matches!(component, Component::Normal(_)))
                            })
                            .map(|hit| {
                                let folded = if self.mode == Mode::QuickOpen {
                                    hit.path.to_lowercase()
                                } else {
                                    String::new()
                                };
                                Entry { hit, folded }
                            }),
                    );
                    if self.mode == Mode::QuickOpen {
                        self.rank(start);
                        if self.selected != 0 {
                            self.selected = selected
                                .and_then(|index| {
                                    self.ranked.iter().position(|entry| entry.1 == index)
                                })
                                .unwrap_or(0);
                        }
                    }
                }
                Event::Batch(_) => {}
                Event::Done { limited } => {
                    self.scan = None;
                    self.limited = limited;
                }
                Event::Error(error) => {
                    self.scan = None;
                    self.status = error;
                    self.started = false;
                }
            }
        }
        redraw
    }

    fn count(&self) -> usize {
        if self.mode == Mode::QuickOpen {
            self.ranked.len()
        } else {
            self.entries.len()
        }
    }

    fn hit(&self, row: usize) -> Option<&Match> {
        let index = if self.mode == Mode::QuickOpen {
            self.ranked.get(row)?.1
        } else {
            row
        };
        Some(&self.entries.get(index)?.hit)
    }

    pub fn selected(&self) -> Option<&Match> {
        self.hit(self.selected)
    }

    pub fn move_selection(&mut self, down: bool) {
        self.selected = if down {
            (self.selected + 1).min(self.count().saturating_sub(1))
        } else {
            self.selected.saturating_sub(1)
        };
    }

    pub fn draw(&self, screen: &mut Screen) -> (usize, usize) {
        let (w, h) = screen.size();
        let header = if self.mode == Mode::QuickOpen {
            "Quick Open"
        } else {
            "Find in Project"
        };
        screen.text(
            0,
            0,
            &format!("{header}  {}", self.root.display()),
            Style {
                fg: Color::Indexed(75),
                ..Style::default()
            },
        );
        let rows = h.saturating_sub(2);
        let first = self.selected.saturating_sub(rows.saturating_sub(1));
        for (offset, index) in (first..self.count()).take(rows).enumerate() {
            let Some(hit) = self.hit(index) else { break };
            let row = offset + 1;
            let style = Style {
                fg: Color::Indexed(255),
                bg: if index == self.selected {
                    Color::Indexed(24)
                } else {
                    Color::Reset
                },
                ..Style::default()
            };
            if index == self.selected {
                for x in 0..w {
                    screen.put(x, row, ' ', style);
                }
            }
            if let Some((line, column)) = hit.location {
                screen.text(
                    1,
                    row,
                    &format!(
                        "{}:{}:{}  {}",
                        hit.path,
                        line.saturating_add(1),
                        column.saturating_add(1),
                        hit.preview.replace('\t', " ")
                    ),
                    style,
                );
            } else {
                screen.text(1, row, &hit.path, style);
            }
        }
        let hint = if !self.status.is_empty() {
            self.status.as_str()
        } else if self.scan.is_some() {
            "Scanning…"
        } else if self.limited {
            "Scan limit reached"
        } else if self.count() == 0 && self.started {
            "No matches"
        } else if self.mode == Mode::Search && !self.started {
            "Enter search"
        } else {
            "↑↓ select  Enter open"
        };
        let prompt = if self.mode == Mode::QuickOpen {
            "File: "
        } else {
            "Find: "
        };
        status_line(
            screen,
            format_args!("{prompt}{}  {hint}", self.input),
            format_args!(""),
        );
        (prompt.len() + self.input.width(), h.saturating_sub(1))
    }
}

fn score(query: &str, path: &str) -> Option<usize> {
    if query.is_empty() {
        return Some(0);
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    if name == query {
        return Some(0);
    }
    if name.starts_with(query) {
        return Some(1);
    }
    if name.contains(query) {
        return Some(2);
    }
    if path.contains(query) {
        return Some(3);
    }
    let mut chars = path.chars();
    let mut gaps = 0;
    for ch in query.chars() {
        gaps += chars.position(|candidate| candidate == ch)?;
    }
    Some(4 + gaps)
}
