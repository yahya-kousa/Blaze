# Blaze

<img src="packaging/blaze-icon.png" alt="Blaze flame logo" width="112" height="112">

Blaze is a Rust terminal editor for local files and SSH hosts. It keeps editing and rendering on the client, sends edit deltas when saving remotely, and offers syntax highlighting and autocomplete while you type.

## Install on Linux

Download the archive and matching checksum for your CPU from [GitHub Releases](https://github.com/yahya-kousa/Blaze/releases/latest). Choose `x86_64` for most Intel or AMD PCs, or `aarch64` for ARM64. In the download directory, run:

```sh
arch=$(uname -m)
sha256sum -c "blaze-linux-$arch.tar.gz.sha256"
tar -xzf "blaze-linux-$arch.tar.gz"
cd "blaze-linux-$arch"
./install.sh --set-default
```

The installer adds `blaze` to `~/.local/bin` and registers **Blaze** in the app launcher and your file manager’s **Open With** menu. The `--set-default` option makes Blaze open supported text, Markdown, and source files when you double-click them. Run `./install.sh` by itself to keep your current defaults. Put `~/.local/bin` on your shell’s `PATH` if needed.

The desktop launcher uses your configured terminal through `xdg-terminal-exec` if available, or finds an installed terminal such as Kitty, Foot, or Konsole.

```sh
blaze --version
blaze notes.md
blaze 'ssh://user@host/home/user/project/'
```

### Update on Linux

Run `blaze update` to install the latest stable GitHub release. This requires `curl`, `tar` with gzip support, and write access to the directory containing the executable. Blaze checks the archive’s SHA-256 checksum and the new binary’s version before replacing the executable. Restart open editors to use the update. Launcher files and file associations stay unchanged.

If you have v0.1.1 or earlier, install a newer build once using the archive or source instructions. To edit a file named `update`, run `blaze -- update`.

### Build from source

Use a recent stable Rust toolchain and a C compiler for the Tree-sitter grammars.

```sh
cargo build --release --locked
target/release/blaze notes.txt
target/release/blaze 'ssh://user@host/home/user/project/'
```

Run `./install.sh --set-default` from the source checkout to build and install for the current user.

To update from an existing checkout, run `git pull --ff-only` followed by `./install.sh`. For a binary install, download and verify the new archive as above and run its `./install.sh`. Both methods keep your current file associations. Restart Blaze and check `blaze --version`.

Pushing a version tag such as `v0.1.0` runs the [release workflow](.github/workflows/release.yml), which tests both Linux builds and publishes their archives and checksums.

Omit the path for a new local buffer. Opening a directory shows its file tree. Use **Up** and **Down** to select an entry, **Enter** to open a file or expand a folder, **Left** to collapse a folder or move to its parent entry, and **Backspace** to move the tree root up a directory. Press **n** to name a new file. Its first save creates it on disk.

Press **Ctrl+T** and start typing a file or directory path. Suggestions match case-insensitively. Use **Up** and **Down** to choose a suggestion, **Tab** to fill in its actual spelling, and **Enter** to open the path. Completing a directory adds a trailing slash so you can keep navigating. Relative paths start at the tree root when a tree is open. Use an absolute `file:///…` path to return from SSH to a local file or directory. **Ctrl+K** accepts a host, SSH alias, or URL and connects from inside the editor.

**Ctrl+P** opens fuzzy Quick Open. Type part of a filename or path, then use **Up/Down** and **Enter** to open it. **Ctrl+Shift+F** (or **F4**) opens project search. Enter a case-sensitive literal and press **Enter** to search, then choose a line and press **Enter** again to jump to the match. Both scan from the file tree root, the first opened file’s parent, or the current directory when starting locally without a file. The scanners skip hidden entries, symlinks, `target`, and `node_modules`. Text search skips binary, non-UTF-8, and files larger than 8 MiB. Over SSH, the daemon scans files on the host and streams back paths and matching lines. Update an installed remote Blaze binary to use these features.

Open multiple files in tabs in the current local or SSH workspace. Each tab keeps its edits and cursor position. **Ctrl+W** closes the current tab and prompts if it has unsaved changes. Changing workspaces or quitting prompts for unsaved changes across all tabs. Number shortcuts require a terminal that reports modified digits. **Ctrl+PageUp/PageDown** cycles through the tabs.

| Key | Action |
|---|---|
| Ctrl+S | Save |
| Ctrl+1–9 / Alt+1–9 | Switch to the corresponding tab |
| Ctrl+PageUp / Ctrl+PageDown | Switch to the previous / next tab |
| Ctrl+W | Close the current tab |
| Ctrl+Q | Quit with a prompt for unsaved changes |
| Ctrl+Z / Ctrl+Y | Undo / redo |
| Ctrl+F | Search forward. Enter and Shift+Enter move between matches |
| Ctrl+Shift+F / F4 | Find text across the project |
| Ctrl+G | Go to a line |
| Shift + arrow keys | Extend selection |
| Ctrl+Left / Ctrl+Right | Move by word |
| Ctrl+Shift+Left / Ctrl+Shift+Right | Extend the selection by word |
| Ctrl+Backspace | Delete the previous word or the active selection |
| Ctrl+A | Select the entire buffer |
| Ctrl+C / Ctrl+V | Copy the selection / paste at the cursor or replace the selection |
| Ctrl+P | Open a project file by fuzzy filename or path |
| Ctrl+T | Open a file or directory by path |
| Ctrl+K | Connect to an SSH host |
| Ctrl+Shift+E / F2 | Toggle the file tree |
| Ctrl+E / F3 | Move focus between the tree and the editor. Ctrl+E also opens a hidden tree |
| Ctrl+O | Open the current file’s directory during an SSH session |
| Ctrl+R | Save an emergency local copy of the remote buffer |
| Ctrl+Space | Request suggestions on demand |
| Up / Down, Tab, Esc | Navigate, accept, or dismiss suggestions |
| Alt+Z / F6 | Toggle soft wrap for the current tab (off by default). Long lines fit the editor width without inserting newlines. |
| F5 | Retry starting the language server |
| F1 | Show documentation for the symbol at the cursor |
| F8 | List diagnostics for the current buffer |
| F10 | Format the current buffer |
| F12 | Go to the symbol’s definition |

Blaze integrates with the system clipboard through macOS's `pbcopy` and `pbpaste`, `wl-clipboard` on Wayland, or `xclip` on X11. Without a clipboard helper, Ctrl+C and Ctrl+V work within the Blaze session. Terminal paste also works.

Kitty uses **Ctrl+Shift+E** for its URL picker and **Ctrl+Shift+Left/Right** to switch tabs. Add these lines to your local `kitty.conf` and reload with **Ctrl+Shift+F5** to pass the shortcuts through to Blaze. **F2** also toggles the file tree. [Kitty shortcut documentation](https://sw.kovidgoyal.net/kitty/mapping/#unmapping-default-shortcuts)

```conf
map ctrl+shift+e no_op
map ctrl+shift+left no_op
map ctrl+shift+right no_op
```

### Remote setup

The client verifies host keys against `known_hosts` using the local OpenSSH `ssh-keygen`. For a new host, compare the displayed SHA-256 fingerprint with a trusted value before accepting it. Authentication can use an SSH agent, an identity file, or the password prompt.

Blaze uses a compatible `blaze` already on the remote `PATH`, or it uploads a temporary copy when the local and remote platform match. Automatic upload supports x86-64 and ARM64 on Linux and macOS and requires compatible system libraries and a writable, executable temporary directory. For a different platform, place a compatible build on the remote `PATH`. Unsaved edits remain in the local buffer during a disconnect. Use **Ctrl+R** to write a recovery copy while offline.

### Code editing

Tree-sitter highlights Rust, C, C++, and Python. Completion uses `rust-analyzer`, `clangd`, or `pyright-langserver` on the machine holding the file and falls back to words in the buffer. Suggestions appear after a brief typing pause. Files above 8 MiB skip syntax highlighting and files above 4 MiB skip language-server integration. The remote RPC frame limit is 128 MiB.

Hover, go-to-definition, formatting, and diagnostics use the same local or SSH language server when it supports those features. Use **Up/Down** to read hover documentation or select a diagnostic, **Enter** to jump to the selected diagnostic, and **Esc** to return to editing. Formatting is one undoable edit. Go-to-definition opens the first returned file location in a tab.

For Rust files, run `rust-analyzer --version` to verify the language server is on the PATH Blaze uses. Install it on the SSH host when editing remotely. Press **F5** in Blaze after installing it. [rust-analyzer installation](https://rust-analyzer.github.io/book/rust_analyzer_binary.html)

## Architecture

```mermaid
flowchart LR
    Input[Terminal input] --> App[Editor and Ropey buffer]
    App --> Render[ANSI cell diff renderer]
    Render --> Terminal[Terminal]
    App -->|Versioned snapshots| Worker[Background workers]
    Worker --> Syntax[Tree-sitter and language server]
    Worker --> Files[Local atomic saves]
    Worker -->|Framed RPC over SSH| Daemon[Remote Blaze daemon]
    Daemon --> RemoteFiles[Remote files and language server]
```

The renderer redraws changed cells in synchronized batches. The editor passes versioned rope snapshots to background workers for search, highlighting, completion, and storage. The client drops stale completion responses. Local and remote saves check the current file against the expected content digest and use atomic replacement. After reconnecting, Blaze can resend a snapshot to restore its delta baseline.

## Benchmarks

The [benchmark harness](scripts/benchmark_editors.py) opens the same plain-text file in each editor in an 80×24 Linux pseudo-terminal. The startup metric measures a fresh process to visible file text with ordinary OS caching. The key metric measures from sending one byte to receiving the visible edit. Output size includes the rest of that repaint up to a 20 ms quiet interval. RSS is sampled after startup from Linux `/proc`. The timing includes PTY and harness overhead. Local results use 8 launches and 25 measured keystrokes per launch. SSH results use 25 keys in one session per editor.

For SSH, Blaze renders locally. The other editors run on the remote side of OpenSSH with a remote PTY. The harness adds 75 ms of loopback delay in each direction. It reports Blaze’s application-level save request size before SSH encryption and framing. An editor running entirely on the remote host does its save on that host.

These sample results were recorded on Linux x86-64 with an Intel Core i7-1355U, Blaze 0.1.0, GNU nano 9.3, micro 2.0.15, and Neovim 0.11.5.

| Editor | First paint p50 (ms) | Key p50 (µs) | Key p99 (µs) | PTY bytes/key (mean) | RSS p50 (MiB) |
|---|---:|---:|---:|---:|---:|
| Blaze | 9.08 | 396.1 | 960.5 | 89.2 | 5.3 |
| nano | 5.59 | 238.3 | 454.6 | 21.1 | 4.3 |
| micro | 28.56 | 1521.2 | 2366.4 | 161.0 | 24.5 |
| Neovim | 14.34 | 570.6 | 1361.4 | 46.0 | 9.3 |

| Editor over 150 ms RTT | Key p50 (ms) | Key p99 (ms) |
|---|---:|---:|
| Blaze | 0.391 | 0.649 |
| nano | 168.623 | 173.800 |
| micro | 169.651 | 277.756 |
| Neovim | 156.246 | 171.821 |

Blaze sent a 1,297-byte delta request. The equivalent full snapshot request would encode to 6,113 bytes (78.8% reduction).
The sample contains 25 inserts and 24 backspaces, so the save request includes that edit sequence.

```sh
python3 scripts/benchmark_editors.py
python3 scripts/benchmark_editors.py --ssh
cargo bench --locked --bench render_bench --bench search_bench --bench rpc_bench
```

Put `nano`, `micro`, and `nvim` on `PATH` for the full comparison. The SSH run needs the OpenSSH client, server, and key generator. It creates temporary loopback listeners, keys, and editor configurations.

## Verification

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
python3 tests/terminal_pty.py target/release/blaze --stress
python3 tests/ssh_loopback.py target/release/blaze
```

The PTY tests cover terminal recovery, stale completion responses, and language-server failure. The SSH fixture covers host-key verification, authentication, remote saves, disconnect recovery, browser actions, and temporary daemon upload.

### Leak checks and CPU profiles

On Linux x86-64, the Rust and PTY suite passed under LeakSanitizer. The same instrumented binary passed the SSH loopback fixture, including reconnects and emergency saves. LeakSanitizer produced no reports in these runs.

Use a nightly Rust toolchain for the sanitizer build. The target directory keeps the instrumented binary separate from the normal build.

```sh
CARGO_TARGET_DIR=target/lsan RUSTFLAGS=-Zsanitizer=leak \
  LSAN_OPTIONS=exitcode=97 cargo +nightly test --locked --target x86_64-unknown-linux-gnu
LSAN_OPTIONS=exitcode=97 \
  python3 tests/ssh_loopback.py target/lsan/x86_64-unknown-linux-gnu/debug/blaze
```

These user-space profiles used seven seconds per Criterion workload on the same Linux x86-64 host. Percentages are shares of all samples in each workload.

| Workload | Samples | Largest sampled costs |
|---|---:|---|
| Incremental 120×40 render | 3,538 | `Screen::present` 65.3%, frame composition 27.2% |
| Absent literal in the rope | 3,446 | `memchr` AVX2 matcher 52.2%, Ropey chunk iteration 9.6% |

Build the symbolized benchmarks and note the executable paths Cargo prints.

```sh
CARGO_PROFILE_RELEASE_DEBUG=1 CARGO_PROFILE_RELEASE_STRIP=none \
  cargo bench --locked --bench render_bench --bench search_bench --no-run
```

Run the renderer workload under user-space sampling. For search, use the search benchmark executable and select `absent literal`.

```sh
perf record -e task-clock:u -F 499 -o /tmp/blaze-render.perf -- \
  /path/to/render_bench --bench 'incremental 120x40' --profile-time 7 --noplot
perf report --stdio --sort symbol -i /tmp/blaze-render.perf
```
