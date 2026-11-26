use blaze::{
    backend::{
        local::{SaveResult, Stamp},
        Reply, Worker,
    },
    buffer::{Buffer, Cursor},
    editor::Editor,
    lsp::{identifier_character, CompletionTrigger},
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
    HostKey,
    Recovery,
    Browser,
    NewFile,
}
#[derive(Default)]
struct CodeTools {
    document: u64,
    grammar: Option<blaze::syntax::Grammar>,
    syntax: std::sync::Arc<std::sync::Mutex<Option<blaze::syntax::Syntax>>>,
    syntax_busy: Option<u64>,
    syntax_request: Option<(u64, std::ops::Range<usize>)>,
    completion: Option<tokio::sync::watch::Sender<Option<blaze::lsp::Request>>>,
    synced_version: Option<u64>,
    completion_id: u64,
    completion_session: u64,
    choices: Vec<blaze::lsp::Completion>,
    choice: usize,
    server: Option<&'static str>,
    attempted: bool,
}
impl CodeTools {
    fn dismiss(&mut self) {
        self.completion_id += 1;
        self.choices.clear();
    }
    fn restart(&mut self) {
        self.dismiss();
        self.completion_session += 1;
        self.completion = None;
        self.synced_version = None;
        self.attempted = false;
        self.server = None;
    }
}
struct PasswordPrompt {
    account: String,
    input: String,
    answer: tokio::sync::oneshot::Sender<String>,
}

pub struct App {
    pub editor: Editor,
    code: CodeTools,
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
    remote_file: bool,
    connection: Option<blaze::backend::ssh::Remote>,
    ssh_status: String,
    host_answer: Option<tokio::sync::oneshot::Sender<bool>>,
    fingerprint: String,
    password: Option<PasswordPrompt>,
    full_save: bool,
    directory: String,
    entries: Vec<blaze::daemon::protocol::DirectoryEntry>,
    selected: usize,
    directory_top: usize,
    has_file: bool,
    pub quit: bool,
}
impl App {
    pub fn new(path: Option<PathBuf>) -> io::Result<Self> {
        let worker = Worker::new()?;
        let loading = path.is_some();
        let remote_uri = path
            .as_ref()
            .and_then(|p| p.to_str())
            .filter(|p| p.starts_with("ssh://"));
        let remote_file = remote_uri.is_some();
        if let Some(uri) = remote_uri {
            worker.connect(uri.to_owned());
        } else if let Some(p) = &path {
            worker.load(p.clone());
        }
        Ok(Self {
            editor: Editor::default(),
            code: CodeTools::default(),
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
            remote_file,
            connection: None,
            ssh_status: String::new(),
            host_answer: None,
            fingerprint: String::new(),
            password: None,
            full_save: false,
            directory: String::new(),
            entries: Vec::new(),
            selected: 0,
            directory_top: 0,
            has_file: false,
            quit: false,
        })
    }
    fn request_code_tools(&mut self, trigger: CompletionTrigger) {
        let complete = trigger != CompletionTrigger::Sync;
        if self.editor.read_only
            || self.loading
            || (complete && !self.editor.buffer.cursor.selection().is_empty())
        {
            return;
        }
        let version = self.editor.buffer.doc.version;
        if !complete
            && (self.code.grammar.is_none()
                || self.code.synced_version == Some(version)
                || (self.remote_file && self.connection.is_none()))
        {
            return;
        }
        let worker = self.code.completion.get_or_insert_with(|| {
            self.worker.completion_worker(
                self.path.clone(),
                self.connection.clone(),
                !self.remote_file,
            )
        });
        let request = blaze::lsp::Request {
            session: self.code.completion_session,
            generation: self.code.completion_id,
            doc: self.editor.buffer.doc.clone(),
            cursor: self.editor.buffer.cursor.pos,
            trigger,
        };
        worker.send_replace(Some(request));
        self.code.synced_version = Some(version);
    }
    fn schedule_highlights(&mut self, rows: usize) {
        let Some(grammar) = self.code.grammar else {
            return;
        };
        let doc = &self.editor.buffer.doc;
        let top = self.editor.top();
        let visible = top..(top + rows).min(doc.rope.len_lines());
        if self.code.syntax_busy.is_some()
            || visible.is_empty()
            || doc.rope.len_bytes() > 8 * 1024 * 1024
        {
            return;
        }
        if self.editor.highlight.as_ref().is_some_and(|h| {
            h.version == doc.version && h.lines.start <= visible.start && visible.end <= h.lines.end
        }) {
            return;
        }
        let query = top.saturating_sub(20)..(visible.end + 30).min(doc.rope.len_lines());
        if self
            .code
            .syntax_request
            .as_ref()
            .is_some_and(|(version, lines)| *version == doc.version && *lines == query)
        {
            return;
        }
        self.code.syntax_request = Some((doc.version, query.clone()));
        self.code.syntax_busy = Some(self.code.document);
        self.worker.highlight(
            self.code.document,
            grammar,
            self.code.syntax.clone(),
            doc.clone(),
            query,
        );
    }
    fn draw_completion(&self, s: &mut Screen, cursor: (usize, usize)) {
        use blaze::render::style::{Color, Modifiers, Style};
        let (w, h) = s.size();
        let count = self.code.choices.len().min(6).min(h.saturating_sub(2));
        if count == 0 || w < 4 {
            return;
        }
        let width = w.min(36);
        let x = cursor.0.min(w - width);
        let y = if cursor.1 + count + 1 < h - 1 {
            cursor.1 + 1
        } else {
            cursor.1.saturating_sub(count)
        };
        let first = self.code.choice.saturating_sub(count - 1);
        for (i, item) in self.code.choices.iter().skip(first).take(count).enumerate() {
            let style = Style {
                fg: Color::Indexed(255),
                bg: Color::Indexed(if first + i == self.code.choice {
                    24
                } else {
                    236
                }),
                mods: Modifiers(0),
            };
            for column in x..x + width {
                s.put(column, y + i, ' ', style);
            }
            // Clip the label to the popup instead of overwriting nearby text.
            let mut col = x + 1;
            for ch in item.label.chars() {
                if col >= x + width - 1 {
                    break;
                }
                col += s.put(col, y + i, ch, style);
            }
        }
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
        if self.remote_file {
            let Some(conn) = &self.connection else {
                self.status = "Offline | Ctrl+E local copy".into();
                return;
            };
            let changes = std::mem::take(&mut self.editor.buffer.deltas);
            if let Err(e) = conn.save(
                self.editor.buffer.doc.clone(),
                (!self.full_save).then_some(changes),
                self.stamp.clone(),
                force,
            ) {
                self.status = e.to_string();
                self.full_save = true;
                return;
            }
        } else {
            self.worker.save(
                path,
                self.editor.buffer.doc.clone(),
                self.stamp.clone(),
                force,
                self.editor.buffer.deltas.len(),
            );
        }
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
                Reply::Highlighted {
                    generation,
                    highlight,
                } => {
                    if self.code.syntax_busy == Some(generation) {
                        self.code.syntax_busy = None;
                    }
                    if generation == self.code.document {
                        self.editor.highlight =
                            highlight.filter(|h| h.version == self.editor.buffer.doc.version);
                    }
                }
                Reply::Completed(result) => {
                    if result.session == self.code.completion_session
                        && result.version == self.editor.buffer.doc.version
                    {
                        self.code.attempted = true;
                        self.code.server = result.server;
                        if result.trigger != CompletionTrigger::Sync
                            && result.generation == self.code.completion_id
                            && result.cursor == self.editor.buffer.cursor.pos
                            && self.prompt == Prompt::None
                        {
                            self.code.choices = result.items;
                            self.code.choice = 0;
                            if self.code.choices.is_empty()
                                && result.trigger == CompletionTrigger::Manual
                            {
                                self.status = "No completions".into();
                            }
                        }
                    }
                }
                Reply::Directory(result) => {
                    self.loading = false;
                    match result {
                        Ok((path, entries)) => {
                            self.directory = path;
                            self.entries = entries;
                            self.selected = 0;
                            self.directory_top = 0;
                            self.prompt = Prompt::Browser;
                            self.status.clear();
                            self.welcome = false;
                        }
                        Err(e) => self.status = e.to_string(),
                    }
                }
                Reply::SshPassword { account, answer } => {
                    self.password = Some(PasswordPrompt {
                        account,
                        input: String::new(),
                        answer,
                    });
                }
                Reply::HostKey {
                    host,
                    algorithm,
                    fingerprint,
                    answer,
                } => {
                    self.status = format!("Trust {host} ({algorithm})?");
                    self.fingerprint = fingerprint;
                    self.host_answer = Some(answer);
                    self.prompt = Prompt::HostKey;
                }
                Reply::Connected(status, conn) => {
                    self.ssh_status = status;
                    self.connection = Some(conn);
                    self.code.restart();
                }
                Reply::Disconnected(status) => {
                    self.connection = None;
                    self.code.restart();
                    self.ssh_status = status;
                    self.saving = false;
                    self.quit_after_save = false;
                    self.loading = false;
                    self.full_save = true;
                }
                Reply::Recovery(result) => {
                    self.status = match result {
                        Ok(p) => format!("Local copy saved to {}", p.display()),
                        Err(e) => e.to_string(),
                    };
                }
                Reply::Loaded(result) => {
                    self.loading = false;
                    let file = match result {
                        Ok(f) => f,
                        Err(e) if self.dirty() || self.prompt == Prompt::Browser => {
                            self.status = e.to_string();
                            continue;
                        }
                        Err(e) => return Err(e),
                    };
                    self.has_file = true;
                    self.prompt = Prompt::None;
                    self.editor = Editor::default();
                    self.editor.buffer = Buffer::from_rope(file.rope);
                    self.editor.read_only = file.read_only;
                    self.stamp = file.stamp;
                    self.code.restart();
                    self.code.document += 1;
                    self.code.grammar = (!file.read_only)
                        .then(|| blaze::syntax::Grammar::for_path(&file.path))
                        .flatten();
                    self.code.syntax = Default::default();
                    self.code.syntax_request = None;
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
                                self.code.restart();
                                self.code.grammar = blaze::syntax::Grammar::for_path(&p);
                                self.code.document += 1;
                                self.code.syntax = Default::default();
                                self.code.syntax_request = None;
                                self.editor.highlight = None;
                                self.path = Some(p);
                            }
                            self.stamp = Some(stamp);
                            self.saved_state = state;
                            self.full_save = false;
                            self.editor.buffer.deltas.drain(..delta_count);
                            self.status = "Saved".into();
                            self.quit = self.quit_after_save && !self.dirty();
                            self.quit_after_save = false;
                        }
                        Ok(SaveResult::Conflict) => {
                            self.full_save = true;
                            self.prompt = Prompt::Conflict;
                            self.status.clear();
                        }
                        Err(e) => {
                            self.full_save = true;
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
        if self.prompt == Prompt::Browser {
            if self.loading {
                return;
            }
            match key.code {
                K::Char('n') if !key.modifiers.intersects(M::CONTROL | M::ALT) => {
                    self.status.clear();
                    if self.dirty() || self.saving {
                        self.status =
                            "Finish saving the current file before creating another".into();
                    } else {
                        self.input.clear();
                        self.prompt = Prompt::NewFile;
                    }
                }
                K::Up => self.selected = self.selected.saturating_sub(1),
                K::Down => {
                    self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1))
                }
                K::Backspace | K::Left => {
                    let parent = std::path::Path::new(&self.directory)
                        .parent()
                        .unwrap_or(std::path::Path::new("/"))
                        .to_string_lossy()
                        .into_owned();
                    if let Some(c) = &self.connection {
                        match c.browse(parent) {
                            Ok(()) => self.loading = true,
                            Err(e) => self.status = e.to_string(),
                        }
                    }
                }
                K::Enter | K::Right => {
                    if let Some(entry) = self.entries.get(self.selected) {
                        let path = std::path::Path::new(&self.directory)
                            .join(&entry.name)
                            .to_string_lossy()
                            .into_owned();
                        if let Some(c) = &self.connection {
                            let result = if entry.directory {
                                c.browse(path)
                            } else if self.dirty() || self.saving {
                                self.status =
                                    "Save or discard changes before opening another file".into();
                                return;
                            } else {
                                c.open(path, false)
                            };
                            match result {
                                Ok(()) => self.loading = true,
                                Err(e) => self.status = e.to_string(),
                            }
                        }
                    }
                }
                K::Esc if self.has_file => self.close_prompt(),
                K::Char('q') if key.modifiers.contains(M::CONTROL) => {
                    self.prompt = Prompt::None;
                    self.key(key, 1);
                }
                _ => {}
            }
            return;
        }
        if self.prompt == Prompt::HostKey {
            if matches!(key.code, K::Char('y' | 'Y' | 'n' | 'N') | K::Esc | K::Enter) {
                if let Some(answer) = self.host_answer.take() {
                    let _ = answer.send(matches!(key.code, K::Char('y' | 'Y')));
                }
                self.close_prompt();
            }
            return;
        }
        if key.code == K::Esc {
            if self.prompt == Prompt::NewFile {
                self.prompt = Prompt::Browser;
                self.status.clear();
                return;
            }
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
                        if self.remote_file {
                            if self.connection.as_ref().is_none_or(|c| c.reload().is_err()) {
                                self.close_prompt();
                                self.status = "Offline | Ctrl+E local copy".into();
                                return;
                            }
                        } else {
                            self.worker.load(p.clone());
                        }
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
                    Prompt::NewFile => {
                        if self.input.is_empty()
                            || matches!(self.input.as_str(), "." | "..")
                            || self.input.contains('/')
                            || self.input.chars().any(char::is_control)
                        {
                            self.status = "Enter a filename without directory separators".into();
                            return;
                        }
                        let path = std::path::Path::new(&self.directory)
                            .join(&self.input)
                            .to_string_lossy()
                            .into_owned();
                        match self.connection.as_ref().map(|c| c.open(path, true)) {
                            Some(Ok(())) => {
                                self.loading = true;
                                self.prompt = Prompt::Browser;
                                self.status = "Opening new file…".into();
                            }
                            Some(Err(e)) => self.status = e.to_string(),
                            None => self.status = "SSH offline".into(),
                        }
                    }
                    Prompt::Recovery if !self.input.is_empty() => {
                        self.worker
                            .recover(PathBuf::from(&self.input), self.editor.buffer.doc.clone());
                        self.close_prompt();
                    }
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
        if let Some(password) = &mut self.password {
            match key.code {
                K::Char('q' | 'c' | 'u') if key.modifiers.contains(M::CONTROL) => {
                    if key.code == K::Char('u') {
                        password.input.clear();
                    } else {
                        self.password.take();
                    }
                }
                K::Esc => {
                    self.password.take();
                }
                K::Enter => {
                    if let Some(password) = self.password.take() {
                        let _ = password.answer.send(password.input);
                    }
                }
                K::Backspace => {
                    password.input.pop();
                }
                K::Char(ch)
                    if !key.modifiers.intersects(M::CONTROL | M::ALT) && !ch.is_control() =>
                {
                    password.input.push(ch);
                }
                _ => {}
            }
            return;
        }
        if self.prompt == Prompt::None
            && !self.code.choices.is_empty()
            && !key.modifiers.intersects(M::CONTROL | M::ALT | M::SHIFT)
        {
            match key.code {
                K::Up => {
                    self.code.choice = self.code.choice.saturating_sub(1);
                    return;
                }
                K::Down => {
                    self.code.choice = (self.code.choice + 1).min(self.code.choices.len() - 1);
                    return;
                }
                K::Tab => {
                    let item = &self.code.choices[self.code.choice];
                    self.editor
                        .buffer
                        .replace(item.range.clone(), &item.text, false);
                    self.code.dismiss();
                    return;
                }
                K::Esc => {
                    self.code.dismiss();
                    return;
                }
                _ => {}
            }
        }
        self.code.dismiss();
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
                K::Char('o') if self.remote_file => {
                    if let Some(c) = &self.connection {
                        let dir = self
                            .path
                            .as_ref()
                            .and_then(|p| p.parent())
                            .unwrap_or(std::path::Path::new("/"))
                            .to_string_lossy()
                            .into_owned();
                        match c.browse(dir) {
                            Ok(()) => self.loading = true,
                            Err(e) => self.status = e.to_string(),
                        }
                    }
                }
                K::Char('e') if self.remote_file => {
                    self.input.clear();
                    self.prompt = Prompt::Recovery;
                }
                K::Char(' ') => self.request_code_tools(CompletionTrigger::Manual),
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
                K::Char(c) => {
                    self.editor.edit(c.encode_utf8(&mut [0; 4]), None, true);
                    let doc = &self.editor.buffer.doc.rope;
                    let pos = self.editor.buffer.cursor.pos;
                    if identifier_character(c)
                        || c == '.'
                        || (pos >= 2 && matches!((doc.char(pos - 2), c), (':', ':') | ('-', '>')))
                    {
                        self.request_code_tools(CompletionTrigger::Automatic);
                    }
                }
                K::F(5) if self.code.grammar.is_some() => {
                    self.code.restart();
                    self.request_code_tools(CompletionTrigger::Sync);
                }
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
                    let version = self.editor.buffer.doc.version;
                    self.editor.edit("", Some(key.code == K::Delete), false);
                    let pos = self.editor.buffer.cursor.pos;
                    if self.editor.buffer.doc.version != version
                        && pos > 0
                        && identifier_character(self.editor.buffer.doc.rope.char(pos - 1))
                    {
                        self.request_code_tools(CompletionTrigger::Automatic);
                    }
                }
                _ => self
                    .editor
                    .movement(key.code, key.modifiers.contains(M::SHIFT), page),
            }
        }
    }
    pub fn paste(&mut self, text: &str) {
        self.code.dismiss();
        if let Some(password) = &mut self.password {
            password
                .input
                .extend(text.chars().filter(|ch| !ch.is_control()));
            return;
        }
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
        if let Some(password) = &self.password {
            status_line(
                s,
                format_args!(
                    "SSH password for {}  [Enter submit, Esc cancel]",
                    password.account
                ),
                format_args!(""),
            );
            return (0, s.size().1.saturating_sub(1));
        }
        if matches!(self.prompt, Prompt::Browser | Prompt::NewFile) {
            use blaze::render::style::{Color, Modifiers, Style};
            let (w, h) = s.size();
            s.text(0, 0, &self.directory, Style::default());
            let rows = h.saturating_sub(2);
            self.directory_top = self.directory_top.clamp(
                self.selected.saturating_sub(rows.saturating_sub(1)),
                self.selected,
            );
            for (i, entry) in self
                .entries
                .iter()
                .enumerate()
                .skip(self.directory_top)
                .take(rows)
            {
                let style = if i == self.selected {
                    Style {
                        mods: Modifiers(Modifiers::REVERSED),
                        ..Default::default()
                    }
                } else if entry.directory {
                    Style {
                        fg: Color::Indexed(75),
                        ..Default::default()
                    }
                } else {
                    Style::default()
                };
                for x in 0..w {
                    s.put(x, i - self.directory_top + 1, ' ', style);
                }
                let row = i - self.directory_top + 1;
                s.text(0, row, &entry.name, style);
                if entry.directory {
                    use unicode_width::UnicodeWidthStr;
                    s.put(entry.name.width(), row, '/', style);
                }
            }
            if self.prompt == Prompt::NewFile {
                use unicode_width::UnicodeWidthStr;
                status_line(
                    s,
                    format_args!("New file: {}  {}", self.input, self.status),
                    format_args!(""),
                );
                return (10 + self.input.width(), h.saturating_sub(1));
            }
            status_line(
                s,
                format_args!(
                    "↑↓ select  Enter open  n new  Backspace parent  Esc editor  {}",
                    self.status
                ),
                format_args!(""),
            );
            return (0, self.selected.saturating_sub(self.directory_top) + 1);
        }
        let cursor = self.editor.draw(s);
        self.schedule_highlights(s.size().1.saturating_sub(1));
        self.request_code_tools(CompletionTrigger::Sync);
        if self.prompt == Prompt::None {
            self.draw_completion(s, cursor);
        }

        let (line, col) = self.editor.location();
        let right = format_args!("Ln {}, Col {} | UTF-8 | {}µs", line + 1, col + 1, us);
        let prompt = match self.prompt {
            Prompt::Quit => "Unsaved changes: [S]ave  [D]iscard  [C]ancel",
            Prompt::Conflict => "File changed: [O]verwrite  [R]eload  [C]ancel",
            Prompt::Path => "Save as: ",
            Prompt::Line => "Go to line: ",
            Prompt::Search => "Find: ",
            Prompt::HostKey => "Accept host key? [y/N]",
            Prompt::Recovery => "Local copy path: ",
            Prompt::Browser | Prompt::NewFile => "",
            Prompt::None => "",
        };
        if self.prompt != Prompt::None {
            let input = if matches!(
                self.prompt,
                Prompt::Recovery | Prompt::Path | Prompt::Line | Prompt::Search
            ) {
                &self.input
            } else {
                ""
            };
            if self.prompt == Prompt::HostKey {
                s.clear();
                let (w, h) = s.size();
                let text = format!("{}\n{}\n{}", self.status, self.fingerprint, prompt);
                let mut y = 0;
                for line in text.lines() {
                    let mut x = 0;
                    for ch in line.chars() {
                        if x >= w {
                            x = 0;
                            y += 1
                        }
                        s.put(x, y, ch, Default::default());
                        x += 1;
                    }
                    y += 1;
                }
                return (0, y.min(h.saturating_sub(1)));
            }
            status_line(
                s,
                format_args!("{prompt}{input} {}", self.status),
                format_args!(""),
            );
            if matches!(
                self.prompt,
                Prompt::Recovery | Prompt::Search | Prompt::Path | Prompt::Line
            ) {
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
            let code =
                self.code
                    .server
                    .unwrap_or(if self.code.attempted && self.code.grammar.is_some() {
                        "offline (F5 retry)"
                    } else {
                        ""
                    });
            let lsp = if code.is_empty() { "" } else { " LSP: " };
            status_line(
                s,
                format_args!(
                    "[🔥 BLAZE] {name}{flag} {} {}{lsp}{code}",
                    self.status, self.ssh_status
                ),
                right,
            );
        }
        cursor
    }
}
