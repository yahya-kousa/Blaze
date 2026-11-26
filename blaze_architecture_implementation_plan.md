# BLAZE — Master Architecture & Implementation Specification

> **Purpose of this document:** This is the single source of truth for building **Blaze**, a lean, ultra-fast, terminal-native (TUI) text editor written in **Rust**, featuring a `ropey`-backed Copy-on-Write buffer engine, a custom zero-allocation double-buffered cell-diff renderer, a native headless SSH remote daemon (`blaze --daemon`), incremental Tree-sitter syntax highlighting, and async LSP autocomplete.
>
> **Identity & Branding:** **Blaze** (simple cartoon fire logo / ASCII flame emblem) — a low-latency terminal text editor.

## 1. Non-Negotiable Engineering Guardrails (Read First)

This project is a flagship systems-engineering codebase targeting **low-latency systems, distributed/networked infrastructure, OS internals, and security**. The coding agent MUST adhere strictly to these rules:

1. **Keep the Core Systems Custom; Use Proven Plumbing Where Appropriate:**

   * **FORBIDDEN:** `ratatui`, `tui`, `cursive`, `ssh2` (C-bound blocking libssh2).

   * **REQUIRED FROM SCRATCH:** Write the **double-buffered cell-diff ANSI renderer**, the **binary SSH daemon RPC protocol (`blaze --daemon`)**, the **delta-sync & SHA-256 conflict engine**, and the **JSON-RPC 2.0 LSP framer** from scratch.

   * **ALLOWED PLUMBING:** `ropey` (B-Tree Rope text buffer with $O(1)$ CoW clones and SIMD line/UTF-16 indexing), `crossterm` (strictly for raw mode, alternate screen, and terminal input/resize events), `memmap2`, `memchr`, `unicode-width`, `unicode-segmentation`, `tokio`, `russh`, `ssh2-config`, `sha2`, `serde`, `serde_json`, `bincode`, `tree-sitter`, `clap`, `criterion`.

2. **Strict Frame-Budget Isolation:** The main UI thread MUST NEVER perform blocking disk I/O, network I/O, SSH handshakes, heavy Tree-sitter parses, or LSP reads. Target p99 input-to-render frame latency: **< 2ms** (ideally < 500µs).

3. **Zero Silent Data Loss & Strict Security:** Never bypass SSH host-key verification. Never silently overwrite a modified remote or local file. Never leave the user's terminal trapped in raw mode on crash/panic.

4. **Invariants Over Shortcuts:** Every core subsystem (Buffer wrapper, Screen diffing, binary RPC framing, conflict detection, and LSP framing) must ship with unit tests, stress tests, and benchmarks.

## 2. Locked-In Architectural Decisions

| \# | Subsystem | Locked-In Decision | Key Rationale & Invariants | 
| ----- | ----- | ----- | ----- | 
| **1** | **Text Buffer** | **`ropey::Rope` B-Tree Rope** (wrapped in custom `Buffer` engine) | Production-grade B-Tree Rope with SIMD-accelerated newline/UTF-16 indexing and $O(1)$ **Copy-on-Write `.clone()` snapshots** for background threads and undo/redo, freeing sprint time to deepen the SSH daemon, delta sync, and renderer. | 
| **2** | **Concurrency** | **Sync UI Thread + Background Tokio Runtime** | Main thread exclusively owns terminal + active `Buffer` for deterministic <2ms frames. Background multi-threaded Tokio runtime handles SSH, daemon RPC, disk I/O, Tree-sitter, and LSP via bounded channels. | 
| **3** | **Renderer** | **Custom Double-Buffered 1D `Vec<Cell>` Diff + DEC 2026** | Flat 1D `front` and `back` cell grids; skip unchanged cells; track cursor `(cx, cy)` and SGR style; wrap in Synchronized Output (`\x1b[?2026h` ... `\x1b[?2026l`); flush entire frame in **one `write_all()` syscall**. | 
| **4** | **SSH Remote** | **Headless Remote Daemon (`blaze --daemon`) over `russh`** | Local TUI opens an SSH exec channel running `blaze --daemon` on the remote host and speaks length-prefixed `bincode` RPC over stdin/stdout. Enables 0ms local-feel editing, delta syncs, remote file ops, and remote LSP proxying. | 
| **5** | **Keybindings** | **Modeless (`micro` / VS Code style)** | Zero learning curve (`Ctrl+S`, `Ctrl+Q`, `Ctrl+F`, `Ctrl+Z`, `Ctrl+Y`, `Tab` autocomplete). Clean, data-driven key dispatch table. | 
| **6** | **Large Files** | **Hybrid Loader (`Vec<u8>` < 64MB, `mmap` / streaming `RopeBuilder` $\ge$ 64MB)** | Eliminates `SIGBUS` crash risk on external truncation for 99% of source files while loading large files efficiently without double-buffering the entire file in RAM. | 
| **7** | **Byte Storage** | **Valid UTF-8 (`ropey`) + Read-Only Binary Fallback** | Tree-sitter, LSP, `ropey`, and `unicode-width` require valid UTF-8. Validate UTF-8 on load; if a file contains invalid UTF-8/binary bytes, open in safe read-only lossy mode rather than panicking or corrupting bytes on save. | 
| **8** | **SSH Security** | **Strict (`known_hosts` + `ssh-agent` + SHA-256 Conflict Check + Reconnect)** | Parse `~/.ssh/config` and `~/.ssh/known_hosts`. Reject mismatched keys loudly; prompt on unknown keys. Detect remote concurrent edits via `mtime` + SHA-256 before save. Auto-reconnect on dropped connections with emergency local save fallback. | 
| **9** | **Terminal Safety** | **RAII `TerminalGuard` + Panic Hook + Signal Handling** | Guarantees clean terminal restoration on normal exit, `SIGTERM`, or `panic!`. Cleanly handles `SIGWINCH` resizes. | 

## 3. Cargo Configuration (`Cargo.toml`)

```toml
[package]
name = "blaze"
version = "0.1.0"
edition = "2021"
description = "Blazing-fast TUI text editor with double-buffered diff renderer and headless SSH daemon"

[dependencies]
# CLI & Terminal Plumbing
clap = { version = "4", features = ["derive"] }
crossterm = "0.28"
unicode-width = "0.2"
unicode-segmentation = "1.12"

# Text Buffer, Storage, SIMD Search & Integrity
ropey = "1.6"
memmap2 = "0.9"
memchr = "2.7"
sha2 = "0.10"

# Async Runtime, Pure-Rust SSH & Binary RPC
tokio = { version = "1", features = ["rt-multi-thread", "io-util", "process", "sync", "time", "macros"] }
russh = "0.46"
russh-keys = "0.46"
ssh2-config = "0.4"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
bincode = "1.3"

# Incremental Syntax Highlighting (add grammar crates per supported language)
tree-sitter = "0.24"
tree-sitter-rust = "0.23"
tree-sitter-c = "0.23"
tree-sitter-cpp = "0.23"
tree-sitter-python = "0.23"

# Error Handling & Logging (log strictly to a file, NEVER stdout/stderr in TUI mode)
anyhow = "1"
thiserror = "2"

[dev-dependencies]
criterion = { version = "0.5", features = ["html_reports"] }
tempfile = "3"

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
panic = "unwind" # Keep unwind so custom panic hook can restore terminal cleanly!
strip = "symbols"

[[bench]]
name = "render_bench"
harness = false

[[bench]]
name = "rpc_bench"
harness = false
```

> **CRITICAL RELEASE PROFILE NOTE:** Keep `panic = "unwind"` (do NOT set `panic = "abort"`), otherwise the custom panic hook that restores the user's terminal from raw mode may not run cleanly across all panic paths.

## 4. Complete Module & Directory Layout

```text
blaze/
├── Cargo.toml
├── benches/
│   ├── render_bench.rs        # Criterion: full-frame & incremental diff render times
│   └── rpc_bench.rs           # Criterion: binary daemon RPC framing & delta-sync throughput
├── tests/
│   ├── buffer_invariants.rs   # UTF-8/grapheme cursor ops, undo/redo, bounded long-line slicing
│   ├── local_backend.rs       # Atomic save, permissions, conflict detection, hybrid loader
│   └── daemon_rpc.rs          # Loopback binary RPC framing, delta sync, conflict rejection
└── src/
    ├── main.rs                # CLI entry: local file, `ssh://user@host/path`, or `--daemon`
    ├── terminal.rs            # RAII TerminalGuard, panic hook, DEC 2026 helpers
    ├── app.rs                 # Sync UI event loop, modeless keymap, modal prompts, status bar
    ├── editor.rs              # Editor state: Buffer, cursor, selection, viewport, search state
    ├── buffer/
    │   ├── mod.rs             # Buffer & BufferSnapshot wrapping ropey::Rope, undo/redo, deltas
    │   └── search.rs          # SIMD memchr::memmem search across Rope::chunks() with overlap
    ├── render/
    │   ├── mod.rs             # Layout composition: gutter, viewport, status bar, popups, flame logo
    │   ├── screen.rs          # Double-buffered 1D Vec<Cell>, ANSI diff emitter, single write()
    │   └── style.rs           # Packed Cell, Color, Modifiers (Copy, PartialEq, Eq)
    ├── backend/
    │   ├── mod.rs             # FileBackend trait, BgCommand & UiEvent channel messages
    │   ├── local.rs           # Hybrid <64MB Vec / >=64MB mmap+RopeBuilder loader, atomic save
    │   └── ssh.rs             # Strict russh client, ssh2-config, known_hosts, keepalive, reconnect
    ├── daemon/
    │   ├── mod.rs             # `blaze --daemon` headless server loop over stdin/stdout
    │   └── protocol.rs        # Length-prefixed bincode framing + DaemonRequest/DaemonResponse
    ├── syntax/
    │   ├── mod.rs             # Incremental Tree-sitter parser + viewport-only highlight spans
    │   └── themes.rs          # Syntax capture name -> Style mapping
    └── lsp/
        ├── mod.rs             # Background LSP client manager, doc_version tracking, crash recovery
        ├── rpc.rs             # JSON-RPC 2.0 Content-Length framing over async AsyncRead/AsyncWrite
        └── local_complete.rs  # Zero-dependency fallback prefix completion over current buffer
```

## 5. Deep-Dive Subsystem Specifications

### Subsystem A: Terminal Resilience (`src/terminal.rs`)

* **RAII `TerminalGuard`:**

  * On `TerminalGuard::enter()`: enables raw mode (`crossterm::terminal::enable_raw_mode`), enters alternate screen (`\x1b[?1049h`), hides cursor during redraws, enables bracketed paste (`\x1b[?2004h`).

  * On `Drop`: disables bracketed paste (`\x1b[?2004l`), shows cursor (`\x1b[?25h`), leaves alternate screen (`\x1b[?1049l`), disables raw mode, flushes `stdout`.

* **Panic Hook:**

  * Install a custom `std::panic::set_hook` *before* entering the event loop. The hook invokes the exact same raw-mode teardown sequence to `stdout` before delegating to the default panic printer so stack traces are readable and the shell is never corrupted.

* **Logging Rule:** Never `println!` or `eprintln!` while the TUI is active. All debug/error logs go to a rotating file (e.g., `/tmp/blaze.log` when `BLAZE_LOG=1` is set).

### Subsystem B: Double-Buffered Cell-Diff Renderer (`src/render/`)

* **Packed `Cell` Struct (`style.rs`):**

  ```rust
  #[derive(Clone, Copy, PartialEq, Eq, Debug)]
  pub struct Cell {
      pub ch: char,          // Primary display char (or ' ' for empty, '\0' for wide-char continuation)
      pub fg: Color,         // Enum: Reset | Indexed(u8) | Rgb(u8, u8, u8)
      pub bg: Color,
      pub mods: Modifiers,   // Bitflags u8: BOLD | ITALIC | UNDERLINE | DIM | REVERSED
  }
  ```

* **1D Flat Grids (`screen.rs`):**

  * `front: Vec<Cell>` and `back: Vec<Cell>` of length `width * height`, indexed via `y * width + x`.

  * Reusable `out_buf: Vec<u8>` pre-allocated (e.g., `64 * 1024` bytes) and cleared via `out_buf.clear()` each frame — **zero heap allocations on the hot render path**.

* **Diff & Flush Algorithm:**

  1. Write `\x1b[?2026h` (Begin Synchronized Update) and `\x1b[?25l` (Hide Cursor) into `out_buf`.

  2. Track `last_cursor: Option<(u16, u16)>` and `active_style: Option<(Color, Color, Modifiers)>`.

  3. Iterate `y` in `0..height`, `x` in `0..width`:

     * If `front[idx] == back[idx]` (and not forced full redraw), skip.

     * Skip wide-char continuation cells (`ch == '\0'`), ensuring that overwriting half of a 2-column emoji/CJK character marks its adjacent cell dirty too.

     * Emit `\x1b[{y+1};{x+1}H` **only** if `last_cursor != Some((x, y))`.

     * Emit minimal SGR escape sequence **only** if cell style differs from `active_style`.

     * Push UTF-8 bytes of `cell.ch` into `out_buf`; advance `last_cursor` by `unicode_width(cell.ch)`.

  4. Position the visible terminal cursor at the active editor cursor `(cursor_x, cursor_y)` and emit `\x1b[?25h` (Show Cursor) + `\x1b[?2026l` (End Synchronized Update).

  5. Perform **one single** `stdout.lock().write_all(&self.out_buf)` + `flush()`.

  6. `std::mem::swap(&mut self.front, &mut self.back)`.

* **Resize Handling:** On `Event::Resize(w, h)`, resize both `front` and `back` to `w * h`, fill `front` with a sentinel/dirty state to force a clean full redraw on the next frame.

### Subsystem C: `ropey`-Backed Buffer Engine (`src/buffer/`)

* **Core Wrapper (`buffer/mod.rs`):**

  ```rust
  #[derive(Clone)]
  pub struct BufferSnapshot {
      pub rope: ropey::Rope, // O(1) Copy-on-Write Arc clone
      pub version: u64,
  }
  ```

  * Wraps `ropey::Rope` with a monotonically increasing `version: u64`, an `undo_stack` / `redo_stack`, and a pending `edit_log: Vec<ByteDelta>` for delta-based remote daemon syncs and incremental Tree-sitter / LSP updates.

* **Zero-Copy $O(1)$ Snapshots & Undo/Redo:**

  * `ropey::Rope::clone()` is $O(1)$ (clones the root `Arc` with Copy-on-Write structural sharing).

  * Handing a `BufferSnapshot` to the background Tokio runtime for saving, Tree-sitter parsing, or LSP sync requires **zero locks and zero text copying**.

  * Undo/redo pushes coalesced `(Rope, CursorState)` snapshots onto `undo_stack` with minimal memory overhead.

* **LSP & Line Indexing:**

  * Use `rope.line_to_char()`, `rope.char_to_line()`, and `rope.char_to_utf16_cu()` for $O(\log n)$ line jumps and UTF-8 $\leftrightarrow$ UTF-16 LSP position conversions.

* **Pathological Single-Line Protection (100MB Minified JSON):**

  * Provide `line_slice_bounded(line_idx, col_char_offset, max_chars)` using `rope.line(line_idx)` + `.slice(start..end)` capped to `viewport_width * 4` chars so the renderer NEVER scans or allocates an entire 100MB line just to draw 120 columns.

* **SIMD Search (`buffer/search.rs`):**

  * Iterate `rope.chunks()` with `memchr::memmem::Finder` (AVX2/NEON) plus a tiny `needle.len() - 1` boundary overlap buffer to catch matches spanning two adjacent rope chunks without allocating a contiguous `String`.

### Subsystem D: Concurrency & Channel Protocol (`src/app.rs`, `src/backend/mod.rs`)

* **Thread Ownership:**

  * **Main Thread (Sync):** Runs the `crossterm::event::poll(Duration::from_millis(4))` loop, drains `ui_rx.try_recv()`, mutates `Editor` / `Buffer`, renders frame, tracks `last_frame_us: u64`.

  * **Background Runtime (Tokio multi-thread):** Spawned once at startup. Owns `LocalBackend` / `SshBackend`, `SyntaxWorker`, and `LspManager`.

* **Bounded Channels (`tokio::sync::mpsc` / `std::sync::mpsc`):**

  ```rust
  pub enum BgCommand {
      // File I/O & Remote Daemon
      SaveFile {
          snapshot: BufferSnapshot,
          deltas: Vec<ByteDelta>,
          expected_sha256: [u8; 32],
          force: bool,
      },
      ReloadFile,
      ConfirmHostKey { fingerprint: String, accept: bool },

      // Syntax Highlighting
      ParseViewport { snapshot: BufferSnapshot, first_visible_line: usize, last_visible_line: usize },

      // LSP
      LspDidOpen { uri: String, language_id: String, snapshot: BufferSnapshot },
      LspDidChange { version: u64, edits: Vec<TextEditDelta>, snapshot: BufferSnapshot },
      LspRequestCompletion { version: u64, line: u32, utf16_col: u32 },
      LspRestart,

      Shutdown,
  }

  pub enum UiEvent {
      FileLoaded { rope: ropey::Rope, sha256: [u8; 32], mtime: u64, read_only: bool, warning: Option<String> },
      SaveSucceeded { new_sha256: [u8; 32], new_mtime: u64, elapsed_ms: u64 },
      SaveConflict { remote_sha256: [u8; 32], message: String },
      SaveFailed { error: String, offer_local_emergency_save: bool },
      HostKeyPrompt { host: String, key_type: String, fingerprint: String },
      SshStatusChanged(SshConnectionState),
      HighlightsReady { version: u64, first_line: usize, spans: Vec<HighlightSpan> },
      LspCompletions { version: u64, items: Vec<CompletionItem> },
      LspDiagnostics { version: u64, diagnostics: Vec<Diagnostic> },
      LspStatusChanged(LspState),
  }
  ```

* **Version Stamping Rule:** Every mutation to `Buffer` increments `doc_version: u64`. The UI thread **discards** any `HighlightsReady`, `LspCompletions`, or `LspDiagnostics` whose `version != current_doc_version` (or applies stale highlights only as a temporary visual fallback until fresh spans arrive).

### Subsystem E: Local Hybrid File Backend (`src/backend/local.rs`)

* **Threshold:** `const MMAP_THRESHOLD_BYTES: u64 = 64 * 1024 * 1024;` (64 MiB).

* **Loading:**

  * `< 64 MiB`: Read directly via `std::fs::read(&path)` into `Vec<u8>`. Completely immune to `SIGBUS` if external tools (`git checkout`, formatters) truncate the file. Compute `SHA-256`, validate UTF-8, and build `ropey::Rope::from_str`.

  * `>= 64 MiB`: Open read-only via `memmap2::Mmap::map(&file)` (or chunked `BufReader`), hash in 64KB chunks, and stream directly into `ropey::RopeBuilder::new()` without allocating a second full-file `Vec<u8>` copy.

  * **UTF-8 Check:** Validate UTF-8. If invalid, convert lossily for display, set `read_only = true`, and show a status-bar warning (`[BINARY / NON-UTF8: READ-ONLY]`) so saving can never silently corrupt binary files.

* **Integrity Tracking:** Record `SHA-256` and `mtime` on load. Before saving (unless `force == true`), re-stat and verify the file on disk has not changed externally; if it has, emit `UiEvent::SaveConflict`.

* **Atomic Save:**

  1. Create temporary file in the **same directory** (`.blaze.<filename>.tmp.<pid>`) so `rename()` is guaranteed to be on the same filesystem/mount.

  2. Copy original Unix file permissions (`mode`) onto the temp file.

  3. Stream `snapshot.rope.write_to(&mut buf_writer)` directly to disk, then call `file.sync_all()` (`fsync`).

  4. Atomically `std::fs::rename(tmp_path, target_path)`.

### Subsystem F: Headless Remote Daemon & Strict SSH (`src/daemon/`, `src/backend/ssh.rs`)

#### 1. Invocation Modes (`src/main.rs`)

* `blaze <local_path>` — Local TUI mode.

* `blaze ssh://[user@]host[:port]/path/to/file` — Remote SSH TUI mode.

* `blaze --daemon` — Headless server mode (reads binary RPC frames from `stdin`, writes binary RPC responses to `stdout`, logs strictly to file if enabled).

#### 2. Binary RPC Wire Protocol (`src/daemon/protocol.rs`)

* **Framing:** `[u32 Little-Endian payload length][bincode-serialized payload]`. Enforce a hard max frame size (e.g., `128 MiB`) to prevent OOM on corrupted streams.

* **Message Types:**

  ```rust
  #[derive(Serialize, Deserialize, Debug, Clone)]
  pub struct ByteDelta {
      pub start_byte: usize,
      pub end_byte: usize,
      pub replacement: String,
  }

  #[derive(Serialize, Deserialize, Debug)]
  pub enum SavePayload {
      Deltas(Vec<ByteDelta>), // Bandwidth-optimal for normal edits over high-latency links
      FullBytes(Vec<u8>),     // Fallback after reconnect or massive edits
  }

  #[derive(Serialize, Deserialize, Debug)]
  pub enum DaemonRequest {
      Handshake { protocol_version: u32 },
      OpenFile { path: String },
      SaveFile {
          path: String,
          expected_sha256: [u8; 32],
          force: bool,
          payload: SavePayload,
      },
      StatFile { path: String },
      LspStart { language_id: String, root_uri: String },
      LspRawMessage { json_rpc: Vec<u8> }, // Proxies raw LSP JSON-RPC over the existing SSH channel!
      Ping,
  }

  #[derive(Serialize, Deserialize, Debug)]
  pub enum DaemonResponse {
      HandshakeAck { protocol_version: u32, remote_os: String },
      FileOpened { bytes: Vec<u8>, sha256: [u8; 32], mtime: u64, is_utf8: bool },
      SaveOk { new_sha256: [u8; 32], new_mtime: u64 },
      Conflict { current_sha256: [u8; 32], current_mtime: u64 },
      LspRawMessage { json_rpc: Vec<u8> },
      Pong,
      Error { code: u32, message: String },
  }
  ```

* **Daemon Behavior:** Maintains a remote `ropey::Rope` mirror per open file so `SavePayload::Deltas` applies in microseconds without transferring the whole file over SSH. Runs the exact same atomic-save and SHA-256 conflict-checking logic on the remote host. If `LspStart` is requested, the daemon spawns `rust-analyzer` / `clangd` / `pyright` on the remote machine and multiplexes its stdio over the binary RPC stream.

#### 3. Strict SSH Client (`src/backend/ssh.rs`)

* **Config Resolution:** Parse `~/.ssh/config` via `ssh2-config` to honor host aliases, `User`, `Port`, `HostName`, and `IdentityFile`.

* **Strict Host-Key Verification:**

  * Check remote server's public key against `~/.ssh/known_hosts`.

  * **Key Match:** Proceed automatically.

  * **Key Mismatch:** **ABORT IMMEDIATELY** with a loud security warning (potential MITM).

  * **Key Unknown (First-Seen):** Emit `UiEvent::HostKeyPrompt` with SHA-256 fingerprint; pause handshake until user explicitly confirms (`y/N`); if accepted, append to `~/.ssh/known_hosts`.

* **Authentication Order:**

  1. OpenSSH agent (`SSH_AUTH_SOCK`).

  2. Configured `IdentityFile` / default `~/.ssh/id_ed25519`, `~/.ssh/id_rsa`.

* **Resilience & Disconnect Recovery:**

  * Configure `russh` `keepalive_interval` (e.g., 15s) and `keepalive_max` (3).

  * If the SSH channel drops mid-session: keep the local `Buffer` completely intact, update status bar to `[SSH: RECONNECTING...]`, attempt transparent reconnect + daemon respawn (falling back to `SavePayload::FullBytes` on next save), and if the user tries to save while offline, offer an **emergency local save** (`Ctrl+R`) so zero keystrokes are ever lost.

### Subsystem G: Incremental Viewport-Only Syntax Highlighting (`src/syntax/mod.rs`)

* Runs on the background Tokio worker pool using an $O(1)$ `BufferSnapshot`.

* Maintains a `tree_sitter::Tree` per buffer. Feed `ropey::Rope` chunks directly into `parser.parse_with(...)` (zero contiguous `String` allocation) and pass `tree.edit(&InputEdit { ... })` before re-parsing so Tree-sitter re-parses only the changed AST subtree in microseconds.

* Use `QueryCursor::set_byte_range(viewport_start_byte..viewport_end_byte)` so highlight captures are computed **strictly for visible lines** (+ \~50 lines overscan).

* Send `UiEvent::HighlightsReady { version, first_line, spans }` back to the UI thread.

### Subsystem H: Async LSP Autocomplete (`src/lsp/`)

* **Framing (`rpc.rs`):** Implement standard LSP `Content-Length: <N>\r\n\r\n<JSON>` parser/writer over any `AsyncRead + AsyncWrite` (works identically for a local child process or a remote daemon-proxied stream).

* **Lifecycle:**

  * Auto-detect server by file extension (`.rs` -> `rust-analyzer`, `.c/.cpp/.h` -> `clangd`, `.py` -> `pyright-langserver --stdio`).

  * Send `initialize` -> `initialized` -> `textDocument/didOpen`.

  * Debounce `textDocument/didChange` (e.g., 30–50ms) and send incremental range edits using `ropey`'s $O(\log n)$ UTF-16 column conversion.

  * Trigger `textDocument/completion` on `.` / `::` / `->` or `Ctrl+Space`.

* **Crash Recovery & Graceful Degradation:**

  * Monitor child process exit status. If the LSP server crashes or isn't installed, automatically fall back to `local_complete.rs` (fast prefix scan of identifiers in the current `Buffer`) and show `[LSP: offline]` in the status bar without interrupting typing.

## 6. Modeless UX, Keybindings & Branding

* **Keybindings:**

  * `Ctrl+Q`: Quit (prompts if dirty: `[Save / Discard / Cancel]`)

  * `Ctrl+S`: Save (triggers conflict prompt if file changed externally)

  * `Ctrl+F`: Incremental `memchr` search bar (`Enter` next, `Shift+Enter` prev, `Esc` close)

  * `Ctrl+Z` / `Ctrl+Y`: Undo / Redo ($O(1)$ Rope clone swap)

  * `Ctrl+Space` / `Tab` (when popup open): Trigger / accept autocomplete; `Up`/`Down` navigate popup; `Esc` dismiss

  * `Ctrl+G`: Go to line ($O(\log n)$ jump via `rope.line_to_char`)

  * `Home` / `End` / `PageUp` / `PageDown` / Arrow keys + `Shift` selection

* **Status Bar (1 line at bottom):**

  * Left: `[🔥 BLAZE] filename.rs [+] | SSH: prod-01 (12ms)`

  * Right: `LSP: rust-analyzer | Ln 42, Col 18 | UTF-8 | 148µs` (live frame render time in microseconds!)

* **Empty Buffer Welcome Screen:** Subtle centered cartoon/ASCII flame logo with the version and a keybinding cheatsheet that disappears on the first keystroke.

## 7. Contingencies & Edge-Case Verification Matrix

Every item below MUST have an automated test or reproducible manual verification script:

| Edge Case / Hazard | Required Behavior | 
| ----- | ----- | 
| **Large Local File (250MB–500MB)** | Loads via streaming `RopeBuilder` without double-allocating; scrolling to line 5,000,000 completes in <2ms. | 
| **100MB Single-Line File (Minified JSON)** | Renderer caps horizontal scan to `viewport_width * 4` chars; UI stays responsive at <2ms/frame. | 
| **Binary / Invalid UTF-8 File** | Does not panic; opens in read-only lossy mode with clear banner; refuses destructive overwrite. | 
| **Multi-Byte UTF-8, Emojis (`🔥`), CJK** | Grapheme-cluster cursor movement (`unicode-segmentation`); accurate column width (`unicode-width`); no ghost cells when overwriting wide chars. | 
| **Panic Mid-Session** | Custom panic hook restores terminal cleanly; shell prompt works normally without running `reset`. | 
| **Terminal Resize (`SIGWINCH`)** | `front`/`back` grids reallocate cleanly; full redraw with zero tearing or out-of-bounds panics. | 
| **External File Modification (Local or Remote)** | SHA-256 mismatch blocks save and displays interactive `[Overwrite / Reload / Cancel]` prompt. | 
| **SSH Host-Key Mismatch** | Connection immediately aborted with MITM warning. | 
| **SSH Mid-Session Network Drop** | Local buffer preserved; status bar shows reconnecting; emergency local save available. | 
| **Rapid Typing During Slow LSP** | Stale `doc_version` completions silently dropped; never inserts corrupted text. | 
| **LSP Server Killed (`kill -9`)** | UI never freezes; degrades to local word completion; status bar offers restart. | 

## 8. 7-Day Milestone Execution Plan & Acceptance Gates

Build strictly in this order. **Do not advance to Day N+1 until Day N's verification gate passes (`cargo test`).**

* **Day 1 — Terminal Resilience & Custom Diff Renderer**

  * *Deliverables:* `main.rs`, `terminal.rs`, `render/style.rs`, `render/screen.rs`, `render/mod.rs` (status bar + ASCII flame logo + live `µs` frame timer).

  * *Gate:* Launch, resize rapidly, press `Ctrl+Q` -> clean terminal. Trigger a deliberate `panic!()` test -> terminal still restores cleanly. `render_bench` shows <500µs incremental frame time.

* **Day 2 — `ropey` Buffer Engine, Editor Core & Local Hybrid Backend**

  * *Deliverables:* `buffer/mod.rs`, `buffer/search.rs`, `editor.rs`, `app.rs`, `backend/mod.rs`, `backend/local.rs`.

  * *Gate:* `tests/buffer_invariants.rs` and `tests/local_backend.rs` pass. Open, edit, undo/redo, search (`Ctrl+F`), jump to line (`Ctrl+G`), and atomically save local files. Verify conflict detection when modifying the file in another terminal, and <2ms frame latency on a 50MB single-line test file.

* **Day 3 — Headless Daemon (`blaze --daemon`) & Binary Delta-Sync RPC**

  * *Deliverables:* `daemon/protocol.rs`, `daemon/mod.rs`, `tests/daemon_rpc.rs`, `benches/rpc_bench.rs`.

  * *Gate:* Loopback RPC tests pass for `Handshake`, `OpenFile`, `SaveFile` (both `Deltas` and `FullBytes`), SHA-256 `Conflict` rejection, and `LspRawMessage` multiplexing.

* **Day 4 — Strict SSH Transport (`russh`) & Reconnect Resilience**

  * *Deliverables:* `backend/ssh.rs` integrated into `app.rs` (including interactive `known_hosts` confirmation modal, conflict prompt, and offline emergency local save).

  * *Gate:* Edit a file over `blaze ssh://localhost/tmp/test.rs` using `russh` with real `known_hosts` verification, `SSH_AUTH_SOCK` auth, delta-only saves, and remote SHA-256 conflict detection.

* **Day 5 — Incremental Syntax Highlighting & Async Local/Remote LSP**

  * *Deliverables:* `syntax/mod.rs`, `syntax/themes.rs`, `lsp/rpc.rs`, `lsp/mod.rs`, `lsp/local_complete.rs`.

  * *Gate:* Opening a `.rs` file (locally or over SSH via the daemon) highlights only the visible viewport via Tree-sitter and serves real async completions from `rust-analyzer` (or local fallback if absent) in a floating popup without blocking typing.

* **Day 6 — Stress Testing, Fault Injection & Profiling**

  * *Deliverables:* Profile with `cargo flamegraph` / `perf`; eliminate any hot-path allocations in `render` and `buffer/search`; test simulated 150ms WAN latency (`tc netem`) and mid-session SSH drops.

  * *Gate:* Zero memory leaks, zero UI stalls under fault injection, all 11 items in the Edge-Case Verification Matrix verified.

* **Day 7 — Benchmarks & Documentation**

  * *Deliverables:* Reproducible benchmark scripts comparing **Blaze** vs `nano`, `micro`, and `nvim` on: (1) cold start time, (2) p50/p99 frame render latency, (3) stdout bytes per keystroke, (4) RSS memory footprint, and (5) local-feel editing latency & delta-sync bandwidth over 150ms RTT SSH. Write polished `README.md` with architecture diagram and benchmark tables.

## 9. Agent Working Rules

When executing this specification, the coding agent MUST:

1. **Work one milestone at a time**, writing clean, idiomatic Rust with zero `unwrap()` calls on user/network/file input (use `Result` / `anyhow` / `thiserror`).

2. **Never silently substitute forbidden crates** (`ratatui`, `tui`, `cursive`, `ssh2`) even if a task feels tedious.

3. **Run `cargo check`, `cargo clippy --all-targets`, and `cargo test`** at the end of every milestone and fix all warnings before proceeding.

4. **Preserve strict thread boundaries:** keep `Buffer` mutation strictly on the sync UI thread and all I/O/parsing/networking strictly on the background Tokio runtime.

5. **Measure before optimizing:** use `criterion` and the live `µs` status-bar frame timer to validate every performance claim with real numbers.
