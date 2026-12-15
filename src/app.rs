use crate::browser::Browser;
use crate::clipboard::Clipboard;
use blaze::{
    backend::{
        local::{Loaded, SaveResult, Stamp},
        Reply, Worker,
    },
    buffer::{Buffer, Cursor},
    editor::Editor,
    lsp::{identifier_character, Action, CompletionTrigger, Diagnostics, Output},
    render::{compose, screen::Screen, status_line},
};
use crossterm::event::{KeyCode as K, KeyEvent, KeyModifiers as M};
use std::{
    io,
    path::{Path, PathBuf},
};

mod lsp_panel;
mod path_completion;
mod project_picker;
use lsp_panel::{Content as LspContent, Panel as LspPanel};
use path_completion::{PathAction, PathCompletion};
use project_picker::{Mode as ProjectMode, Picker as ProjectPicker};

#[derive(PartialEq)]
enum Prompt {
    None,
    Search,
    Line,
    Path,
    Quit,
    Close,
    Conflict,
    HostKey,
    Recovery,
    Browser,
    NewFile,
    Open,
    Project,
    LspInfo,
    Ssh,
    Switch,
}
#[derive(PartialEq)]
enum Target {
    Local(PathBuf),
    Remote(String),
    Ssh(String),
}
struct Opening {
    worker: Worker,
    remote: bool,
}
enum Finish {
    Close,
    Quit,
    Switch(Target),
}
enum Jump {
    Character(usize, usize),
    Utf16(usize, usize),
}
#[derive(Default)]
struct Document {
    editor: Editor,
    path: Option<PathBuf>,
    stamp: Option<Stamp>,
    saved_state: u64,
    full_save: bool,
}
impl Document {
    fn dirty(&self) -> bool {
        self.editor.buffer.doc.state != self.saved_state
    }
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
    diagnostics: Option<Diagnostics>,
    panel: Option<LspPanel>,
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
        self.diagnostics = None;
        self.panel = None;
    }
}
struct PasswordPrompt {
    account: String,
    input: String,
    answer: tokio::sync::oneshot::Sender<String>,
}

pub struct App {
    document: Document,
    tabs: Vec<Document>,
    tab: usize,
    clipboard: Clipboard,
    clipboard_document: u64,
    code: CodeTools,
    project: Option<ProjectPicker>,
    project_root: Option<PathBuf>,
    worker: Worker,
    save_as: Option<PathBuf>,
    prompt: Prompt,
    input: String,
    paths: PathCompletion,
    pending_jump: Option<Jump>,
    status: String,
    welcome: bool,
    loading: bool,
    saving: bool,
    finish: Option<Finish>,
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
    browser: Browser,
    opening: Option<Opening>,
    new_file_directory: Option<PathBuf>,
    opening_in_app: bool,
    reloading: bool,
    pub quit: bool,
}
impl App {
    pub fn new(path: Option<PathBuf>) -> io::Result<Self> {
        let mut worker = Worker::new()?;
        let loading = path.is_some();
        let remote_uri = path
            .as_ref()
            .and_then(|p| p.to_str())
            .filter(|p| p.starts_with("ssh://"));
        let remote_file = remote_uri.is_some();
        if let Some(uri) = remote_uri {
            worker.connect(uri.to_owned());
        } else if let Some(p) = &path {
            worker.open_path(p.clone());
        }
        Ok(Self {
            document: Document::default(),
            tabs: Vec::new(),
            tab: 0,
            clipboard: Clipboard::new(),
            clipboard_document: 0,
            code: CodeTools::default(),
            worker,
            save_as: None,
            prompt: Prompt::None,
            input: String::new(),
            paths: PathCompletion::default(),
            project: None,
            project_root: None,
            pending_jump: None,
            status: if loading {
                "Loading…".into()
            } else {
                String::new()
            },
            welcome: !loading,
            loading,
            saving: false,
            finish: None,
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
            browser: Browser::default(),
            opening: None,
            new_file_directory: None,
            opening_in_app: false,
            reloading: false,
            quit: false,
        })
    }
    fn working_directory(&self) -> &Path {
        self.browser
            .root
            .as_deref()
            .or_else(|| self.document.path.as_deref().and_then(Path::parent))
            .unwrap_or_else(|| Path::new(if self.remote_file { "/" } else { "." }))
    }

    fn browse(&mut self, path: PathBuf) {
        let result = if self.remote_file {
            self.connection
                .as_ref()
                .ok_or_else(|| io::Error::other("SSH offline"))
                .and_then(|connection| connection.browse(path.to_string_lossy().into_owned()))
        } else {
            self.worker.browse(path);
            Ok(())
        };
        match result {
            Ok(()) => self.loading = true,
            Err(e) => {
                self.status = e.to_string();
                self.browser.expanding = None;
            }
        }
    }

    fn begin_open(&mut self, target: Target) {
        self.opening_in_app = true;
        self.loading = true;
        self.prompt = Prompt::None;
        self.status = "Opening…".into();
        match target {
            Target::Local(path) if !self.remote_file => self.worker.open_path(path),
            Target::Remote(path) => {
                let result = self
                    .connection
                    .as_ref()
                    .ok_or_else(|| io::Error::other("SSH offline"))
                    .and_then(|connection| connection.open_path(path));
                if let Err(e) = result {
                    self.loading = false;
                    self.status = e.to_string();
                }
            }
            target => {
                let mut worker = self.worker.fork();
                let remote = match target {
                    Target::Local(path) => {
                        worker.open_path(path);
                        false
                    }
                    Target::Ssh(uri) => {
                        worker.connect(uri);
                        true
                    }
                    Target::Remote(_) => unreachable!(),
                };
                self.opening = Some(Opening { worker, remote });
            }
        }
    }

    fn request_open(&mut self, target: Target) {
        if self.saving || self.loading {
            self.status = "Wait for the save to finish".into();
        } else if matches!(target, Target::Ssh(_))
            || self.remote_file && matches!(target, Target::Local(_))
        {
            self.request_finish(Finish::Switch(target));
        } else {
            let path = match &target {
                Target::Local(path) => path.as_path(),
                Target::Remote(path) => Path::new(path),
                Target::Ssh(_) => unreachable!(),
            };
            if let Some(index) = self.find_tab(path) {
                self.switch_tab(index);
                return;
            }
            self.begin_open(target);
        }
    }

    fn parse_target(&self, input: &str) -> Target {
        if input.starts_with("ssh://") {
            return Target::Ssh(input.into());
        }
        if let Some(path) = input.strip_prefix("file://") {
            return Target::Local(PathBuf::from(path));
        }
        if self.remote_file {
            return Target::Remote(
                self.working_directory()
                    .join(input)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        if let Some(rest) = input.strip_prefix("~/") {
            if let Some(home) = std::env::var_os("HOME") {
                return Target::Local(PathBuf::from(home).join(rest));
            }
        }
        Target::Local(self.working_directory().join(input))
    }

    fn open_finder(&mut self) {
        self.paths.reset();
        self.paths.return_to_tree = self.prompt == Prompt::Browser;
        self.input.clear();
        self.status.clear();
        self.prompt = Prompt::Open;
        self.refresh_paths();
    }

    fn open_project_picker(&mut self, mode: ProjectMode) {
        let root = self
            .browser
            .root
            .as_ref()
            .or(self.project_root.as_ref())
            .map_or_else(|| self.working_directory().to_owned(), PathBuf::clone);
        self.project_root.get_or_insert_with(|| root.clone());
        self.project = Some(ProjectPicker::new(
            mode,
            root,
            self.prompt == Prompt::Browser,
        ));
        self.prompt = Prompt::Project;
        self.welcome = false;
        self.code.dismiss();
        if mode == ProjectMode::QuickOpen {
            self.scan_project();
        }
    }

    fn scan_project(&mut self) {
        if let Some(picker) = &mut self.project {
            if self.remote_file && self.connection.is_none() {
                picker.status = "SSH offline".into();
                return;
            }
            let query = (picker.mode == ProjectMode::Search).then(|| picker.input.clone());
            if query.as_ref().is_none_or(|text| !text.is_empty()) {
                picker.start(self.worker.scan_project(
                    picker.root.clone(),
                    query,
                    self.connection.clone(),
                ));
            }
        }
    }

    fn project_key(&mut self, key: KeyEvent) {
        let Some(picker) = &mut self.project else {
            return;
        };
        if !key.modifiers.is_empty() && key.modifiers != M::SHIFT {
            return;
        }
        match key.code {
            K::Esc => {
                let from_tree = picker.from_tree;
                self.project = None;
                self.prompt = if from_tree {
                    Prompt::Browser
                } else {
                    Prompt::None
                };
            }
            K::Up | K::Down => picker.move_selection(key.code == K::Down),
            K::Enter if picker.mode == ProjectMode::Search && !picker.started => {
                self.scan_project()
            }
            K::Enter if self.saving => picker.status = "Wait for the save to finish".into(),
            K::Enter => {
                if let Some(hit) = picker.selected() {
                    let path = picker.root.join(&hit.path);
                    let location = hit.location;
                    self.project = None;
                    self.open_location(
                        path,
                        location.map(|(line, column)| Jump::Character(line, column)),
                    );
                } else if picker.mode == ProjectMode::QuickOpen && !picker.started {
                    self.scan_project();
                }
            }
            K::Backspace => {
                picker.input.pop();
                picker.edited();
            }
            K::Char(ch) if !ch.is_control() => {
                picker.input.push(ch);
                picker.edited();
            }
            _ => {}
        }
    }

    fn open_location(&mut self, path: PathBuf, jump: Option<Jump>) {
        let already_open = self.find_tab(&path).is_some();
        self.prompt = Prompt::None;
        let target = if self.remote_file {
            Target::Remote(path.to_string_lossy().into_owned())
        } else {
            Target::Local(path)
        };
        self.request_open(target);
        if self.loading || already_open {
            self.pending_jump = jump;
            if !self.loading {
                self.apply_jump();
            }
        }
    }

    fn apply_jump(&mut self) {
        if let Some(jump) = self.pending_jump.take() {
            let (line, column) = match jump {
                Jump::Character(line, column) | Jump::Utf16(line, column) => (line, column),
            };
            let buffer = &mut self.document.editor.buffer;
            let rope = &buffer.doc.rope;
            let line = line.min(rope.len_lines() - 1);
            let start = rope.line_to_char(line);
            let end = if line + 1 == rope.len_lines() {
                rope.len_chars()
            } else {
                blaze::buffer::boundary(rope, rope.line_to_char(line + 1), false)
            };
            let pos = match jump {
                Jump::Character(..) => start + column.min(end - start),
                Jump::Utf16(..) => {
                    let start = rope.char_to_utf16_cu(start);
                    let end = rope.char_to_utf16_cu(end);
                    rope.utf16_cu_to_char(start + column.min(end - start))
                }
            };
            buffer.break_group();
            buffer.cursor = Cursor { pos, anchor: None };
        }
    }

    fn refresh_paths(&mut self) {
        let Some((parent, prefix)) = PathCompletion::split(&self.input) else {
            self.paths.clear_choices();
            return;
        };
        let target = self.parse_target(match parent {
            "" => ".",
            "file://" => "file://.",
            parent => parent,
        });
        if self.paths.filter(&target, prefix) {
            if let Some(action) = self.paths.pending_action.take() {
                let completed = self.paths.apply(&mut self.input);
                if matches!(action, PathAction::Open) && !self.input.is_empty() {
                    self.request_open(self.parse_target(&self.input));
                } else if completed {
                    self.refresh_paths();
                }
            }
            return;
        }
        if self.paths.request.is_some() {
            return;
        }
        self.paths.next_id += 1;
        let id = self.paths.next_id;
        match &target {
            Target::Local(path) => self.worker.path_directory(id, path.clone()),
            Target::Remote(path) => {
                if self
                    .connection
                    .as_ref()
                    .is_none_or(|connection| connection.path_directory(id, path.clone()).is_err())
                {
                    self.paths.clear_choices();
                    self.paths.pending_action = None;
                    return;
                }
            }
            Target::Ssh(_) => return,
        }
        self.paths.request = Some((id, target));
    }

    fn select_file(&mut self, path: PathBuf, new: bool) {
        if let Some(index) = self.find_tab(&path) {
            if new {
                self.status = "File already open".into();
            } else {
                self.switch_tab(index);
            }
            return;
        }
        self.opening_in_app = true;
        if self.remote_file {
            let result = self
                .connection
                .as_ref()
                .ok_or_else(|| io::Error::other("SSH offline"))
                .and_then(|c| c.open(path.to_string_lossy().into_owned(), new));
            match result {
                Ok(()) => self.loading = true,
                Err(e) => self.status = e.to_string(),
            }
        } else {
            if new {
                self.worker.open_new(path);
            } else {
                self.worker.load(path);
            }
            self.loading = true;
        }
    }

    fn document_changed(&mut self) {
        self.document.editor.buffer.break_group();
        self.code.restart();
        self.code.document += 1;
        self.code.grammar = self
            .document
            .path
            .as_deref()
            .filter(|_| !self.document.editor.read_only)
            .and_then(blaze::syntax::Grammar::for_path);
        self.code.syntax = Default::default();
        self.code.syntax_request = None;
        self.code.syntax_busy = None;
        self.pending_search = None;
        self.generation += 1;
    }

    fn documents(&self) -> impl Iterator<Item = &Document> {
        let (before, after) = self.tabs.split_at(self.tab);
        before
            .iter()
            .chain(std::iter::once(&self.document))
            .chain(after)
    }

    fn find_tab(&self, path: &Path) -> Option<usize> {
        self.documents()
            .position(|doc| doc.path.as_deref() == Some(path))
    }

    fn switch_tab(&mut self, index: usize) {
        if index > self.tabs.len() || self.loading || self.saving {
            return;
        }
        if index != self.tab {
            self.tabs
                .insert(self.tab, std::mem::take(&mut self.document));
            self.document = self.tabs.remove(index);
            self.tab = index;
            self.document_changed();
        }
        self.prompt = Prompt::None;
        self.status.clear();
        self.welcome = false;
    }

    fn open_tab(&mut self, file: Loaded) {
        if self.project_root.is_none() {
            self.project_root = file.path.parent().map(|parent| {
                if parent.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    parent.to_owned()
                }
            });
        }
        if !self.reloading {
            if let Some(index) = self.find_tab(&file.path) {
                self.switch_tab(index);
                return;
            }
            if self.document.path.is_some() || self.dirty() {
                self.tabs
                    .insert(self.tab, std::mem::take(&mut self.document));
                self.tab = self.tabs.len();
            }
        }
        self.reloading = false;
        let mut editor = Editor::default();
        editor.buffer = Buffer::from_rope(file.rope);
        editor.read_only = file.read_only;
        self.document = Document {
            editor,
            path: Some(file.path),
            stamp: file.stamp,
            ..Document::default()
        };
        self.document_changed();
        self.prompt = Prompt::None;
        self.status.clear();
        self.welcome = false;
    }

    fn close_tab(&mut self) {
        self.document = if self.tabs.is_empty() {
            Document::default()
        } else {
            self.tab = self.tab.min(self.tabs.len() - 1);
            self.tabs.remove(self.tab)
        };
        self.document_changed();
        self.prompt = if self.document.path.is_none() && !self.dirty() && self.browser.visible {
            Prompt::Browser
        } else {
            Prompt::None
        };
        self.welcome = self.document.path.is_none() && !self.dirty() && !self.browser.visible;
        self.status.clear();
    }

    fn ask_finish(&mut self, finish: Finish) {
        self.prompt = match finish {
            Finish::Close => Prompt::Close,
            Finish::Quit => Prompt::Quit,
            Finish::Switch(_) => Prompt::Switch,
        };
        self.finish = Some(finish);
        self.status.clear();
    }

    fn request_finish(&mut self, finish: Finish) {
        let dirty = if matches!(finish, Finish::Close) {
            self.dirty()
        } else {
            self.documents().any(Document::dirty)
        };
        if dirty {
            self.ask_finish(finish);
        } else {
            self.finish_now(finish);
        }
    }

    fn finish_now(&mut self, finish: Finish) {
        match finish {
            Finish::Close => self.close_tab(),
            Finish::Quit => self.quit = true,
            Finish::Switch(target) => self.begin_open(target),
        }
    }

    fn save_for_finish(&mut self, finish: Finish) {
        if !matches!(finish, Finish::Close) && !self.dirty() {
            let next = self.documents().position(Document::dirty);
            if let Some(index) = next {
                self.switch_tab(index);
            }
        }
        if self.dirty() {
            self.ask_finish(finish);
            self.save(false);
        } else {
            self.finish_now(finish);
        }
    }

    fn next_reply(&mut self) -> Option<Reply> {
        if let Some(opening) = &mut self.opening {
            if let Ok(reply) = opening.worker.rx.try_recv() {
                match &reply {
                    Reply::Loaded(Ok(_)) | Reply::Directory(Ok(_)) => {
                        if let Some(opening) = self.opening.take() {
                            self.worker = opening.worker;
                            self.remote_file = opening.remote;
                            self.connection = None;
                            self.ssh_status.clear();
                            self.browser = Browser::default();
                            self.project_root = None;
                            self.tabs.clear();
                            self.tab = 0;
                            self.document = Document::default();
                            self.searching = false;
                            self.document_changed();
                        }
                    }
                    Reply::Loaded(Err(_)) | Reply::Directory(Err(_)) => {
                        self.opening = None;
                        self.prompt = Prompt::None;
                    }
                    _ => {}
                }
                return Some(reply);
            }
            // Process the new connection's prompts without consuming events
            // from the previous session until this open succeeds or fails.
            return None;
        }
        self.worker.rx.try_recv().ok()
    }

    fn toggle_browser(&mut self) {
        if self.browser.visible {
            self.browser.visible = false;
            self.prompt = Prompt::None;
        } else if self.browser.root.is_some() {
            self.browser.visible = true;
            self.prompt = Prompt::Browser;
        } else {
            self.browse(self.working_directory().to_owned());
        }
    }

    fn focus_browser(&mut self) {
        if self.prompt == Prompt::Browser {
            if self.has_document() {
                self.prompt = Prompt::None;
            }
        } else if self.browser.visible {
            self.prompt = Prompt::Browser;
        } else {
            self.toggle_browser();
        }
    }

    fn request_code_tools(&mut self, trigger: CompletionTrigger) {
        let complete = matches!(
            trigger,
            CompletionTrigger::Automatic | CompletionTrigger::Manual
        );
        let sync = trigger == CompletionTrigger::Sync;
        if self.document.editor.read_only
            || self.loading
            || (complete && !self.document.editor.buffer.cursor.selection().is_empty())
        {
            return;
        }
        let version = self.document.editor.buffer.doc.version;
        if sync
            && (self.code.grammar.is_none()
                || self.code.synced_version == Some(version)
                || (self.remote_file && self.connection.is_none()))
        {
            return;
        }
        let worker = self.code.completion.get_or_insert_with(|| {
            self.worker.completion_worker(
                self.document.path.clone(),
                self.connection.clone(),
                !self.remote_file,
            )
        });
        let request = blaze::lsp::Request {
            session: self.code.completion_session,
            generation: self.code.completion_id,
            doc: self.document.editor.buffer.doc.clone(),
            cursor: self.document.editor.buffer.cursor.pos,
            trigger,
        };
        worker.send_replace(Some(request));
        self.code.synced_version = Some(version);
    }

    fn request_lsp_action(&mut self, action: Action) {
        if self.code.grammar.is_none() || self.document.editor.read_only {
            self.status = "No language server for this file".into();
            return;
        }
        self.request_code_tools(CompletionTrigger::Action(action));
        self.status = "Waiting for language server…".into();
    }

    fn diagnostics(&self) -> Option<&Diagnostics> {
        self.code
            .diagnostics
            .as_ref()
            .filter(|diagnostics| diagnostics.version == self.document.editor.buffer.doc.version)
    }

    fn open_diagnostics(&mut self) {
        let Some(diagnostics) = self
            .diagnostics()
            .filter(|diagnostics| !diagnostics.items.is_empty())
        else {
            self.status = "No diagnostics for this buffer".into();
            return;
        };
        let doc = &self.document.editor.buffer.doc;
        let rows = diagnostics
            .items
            .iter()
            .map(|item| {
                let severity = match item.severity {
                    1 => "Error",
                    2 => "Warning",
                    3 => "Info",
                    4 => "Hint",
                    _ => "Diagnostic",
                };
                let line = doc.rope.char_to_line(item.offset);
                let col = item.offset - doc.rope.line_to_char(line);
                (
                    item.offset,
                    format!(
                        "{severity} {}:{}  {}",
                        line + 1,
                        col + 1,
                        item.message.replace(['\n', '\r', '\t'], " ")
                    ),
                )
            })
            .collect();
        self.code.panel = Some(LspPanel::new(LspContent::Diagnostics(rows)));
        self.prompt = Prompt::LspInfo;
    }

    fn handle_lsp_output(&mut self, result: Result<Output, String>) {
        match result {
            Ok(Output::Definition {
                path,
                line,
                character,
            }) => {
                if self.loading || self.saving {
                    self.status = "Wait for the current file operation to finish".into();
                } else {
                    self.open_location(path, Some(Jump::Utf16(line, character)));
                }
            }
            Ok(Output::Hover(text)) => {
                self.code.panel = Some(LspPanel::new(LspContent::Hover(text)));
                self.status.clear();
                self.prompt = Prompt::LspInfo;
            }
            Ok(Output::Formatting { range, text }) => {
                let (line, column) = self.document.editor.location();
                self.document.editor.buffer.replace(range, &text, false);
                self.pending_jump = Some(Jump::Character(line, column));
                self.apply_jump();
                self.status = "Formatted".into();
            }
            Err(message) => self.status = message.chars().filter(|ch| !ch.is_control()).collect(),
        }
    }
    fn schedule_highlights(&mut self, rows: usize) {
        let Some(grammar) = self.code.grammar else {
            return;
        };
        let doc = &self.document.editor.buffer.doc;
        let top = self.document.editor.top();
        let visible = top..(top + rows).min(doc.rope.len_lines());
        if self.code.syntax_busy.is_some()
            || visible.is_empty()
            || doc.rope.len_bytes() > 8 * 1024 * 1024
        {
            return;
        }
        if self.document.editor.highlight.as_ref().is_some_and(|h| {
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
    fn draw_completion(
        &self,
        s: &mut Screen,
        cursor: (usize, usize),
        left_edge: usize,
        top_edge: usize,
    ) {
        use blaze::render::style::{Color, Modifiers, Style};
        let (w, h) = s.size();
        let count = self
            .code
            .choices
            .len()
            .min(6)
            .min(h.saturating_sub(2 + top_edge));
        if count == 0 || w.saturating_sub(left_edge) < 4 {
            return;
        }
        let width = (w - left_edge).min(36);
        let x = cursor.0.min(w - width);
        let y = if cursor.1 + count + 1 < h - 1 {
            cursor.1 + 1
        } else {
            cursor.1.saturating_sub(count).max(top_edge)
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
        self.document.dirty()
    }
    fn has_document(&self) -> bool {
        self.document.path.is_some() || self.dirty() || !self.tabs.is_empty()
    }
    fn save(&mut self, force: bool) {
        if self.remote_file && self.document.path.is_none() {
            self.status = "Open a remote file before saving".into();
            return;
        }
        if self.document.editor.read_only || self.loading || self.saving {
            return;
        }
        let Some(path) = self.save_as.clone().or_else(|| self.document.path.clone()) else {
            self.prompt = Prompt::Path;
            self.input.clear();
            return;
        };
        if self.remote_file {
            let Some(conn) = &self.connection else {
                self.status = "Offline | Ctrl+R local copy".into();
                return;
            };
            let changes = std::mem::take(&mut self.document.editor.buffer.deltas);
            if let Err(e) = conn.save(
                path.to_string_lossy().into_owned(),
                self.document.editor.buffer.doc.clone(),
                (!self.document.full_save).then_some(changes),
                self.document.stamp.clone(),
                force,
            ) {
                self.status = e.to_string();
                self.document.full_save = true;
                return;
            }
        } else {
            self.worker.save(
                path,
                self.document.editor.buffer.doc.clone(),
                self.document.stamp.clone(),
                force,
                self.document.editor.buffer.deltas.len(),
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
                self.document.editor.buffer.doc.clone(),
                self.input.clone(),
                from,
                backward,
                self.generation,
            );
        }
    }
    pub fn poll(&mut self) -> io::Result<bool> {
        let mut redraw = self.project.as_mut().is_some_and(ProjectPicker::poll);
        while let Some(event) = self.next_reply() {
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
                        self.document.editor.highlight = highlight
                            .filter(|h| h.version == self.document.editor.buffer.doc.version);
                    }
                }
                Reply::Completed(result) => {
                    if result.session == self.code.completion_session
                        && result.version == self.document.editor.buffer.doc.version
                    {
                        self.code.attempted = true;
                        self.code.server = result.server;
                        if result.server.is_none() {
                            self.code.diagnostics = None;
                        }
                        if result.trigger != CompletionTrigger::Sync
                            && result.generation == self.code.completion_id
                            && result.cursor == self.document.editor.buffer.cursor.pos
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
                Reply::Diagnostics(diagnostics) => {
                    if diagnostics.session == self.code.completion_session
                        && diagnostics.version == self.document.editor.buffer.doc.version
                    {
                        self.code.diagnostics = Some(diagnostics);
                    }
                }
                Reply::LspAction(action) => {
                    if action.session == self.code.completion_session
                        && action.generation == self.code.completion_id
                        && action.version == self.document.editor.buffer.doc.version
                        && self.prompt == Prompt::None
                    {
                        self.handle_lsp_output(action.result);
                    }
                }
                Reply::Directory(result) => {
                    self.loading = false;
                    self.pending_jump = None;
                    match result {
                        Ok(listing) => {
                            self.browser.load(listing);
                            self.prompt = Prompt::Browser;
                            self.status.clear();
                            self.welcome = false;
                        }
                        Err(e) => {
                            self.browser.expanding = None;
                            self.status = e.to_string();
                        }
                    }
                }
                Reply::PathDirectory(id, result) => {
                    if let Some((_, target)) =
                        self.paths.request.take_if(|(active, _)| *active == id)
                    {
                        if self.prompt == Prompt::Open {
                            self.paths.set_entries(target, result.ok());
                            self.refresh_paths();
                        }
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
                    if self.prompt == Prompt::Open {
                        self.refresh_paths();
                    }
                }
                Reply::Disconnected(status) => {
                    self.connection = None;
                    self.code.restart();
                    self.ssh_status = status;
                    self.saving = false;
                    self.finish = None;
                    if matches!(self.prompt, Prompt::Close | Prompt::Quit | Prompt::Switch) {
                        self.prompt = Prompt::None;
                    }
                    self.loading = false;
                    self.reloading = false;
                    self.pending_jump = None;
                    self.browser.expanding = None;
                    self.document.full_save = true;
                    if self.prompt == Prompt::Open
                        && matches!(self.paths.request, Some((_, Target::Remote(_))))
                    {
                        self.paths.request = None;
                        self.paths.pending_action = None;
                        self.refresh_paths();
                    }
                }
                Reply::Recovery(result) => {
                    self.status = match result {
                        Ok(p) => format!("Local copy saved to {}", p.display()),
                        Err(e) => e.to_string(),
                    };
                }
                Reply::Loaded(result) => {
                    self.loading = false;
                    let in_app = std::mem::take(&mut self.opening_in_app);
                    let file = match result {
                        Ok(f) => f,
                        Err(e)
                            if in_app
                                || self.reloading
                                || self.dirty()
                                || self.prompt == Prompt::Browser =>
                        {
                            self.reloading = false;
                            self.pending_jump = None;
                            self.status = e.to_string();
                            continue;
                        }
                        Err(e) => return Err(e),
                    };
                    self.open_tab(file);
                    self.apply_jump();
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
                                self.document.editor.highlight = None;
                                self.document.path = Some(p);
                                self.document_changed();
                            }
                            if self.document.stamp.is_none() {
                                if let Some(path) = self.document.path.as_deref() {
                                    self.browser.add_file(path);
                                }
                            }
                            self.document.stamp = Some(stamp);
                            self.document.saved_state = state;
                            self.document.full_save = false;
                            self.document.editor.buffer.deltas.drain(..delta_count);
                            self.status = "Saved".into();
                            if let Some(finish) = self.finish.take() {
                                if self.dirty() {
                                    self.ask_finish(finish);
                                } else {
                                    self.save_for_finish(finish);
                                }
                            }
                        }
                        Ok(SaveResult::Conflict) => {
                            self.document.full_save = true;
                            self.prompt = Prompt::Conflict;
                            self.status.clear();
                        }
                        Err(e) => {
                            self.document.full_save = true;
                            self.save_as = None;
                            self.status = e.to_string();
                            self.finish = None;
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
                        && version == self.document.editor.buffer.doc.version
                    {
                        if let Some(range) = hit {
                            self.document.editor.buffer.cursor = Cursor {
                                pos: range.start,
                                anchor: Some(range.end),
                            };
                            self.status.clear();
                        } else {
                            self.document.editor.buffer.cursor.anchor = None;
                            self.status = "No match".into();
                        }
                    }
                    self.start_search();
                }
            }
        }
        if let Some(text) = self.clipboard.poll() {
            if self.clipboard_document == self.code.document && self.prompt == Prompt::None {
                self.paste(&text);
                redraw = true;
            }
        }
        Ok(redraw)
    }
    pub fn clipboard_pending(&self) -> bool {
        self.clipboard.pending()
    }
    fn close_prompt(&mut self) {
        self.save_as = None;
        self.finish = None;
        self.prompt = if self.prompt == Prompt::Open && self.paths.return_to_tree {
            Prompt::Browser
        } else {
            Prompt::None
        };
        self.status.clear();
        self.generation += 1;
        self.pending_search = None;
    }
    fn modal(&mut self, key: KeyEvent) {
        if self.prompt == Prompt::LspInfo {
            match key.code {
                K::Esc | K::F(1) | K::F(8) => {
                    self.code.panel = None;
                    self.close_prompt();
                }
                K::Up | K::Down | K::PageUp | K::PageDown => {
                    if let Some(panel) = &mut self.code.panel {
                        let page = matches!(key.code, K::PageUp | K::PageDown);
                        panel.move_selection(
                            matches!(key.code, K::Down | K::PageDown),
                            if page { 8 } else { 1 },
                        );
                    }
                }
                K::Enter => {
                    if let Some(pos) = self.code.panel.as_ref().and_then(LspPanel::jump) {
                        let buffer = &mut self.document.editor.buffer;
                        buffer.break_group();
                        buffer.cursor = Cursor { pos, anchor: None };
                        self.code.panel = None;
                        self.close_prompt();
                    }
                }
                _ => {}
            }
            return;
        }
        if self.prompt == Prompt::Project {
            self.project_key(key);
            return;
        }
        if self.prompt == Prompt::Browser {
            if self.loading {
                return;
            }
            match key.code {
                K::Char('n') if !key.modifiers.intersects(M::CONTROL | M::ALT) => {
                    self.status.clear();
                    if self.saving {
                        self.status =
                            "Finish saving the current file before creating another".into();
                    } else {
                        self.new_file_directory = Some(
                            self.browser
                                .selected()
                                .and_then(|node| {
                                    if node.directory {
                                        Some(node.path.clone())
                                    } else {
                                        node.path.parent().map(Path::to_owned)
                                    }
                                })
                                .unwrap_or_else(|| self.working_directory().to_owned()),
                        );
                        self.input.clear();
                        self.prompt = Prompt::NewFile;
                    }
                }
                K::Up => self.browser.selected = self.browser.selected.saturating_sub(1),
                K::Down => {
                    self.browser.selected =
                        (self.browser.selected + 1).min(self.browser.nodes.len().saturating_sub(1))
                }
                K::Left => self.browser.left(),
                K::Backspace if !key.modifiers.intersects(M::CONTROL | M::ALT) => {
                    if let Some(parent) = self.browser.root.as_deref().and_then(Path::parent) {
                        self.browse(parent.to_owned());
                    }
                }
                K::Enter | K::Right => {
                    if let Some(node) = self.browser.selected() {
                        let path = node.path.clone();
                        if node.directory {
                            if node.expanded {
                                if key.code == K::Enter {
                                    self.browser.collapse();
                                } else {
                                    self.browser.select_first_child();
                                }
                            } else {
                                self.browser.expanding = Some(self.browser.selected);
                                self.browse(path);
                            }
                        } else if !self.saving {
                            self.select_file(path, false);
                        }
                    }
                }
                K::Esc if self.has_document() => self.close_prompt(),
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
        if self.prompt == Prompt::Open && key.modifiers.is_empty() {
            match key.code {
                K::Tab => {
                    if self.input == "~" && !self.remote_file && std::env::var_os("HOME").is_some()
                    {
                        self.input.push('/');
                        self.refresh_paths();
                    } else if self.paths.apply(&mut self.input) {
                        self.refresh_paths();
                    } else if self.paths.request.is_some() {
                        self.paths.pending_action = Some(PathAction::Complete);
                    }
                    return;
                }
                K::Enter if self.paths.pending_action.is_some() => {
                    self.paths.pending_action = Some(PathAction::Open);
                    return;
                }
                K::Up | K::Down => {
                    self.paths.select(key.code == K::Down);
                    return;
                }
                _ => {}
            }
        }
        match self.prompt {
            Prompt::Switch | Prompt::Quit | Prompt::Close => match key.code {
                K::Char('s') => {
                    if let Some(finish) = self.finish.take() {
                        self.save_for_finish(finish);
                    }
                }
                K::Char('d') => {
                    if let Some(finish) = self.finish.take() {
                        self.finish_now(finish);
                    }
                }
                K::Char('c') => self.close_prompt(),
                _ => {}
            },
            Prompt::Conflict => {
                match key.code {
                    K::Char('o') => self.save(true),
                    K::Char('r') => {
                        if let Some(p) = self.save_as.as_ref().or(self.document.path.as_ref()) {
                            if self.remote_file {
                                if self.connection.as_ref().is_none_or(|c| {
                                    c.reload(p.to_string_lossy().into_owned()).is_err()
                                }) {
                                    self.close_prompt();
                                    self.status = "Offline | Ctrl+R local copy".into();
                                    return;
                                }
                            } else {
                                self.worker.load(p.clone());
                            }
                            self.loading = true;
                            self.reloading = true;
                            self.close_prompt();
                            self.status = "Reloading…".into();
                        }
                    }
                    K::Char('c') => self.close_prompt(),
                    _ => {}
                }
            }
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
                        let directory = self
                            .new_file_directory
                            .take()
                            .unwrap_or_else(|| self.working_directory().to_owned());
                        let path = directory.join(&self.input);
                        self.prompt = Prompt::Browser;
                        self.status = "Opening new file…".into();
                        self.select_file(path, true);
                    }
                    Prompt::Open if !self.input.is_empty() => {
                        let target = self.parse_target(&self.input);
                        self.request_open(target);
                    }
                    Prompt::Ssh if !self.input.trim().is_empty() => {
                        let host = self
                            .input
                            .trim()
                            .strip_prefix("ssh://")
                            .unwrap_or(self.input.trim());
                        self.request_open(Target::Ssh(format!("ssh://{host}")));
                    }
                    Prompt::Recovery if !self.input.is_empty() => {
                        self.worker.recover(
                            PathBuf::from(&self.input),
                            self.document.editor.buffer.doc.clone(),
                        );
                        self.close_prompt();
                    }
                    Prompt::Path if !self.input.is_empty() => {
                        let path = PathBuf::from(&self.input);
                        let path = path.canonicalize().unwrap_or(path);
                        if self.find_tab(&path).is_some() {
                            self.status = "File already open".into();
                        } else {
                            self.save_as = Some(path);
                            self.save(false);
                        }
                    }
                    Prompt::Line => {
                        if let Ok(n) = self.input.parse::<usize>() {
                            let r = &self.document.editor.buffer.doc.rope;
                            self.document.editor.buffer.cursor = Cursor {
                                pos: r.line_to_char(n.saturating_sub(1).min(r.len_lines() - 1)),
                                anchor: None,
                            };
                            self.close_prompt();
                        }
                    }
                    Prompt::Search => {
                        let reverse = key.modifiers.contains(M::SHIFT);
                        let pos = self.document.editor.buffer.cursor.pos;
                        let from = if reverse {
                            pos
                        } else if pos == self.document.editor.buffer.doc.rope.len_chars() {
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
                    if self.prompt == Prompt::Open {
                        self.paths.pending_action = None;
                        self.refresh_paths();
                    } else if self.prompt == Prompt::Search {
                        self.document.editor.buffer.cursor = Cursor {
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
                    self.document
                        .editor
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
        if self.opening.is_some() && key.code == K::Esc && self.prompt != Prompt::HostKey {
            self.opening = None;
            self.loading = false;
            self.close_prompt();
            self.status = "Open cancelled".into();
            return;
        }
        if matches!(self.prompt, Prompt::None | Prompt::Browser) {
            let ctrl = key.modifiers == M::CONTROL;
            match key.code {
                K::Char('q' | 'w') if ctrl && !self.loading => {
                    let finish = if key.code == K::Char('q') {
                        Finish::Quit
                    } else {
                        Finish::Close
                    };
                    if self.saving {
                        self.finish = Some(finish);
                    } else {
                        self.request_finish(finish);
                    }
                    return;
                }
                K::Char(digit @ '1'..='9') if ctrl || key.modifiers == M::ALT => {
                    self.switch_tab(digit as usize - '1' as usize);
                    return;
                }
                K::PageUp | K::PageDown if ctrl && !self.tabs.is_empty() => {
                    let count = self.tabs.len() + 1;
                    let next = if key.code == K::PageUp {
                        (self.tab + count - 1) % count
                    } else {
                        (self.tab + 1) % count
                    };
                    self.switch_tab(next);
                    return;
                }
                _ => {}
            }
        }
        if !self.loading && matches!(self.prompt, Prompt::None | Prompt::Browser) {
            let ctrl = key.modifiers.contains(M::CONTROL);
            let shifted = key.modifiers.contains(M::SHIFT);
            match key.code {
                K::F(6) | K::Char('z') if key.code == K::F(6) || key.modifiers == M::ALT => {
                    self.code.dismiss();
                    self.document.editor.toggle_wrap();
                    self.status = if self.document.editor.soft_wrap {
                        "Soft wrap on"
                    } else {
                        "Soft wrap off"
                    }
                    .into();
                    return;
                }
                K::F(2) => {
                    self.code.dismiss();
                    self.welcome = false;
                    self.toggle_browser();
                    return;
                }
                K::Char('e' | 'E') if ctrl && shifted => {
                    self.code.dismiss();
                    self.welcome = false;
                    self.toggle_browser();
                    return;
                }
                K::F(3) if self.browser.visible && self.has_document() => {
                    self.code.dismiss();
                    self.focus_browser();
                    return;
                }
                K::Char('e') if ctrl => {
                    self.code.dismiss();
                    self.welcome = false;
                    self.focus_browser();
                    return;
                }
                K::Char('t') if ctrl => {
                    self.code.dismiss();
                    self.welcome = false;
                    self.open_finder();
                    return;
                }
                K::F(4) if !self.saving => {
                    self.open_project_picker(ProjectMode::Search);
                    return;
                }
                K::Char('f' | 'F') if ctrl && shifted && !self.saving => {
                    self.open_project_picker(ProjectMode::Search);
                    return;
                }
                K::Char('p') if ctrl && !self.saving => {
                    self.open_project_picker(ProjectMode::QuickOpen);
                    return;
                }
                K::Char('k' | 'r')
                    if ctrl
                        && (key.code == K::Char('k')
                            || self.remote_file && self.document.path.is_some()) =>
                {
                    self.code.dismiss();
                    self.welcome = false;
                    self.input.clear();
                    self.status.clear();
                    self.prompt = if key.code == K::Char('k') {
                        Prompt::Ssh
                    } else {
                        Prompt::Recovery
                    };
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
        if self.loading {
            return;
        }
        self.welcome = false;
        self.status.clear();
        if key.modifiers.contains(M::CONTROL) {
            self.document.editor.buffer.break_group();
            match key.code {
                K::Char('o') if self.remote_file => {
                    let directory = self
                        .document
                        .path
                        .as_deref()
                        .and_then(Path::parent)
                        .unwrap_or_else(|| self.working_directory());
                    self.browse(directory.to_owned());
                }
                K::Char('o') => self.open_finder(),
                K::Left | K::Right => self
                    .document
                    .editor
                    .word_movement(key.code == K::Right, key.modifiers.contains(M::SHIFT)),
                K::Backspace | K::Char('h')
                    if !self.remote_file || self.document.path.is_some() =>
                {
                    self.delete(true, false);
                }
                K::Char('a') => self.document.editor.select_all(),
                K::Char('c') => {
                    let range = self.document.editor.buffer.cursor.selection();
                    if !range.is_empty() {
                        let text = String::from(self.document.editor.buffer.doc.rope.slice(range));
                        self.clipboard.copy(&self.worker, text.into());
                    }
                }
                K::Char('v')
                    if !self.document.editor.read_only
                        && (!self.remote_file || self.document.path.is_some()) =>
                {
                    self.clipboard_document = self.code.document;
                    if let Some(text) = self.clipboard.paste(&self.worker) {
                        self.paste(&text);
                    }
                }
                K::Char(' ') => self.request_code_tools(CompletionTrigger::Manual),
                K::Char('s') => self.save(false),
                K::Char('z' | 'y') if !self.document.editor.read_only => self
                    .document
                    .editor
                    .buffer
                    .history(key.code == K::Char('y')),
                K::Char('f' | 'g') => {
                    self.input.clear();
                    self.search_origin = self.document.editor.buffer.cursor.pos;
                    self.prompt = if key.code == K::Char('f') {
                        Prompt::Search
                    } else {
                        Prompt::Line
                    };
                }
                _ => {}
            }
        } else if !key.modifiers.contains(M::ALT)
            && (!self.remote_file || self.document.path.is_some())
        {
            match key.code {
                K::Char(c) => {
                    self.document
                        .editor
                        .edit(c.encode_utf8(&mut [0; 4]), None, true);
                    let doc = &self.document.editor.buffer.doc.rope;
                    let pos = self.document.editor.buffer.cursor.pos;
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
                K::F(1) => self.request_lsp_action(Action::Hover),
                K::F(8) => self.open_diagnostics(),
                K::F(10) => self.request_lsp_action(Action::Format),
                K::F(12) => self.request_lsp_action(Action::Definition),
                K::Tab => self.document.editor.edit("\t", None, false),
                K::Enter => {
                    let r = &self.document.editor.buffer.doc.rope;
                    let line = r.line(0);
                    let crlf =
                        line.len_chars() >= 2 && line.slice(line.len_chars() - 2..) == "\r\n";
                    self.document
                        .editor
                        .edit(if crlf { "\r\n" } else { "\n" }, None, false);
                }
                K::Backspace | K::Delete => {
                    self.delete(false, key.code == K::Delete);
                }
                _ => self.document.editor.movement(
                    key.code,
                    key.modifiers.contains(M::SHIFT),
                    page.saturating_sub(usize::from(!self.tabs.is_empty())),
                ),
            }
        }
    }
    fn delete(&mut self, word: bool, forward: bool) {
        let version = self.document.editor.buffer.doc.version;
        if word {
            self.document.editor.delete_word_backward();
        } else {
            self.document.editor.edit("", Some(forward), false);
        }
        let pos = self.document.editor.buffer.cursor.pos;
        if self.document.editor.buffer.doc.version != version
            && pos > 0
            && identifier_character(self.document.editor.buffer.doc.rope.char(pos - 1))
        {
            self.request_code_tools(CompletionTrigger::Automatic);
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
        if let Some(picker) = &mut self.project {
            picker
                .input
                .extend(text.chars().filter(|ch| !ch.is_control()));
            picker.edited();
            return;
        }
        if matches!(self.prompt, Prompt::Open | Prompt::Ssh | Prompt::NewFile) {
            self.input
                .extend(text.chars().filter(|ch| !ch.is_control()));
            if self.prompt == Prompt::Open {
                self.paths.pending_action = None;
                self.refresh_paths();
            }
            return;
        }
        if !text.is_empty()
            && !self.loading
            && self.prompt == Prompt::None
            && (!self.remote_file || self.document.path.is_some())
        {
            self.welcome = false;
            self.document.editor.edit(text, None, false);
        }
    }

    fn draw_tabs(&self, screen: &mut Screen) -> usize {
        use blaze::render::style::{Color, Style};
        use unicode_width::UnicodeWidthChar;
        let (width, height) = screen.size();
        if self.tabs.is_empty() || width == 0 || height < 3 {
            return 0;
        }
        let count = self.tabs.len() + 1;
        let slot = (width / count.min(5)).clamp(12, 24).min(width);
        let visible = width / slot;
        let first = self.tab.saturating_add(1).saturating_sub(visible);
        for (offset, doc) in self.documents().skip(first).take(visible).enumerate() {
            let index = first + offset;
            let start = offset * slot;
            let end = start + slot;
            let style = Style {
                fg: Color::Indexed(255),
                bg: Color::Indexed(if index == self.tab { 24 } else { 235 }),
                ..Default::default()
            };
            for x in start..end {
                screen.put(x, 0, ' ', style);
            }
            let name = doc
                .path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy())
                .unwrap_or_else(|| "Untitled".into());
            let label = format!("{} {name}", index + 1);
            let mut x = start;
            let limit = end.saturating_sub(1 + usize::from(doc.dirty()));
            for ch in label.chars() {
                if x >= limit || x + ch.width().unwrap_or(0) > limit {
                    break;
                }
                x += screen.put(x, 0, ch, style);
            }
            if doc.dirty() {
                screen.put(x, 0, '*', style);
            }
        }
        1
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
        if let Some(picker) = &self.project {
            return picker.draw(s);
        }
        if self.prompt == Prompt::LspInfo {
            if let Some(panel) = &mut self.code.panel {
                return panel.draw(s);
            }
        }
        let (w, h) = s.size();
        let top_edge = self.draw_tabs(s);
        let tree_focused = matches!(self.prompt, Prompt::Browser | Prompt::NewFile);
        let tree_width = if self.browser.visible && (w >= 45 || tree_focused) {
            if w < 45 || !self.has_document() {
                w
            } else {
                (w / 3).clamp(16, 32)
            }
        } else {
            0
        };
        let tree_cursor = if tree_width > 0 {
            self.browser.draw(s, tree_width, top_edge, tree_focused)
        } else {
            0
        };
        let cursor = if tree_width < w {
            self.document.editor.draw_at(s, tree_width, top_edge)
        } else {
            (0, tree_cursor)
        };
        if tree_focused {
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
            return (0, tree_cursor);
        }
        self.schedule_highlights(h.saturating_sub(1 + top_edge));
        self.request_code_tools(CompletionTrigger::Sync);
        if self.prompt == Prompt::None {
            self.draw_completion(s, cursor, tree_width, top_edge);
        } else if self.prompt == Prompt::Open {
            self.paths.draw(s, top_edge);
            return path_completion::draw_prompt(s, &self.input, &self.status);
        }

        let (line, col) = self.document.editor.location();
        let wrap = if self.document.editor.soft_wrap {
            "Wrap | "
        } else {
            ""
        };
        let right = format_args!("{wrap}Ln {}, Col {} | UTF-8 | {}µs", line + 1, col + 1, us);
        let prompt = match self.prompt {
            Prompt::Ssh => "SSH host or URL: ",
            Prompt::Switch => "Switch with unsaved changes? [S]ave all  [D]iscard all  [C]ancel",
            Prompt::Quit => "Unsaved changes: [S]ave all  [D]iscard all  [C]ancel",
            Prompt::Close => "Close tab with unsaved changes? [S]ave  [D]iscard  [C]ancel",
            Prompt::Conflict => "File changed: [O]verwrite  [R]eload  [C]ancel",
            Prompt::Path => "Save as: ",
            Prompt::Line => "Go to line: ",
            Prompt::Search => "Find: ",
            Prompt::HostKey => "Accept host key? [y/N]",
            Prompt::Recovery => "Local copy path: ",
            Prompt::Browser
            | Prompt::NewFile
            | Prompt::Open
            | Prompt::Project
            | Prompt::LspInfo => "",
            Prompt::None => "",
        };
        if self.prompt != Prompt::None {
            let input = if matches!(
                self.prompt,
                Prompt::Ssh | Prompt::Recovery | Prompt::Path | Prompt::Line | Prompt::Search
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
                Prompt::Ssh | Prompt::Recovery | Prompt::Search | Prompt::Path | Prompt::Line
            ) {
                use unicode_width::UnicodeWidthStr;
                return (prompt.width() + input.width(), s.size().1.saturating_sub(1));
            }
        } else {
            let name = self
                .document
                .path
                .as_ref()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy())
                .unwrap_or("Untitled".into());
            let flag = if self.document.editor.read_only {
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
            let count = self
                .diagnostics()
                .map_or(0, |diagnostics| diagnostics.items.len());
            let problems = match count {
                0 => String::new(),
                1 => " | 1 diagnostic".into(),
                n => format!(" | {n} diagnostics"),
            };
            status_line(
                s,
                format_args!(
                    "[🔥 BLAZE] {name}{flag} {} {}{lsp}{code}{problems}",
                    self.status, self.ssh_status
                ),
                right,
            );
        }
        cursor
    }
}
