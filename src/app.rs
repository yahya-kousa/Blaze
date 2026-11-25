use blaze::{
    backend::{
        local::{SaveResult, Stamp},
        Reply, Worker,
    },
    buffer::{Buffer, Cursor},
    editor::Editor,
    render::{compose, screen::Screen, status_line},
};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::{io, path::PathBuf};

#[derive(PartialEq)]
enum Prompt {
    None,
    Search,
    Line,
    Path,
    Quit,
    Conflict,
}
pub struct App {
    pub editor: Editor,
    worker: Worker,
    path: Option<PathBuf>,
    save_as: Option<PathBuf>,
    stamp: Option<Stamp>,
    saved_state: u64,
    prompt: Prompt,
    input: String,
    status: String,
    welcome: bool,
    loading: bool,
    saving: bool,
    quit_after_save: bool,
    generation: u64,
    searching: bool,
    pending_search: Option<(usize, bool)>,
    search_origin: usize,
    pub quit: bool,
}
impl App {
    pub fn new(path: Option<PathBuf>) -> io::Result<Self> {
        let worker = Worker::new()?;
        let loading = path.is_some();
        if let Some(p) = &path {
            worker.load(p.clone());
        }
        Ok(Self {
            editor: Editor::default(),
            worker,
            path,
            stamp: None,
            save_as: None,
            saved_state: 0,
            prompt: Prompt::None,
            input: String::new(),
            status: if loading {
                "Loading…".into()
            } else {
                String::new()
            },
            welcome: !loading,
            loading,
            saving: false,
            quit_after_save: false,
            generation: 0,
            searching: false,
            pending_search: None,
            search_origin: 0,
            quit: false,
        })
    }
    fn dirty(&self) -> bool {
        self.editor.buffer.doc.state != self.saved_state
    }
    fn save(&mut self, force: bool) {
        if self.editor.read_only || self.loading || self.saving {
            return;
        }
        let Some(path) = self.save_as.clone().or_else(|| self.path.clone()) else {
            self.prompt = Prompt::Path;
            self.input.clear();
            return;
        };
        self.worker.save(
            path,
            self.editor.buffer.doc.clone(),
            self.stamp.clone(),
            force,
            self.editor.buffer.deltas.len(),
        );
        self.status = "Saving…".into();
        self.saving = true;
        self.prompt = Prompt::None;
    }
    fn request_search(&mut self, from: usize, backward: bool) {
        self.generation += 1;
        self.pending_search = Some((from, backward));
        self.start_search();
    }
    fn start_search(&mut self) {
        if self.searching || self.prompt != Prompt::Search || self.input.is_empty() {
            return;
        }
        if let Some((from, backward)) = self.pending_search.take() {
            self.searching = true;
            self.worker.search(
                self.editor.buffer.doc.clone(),
                self.input.clone(),
                from,
                backward,
                self.generation,
            );
        }
    }
    pub fn poll(&mut self) -> io::Result<bool> {
        let mut redraw = false;
        while let Ok(event) = self.worker.rx.try_recv() {
            redraw = true;
            match event {
                Reply::Loaded(result) => {
                    self.loading = false;
                    let file = match result {
                        Ok(f) => f,
                        Err(e) if self.dirty() => {
                            self.status = e.to_string();
                            continue;
                        }
                        Err(e) => return Err(e),
                    };
                    self.editor = Editor::default();
                    self.editor.buffer = Buffer::from_rope(file.rope);
                    self.editor.read_only = file.read_only;
                    self.stamp = file.stamp;
                    self.path = Some(file.path);
                    self.saved_state = 0;
                    self.status.clear();
                    self.welcome = false;
                }
                Reply::Saved {
                    result,
                    state,
                    delta_count,
                } => {
                    self.saving = false;
                    match result {
                        Ok(SaveResult::Saved(stamp)) => {
                            if let Some(p) = self.save_as.take() {
                                self.path = Some(p);
                            }
                            self.stamp = Some(stamp);
                            self.saved_state = state;
                            self.editor.buffer.deltas.drain(..delta_count);
                            self.status = "Saved".into();
                            self.quit = self.quit_after_save && !self.dirty();
                            self.quit_after_save = false;
                        }
                        Ok(SaveResult::Conflict) => {
                            self.prompt = Prompt::Conflict;
                            self.status.clear();
                        }
                        Err(e) => {
                            self.save_as = None;
                            self.status = e.to_string();
                            self.quit_after_save = false;
                        }
                    }
                }
                Reply::Found {
                    generation,
                    version,
                    hit,
                } => {
                    self.searching = false;
                    if self.prompt == Prompt::Search
                        && generation == self.generation
                        && version == self.editor.buffer.doc.version
                    {
                        if let Some(range) = hit {
                            self.editor.buffer.cursor = Cursor {
                                pos: range.start,
                                anchor: Some(range.end),
                            };
                            self.status.clear();
                        } else {
                            self.editor.buffer.cursor.anchor = None;
                            self.status = "No match".into();
                        }
                    }
                    self.start_search();
                }
            }
        }
        Ok(redraw)
    }
    fn close_prompt(&mut self) {
        self.save_as = None;
        self.prompt = Prompt::None;
        self.status.clear();
        self.generation += 1;
        self.pending_search = None;
        self.quit_after_save = false;
    }
    fn modal(&mut self, key: KeyEvent) {
        if key.code == K::Esc {
            self.close_prompt();
            return;
        }
        match self.prompt {
            Prompt::Quit => match key.code {
                K::Char('s') => {
                    self.quit_after_save = true;
                    self.save(false);
                }
                K::Char('d') => self.quit = true,
                K::Char('c') => self.close_prompt(),
                _ => {}
            },
            Prompt::Conflict => match key.code {
                K::Char('o') => self.save(true),
                K::Char('r') => {
                    if let Some(p) = self.save_as.as_ref().or(self.path.as_ref()) {
                        self.worker.load(p.clone());
                        self.loading = true;
                        self.close_prompt();
                        self.status = "Reloading…".into();
                    }
                }
                K::Char('c') => self.close_prompt(),
                _ => {}
            },
            _ => match key.code {
                K::Enter => match self.prompt {
                    Prompt::Path if !self.input.is_empty() => {
                        self.save_as = Some(PathBuf::from(&self.input));
                        self.save(false);
                    }
                    Prompt::Line => {
                        if let Ok(n) = self.input.parse::<usize>() {
                            let r = &self.editor.buffer.doc.rope;
                            self.editor.buffer.cursor = Cursor {
                                pos: r.line_to_char(n.saturating_sub(1).min(r.len_lines() - 1)),
                                anchor: None,
                            };
                            self.close_prompt();
                        }
                    }
                    Prompt::Search => {
                        let reverse = key.modifiers.contains(M::SHIFT);
                        let pos = self.editor.buffer.cursor.pos;
                        let from = if reverse {
                            pos
                        } else if pos == self.editor.buffer.doc.rope.len_chars() {
                            0
                        } else {
                            pos + 1
                        };
                        self.request_search(from, reverse);
                    }
                    _ => {}
                },
                K::Backspace | K::Char(_) if !key.modifiers.intersects(M::CONTROL | M::ALT) => {
                    if let K::Char(c) = key.code {
                        self.input.push(c)
                    } else {
                        self.input.pop();
                    }
                    if self.prompt == Prompt::Search {
                        self.editor.buffer.cursor = Cursor {
                            pos: self.search_origin,
                            anchor: None,
                        };
                        self.status.clear();
                        self.request_search(self.search_origin, false);
                    }
                }
                _ => {}
            },
        }
    }
    pub fn key(&mut self, key: KeyEvent, page: usize) {
        if self.prompt != Prompt::None {
            self.modal(key);
            return;
        }
        if key.modifiers.contains(M::CONTROL) && key.code == K::Char('q') {
            if self.saving {
                self.quit_after_save = true;
            } else if self.dirty() {
                self.prompt = Prompt::Quit;
            } else {
                self.quit = true;
            }
            return;
        }
        if self.loading {
            return;
        }
        self.welcome = false;
        self.status.clear();
        if key.modifiers.contains(M::CONTROL) {
            self.editor.buffer.break_group();
            match key.code {
                K::Char('s') => self.save(false),
                K::Char('z' | 'y') if !self.editor.read_only => {
                    self.editor.buffer.history(key.code == K::Char('y'))
                }
                K::Char('f' | 'g') => {
                    self.input.clear();
                    self.search_origin = self.editor.buffer.cursor.pos;
                    self.prompt = if key.code == K::Char('f') {
                        Prompt::Search
                    } else {
                        Prompt::Line
                    };
                }
                _ => {}
            }
        } else if !key.modifiers.contains(M::ALT) {
            match key.code {
                K::Char(c) => self.editor.edit(c.encode_utf8(&mut [0; 4]), None, true),
                K::Tab => self.editor.edit("\t", None, false),
                K::Enter => {
                    let r = &self.editor.buffer.doc.rope;
                    let line = r.line(0);
                    let crlf =
                        line.len_chars() >= 2 && line.slice(line.len_chars() - 2..) == "\r\n";
                    self.editor
                        .edit(if crlf { "\r\n" } else { "\n" }, None, false);
                }
                K::Backspace | K::Delete => {
                    self.editor.edit("", Some(key.code == K::Delete), false)
                }
                _ => self
                    .editor
                    .movement(key.code, key.modifiers.contains(M::SHIFT), page),
            }
        }
    }
    pub fn paste(&mut self, text: &str) {
        if !self.loading && self.prompt == Prompt::None {
            self.welcome = false;
            self.editor.edit(text, None, false);
        }
    }
    pub fn draw(&mut self, s: &mut Screen, us: u128) -> (usize, usize) {
        if self.welcome && self.prompt == Prompt::None {
            compose(s, true, us);
            return (0, 0);
        }
        s.clear();
        let cursor = self.editor.draw(s);
        let (line, col) = self.editor.location();
        let right = format_args!("Ln {}, Col {} | UTF-8 | {}µs", line + 1, col + 1, us);
        let prompt = match self.prompt {
            Prompt::Quit => "Unsaved changes: [S]ave  [D]iscard  [C]ancel",
            Prompt::Conflict => "File changed: [O]verwrite  [R]eload  [C]ancel",
            Prompt::Path => "Save as: ",
            Prompt::Line => "Go to line: ",
            Prompt::Search => "Find: ",
            Prompt::None => "",
        };
        if self.prompt != Prompt::None {
            let input = if matches!(self.prompt, Prompt::Path | Prompt::Line | Prompt::Search) {
                &self.input
            } else {
                ""
            };
            status_line(
                s,
                format_args!("{prompt}{input} {}", self.status),
                format_args!(""),
            );
            if matches!(self.prompt, Prompt::Search | Prompt::Path | Prompt::Line) {
                use unicode_width::UnicodeWidthStr;
                return (prompt.width() + input.width(), s.size().1.saturating_sub(1));
            }
        } else {
            let name = self
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy())
                .unwrap_or("Untitled".into());
            let flag = if self.editor.read_only {
                " [BINARY / NON-UTF8: READ-ONLY]"
            } else if self.dirty() {
                " [+]"
            } else {
                ""
            };
            status_line(
                s,
                format_args!("[🔥 BLAZE] {name}{flag} {}", self.status),
                right,
            );
        }
        cursor
    }
}
