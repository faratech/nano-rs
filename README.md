# nano-rs

A faithful, line-by-line Rust port of [GNU nano](https://www.nano-editor.org/) — the small, friendly terminal text editor — translated module-for-module from the original C and then hardened into a real, shippable editor.

> **Unofficial.** This is an independent project, **not affiliated with or endorsed by GNU nano**. Report bugs here → [faratech/nano-rs/issues](https://github.com/faratech/nano-rs/issues), never to the upstream nano project. For the official C editor, see [nano-editor.org](https://www.nano-editor.org/).

## How it got here

It started as a mechanical 1:1 transliteration of nano's C source — same files, same functions, same control flow — so the architecture would stay legible to anyone who knows the original. From there it grew into something you can actually use:

- **Wired the skeleton up.** The first port compiled but was full of stubs. Search/replace, go-to-line, navigation, cut/copy/paste, the file browser, and the help viewer were each ported back to behavioral parity with their C originals.
- **Got the details right.** Unicode input, cursor placement, display fill, mouse-click positioning, multibuffer via a real buffer ring, full syntax-highlight painting with lazy syntax loading, reading from a pipe, and emergency-saving modified buffers on `SIGHUP`/`SIGTERM` and, on Windows, when the window is closed. An internal error (a Rust panic) saves them too, unless it struck while the editor's own state was being changed; a segmentation fault does not.
- **Hunted the parity bugs.** A focused audit pass eliminated **57 correctness-and-parity bugs** in one sweep — restoring C-style linked-list walks in the renderer, killing per-keystroke state lookups in hot paths, and replacing every "simplified" stub that diverged from nano's behavior.
- **Made it small and portable.** The release build is optimized for size, with *all* features compiled in, and CI ships static musl Linux builds and native Windows MSVC builds with a built-in self-updater.

The result is ~52k lines of Rust across 21 modules that track the C source. It follows **GNU nano 9.4**, including `set modernbindings`, `set arrowcolor` and `set newbuffer`; like upstream, it no longer writes files in the old Mac format.

## Quick start

```bash
cargo build --release      # → target/release/nano
./target/release/nano file.txt
```

Requires **Rust 1.100.0+** (2024 edition). The default build enables the full feature set; a `cargo build --release` yields a stripped, LTO'd binary of about 2 MB (`scripts/build-min.sh` takes it to 1.6 MB).

## Features & build flags

Cargo features mirror nano's `./configure` switches one-for-one. The default build turns on the lot; `--no-default-features` gives you a bare editor you can opt into:

```bash
cargo build --no-default-features                 # minimal core
cargo build --no-default-features \
  --features=color,nanorc,utf8                    # pick your own
cargo build --release                             # everything (default)
```

| Feature | What it adds |
|---|---|
| `color` | Syntax highlighting |
| `nanorc` | `nanorc` config-file support |
| `utf8` | Unicode text & input |
| `multibuffer` | Multiple open files (buffer ring) |
| `browser` | Built-in file browser |
| `help` | `^G` help viewer |
| `histories` | Search/replace & position history |
| `justify` · `wrapping` | Paragraph justify, hard wrapping |
| `linter` · `formatter` · `speller` | External lint/format/spell hooks |
| `mouse` · `linenumbers` · `comment` | Mouse, line numbers, comment toggle |
| `tabcomp` · `wordcomp` · `operatingdir` | Tab/word completion, `-o` confinement |
| `libmagic` | Native libmagic syntax matching (off by default; requires system libmagic) |
| `tiny` | Strip to the smallest editor (mirrors `--enable-tiny`) |

Dependencies are deliberately few: `crossterm` (terminal I/O), `regex`, `unicode-width`, and `libc`.

## Platforms

| Platform | Targets | Notes |
|---|---|---|
| Linux | `x86_64`, `aarch64` (musl) | Fully static, portable |
| Windows | `x86_64`, `aarch64` (MSVC) | Native; built-in self-updater |
| macOS | standard toolchain | Builds with stock Rust |

Cross-compiling to Windows from Linux uses [`xwin`](https://github.com/Jake-Shadle/xwin) + `lld-link`:

```bash
xwin splat --output /opt/xwin                     # one-time SDK fetch
cargo build --release --target x86_64-pc-windows-msvc
```

### Commands and tools on Windows

GNU nano needs `fork()` to run other programs, so it cannot do that natively on Windows. Here the Execute prompt (`^T`), filters (`|command`), the speller, the linter and the formatter work there too, and `^C` ends a command together with everything it started. Some things differ from other systems:

- **Shell** — commands run in `cmd.exe`, or in the program that `SHELL` names, when that is the full path of an existing file. This makes nano use the same shell as Git Bash. In PowerShell, a filter has to start with `$input |`.
- **Network folders** — `cmd.exe` cannot work in a folder like `\\server\share`, and would carry on in the Windows folder instead. So nano refuses to use it there. Use a drive letter or another shell.
- **Line endings** — a filter gets the text with the line endings of the file, as many Windows programs need the CR.
- **Input** — a command that is not a filter gets no input, so it cannot ask questions.
- **Spelling** — `^T^T` uses `hunspell` when it is in the `PATH` and has a dictionary, and otherwise the spell checker that is part of Windows, in your language or else in English.
- **Tools** — a speller, linter or formatter may be an `.exe` or a batch file, such as those that npm installs, and the extension can be left off. It is looked for in the `PATH` and never in the current folder. When a path has blanks and there are arguments too, put quotes around the path and around the whole: `formatter ""C:\Program Files\LLVM\bin\clang-format.exe" -i"`.

## Architecture

The Rust modules mirror the C source file-for-file, so the [upstream nano internals](https://git.savannah.gnu.org/git/nano.git) remain the best reference:

| C file | Rust module | Role |
|---|---|---|
| `definitions.h` | `definitions.rs` | Types, enums, flag constants |
| `global.c` | `global.rs` | Global state, keybinding tables |
| `nano.c` | `nano.rs` / `main.rs` | Main loop, event dispatch |
| `winio.c` | `winio.rs` | Terminal I/O (crossterm) |
| `move.c` | `move_.rs` | Cursor movement |
| `text.c` · `cut.c` | `text.rs` · `cut.rs` | Editing, undo/redo, cut buffer |
| `rcfile.c` · `color.c` | `rcfile.rs` · `color.rs` | nanorc parsing, syntax coloring |
| `files.c` · `search.c` | `files.rs` · `search.rs` | File I/O & locking, search/replace |
| — | `winproc.rs` | Running other programs on Windows |

A few decisions that make the C semantics work in Rust:

- **Global state** — `NanoCell(RefCell<AppState>)` accessed via `with_state` / `with_state_mut`. A borrow must not be held while calling a function that borrows the state itself; `scripts/check_state_borrows.py` checks this.
- **Document as a linked list** — `Rc<RefCell<LineNode>>` with `Weak` back-pointers, walked the same way the C list is.
- **Flag macros** — `ISSET!` / `SET!` / `UNSET!` / `TOGGLE!` stand in for the C bit-flag macros.
- **crossterm replaces ncurses**, and `tr!(...)` stands in for gettext.
- **The `regex` crate replaces `regcomp()`.** `posix_regex.rs` translates POSIX extended syntax, so existing nanorc files and searches keep their meaning. Two differences remain: of several alternatives that match at the same place the first one wins instead of the longest, and a pattern cannot contain back-references.

Where Rust offers something safer for free, the port takes it: platform code is `#[cfg]`-gated, file APIs use `std::fs`, and sentinel return values become `Result`/`Option` — without changing nano's observable behavior, keybindings, or config format.

## Contributing

PRs welcome. Keep changes faithful to nano's behavior, run `cargo fmt` and `cargo clippy` (warning-free is the default-build standard), and remember this is independent of upstream — patches for the official C editor go to [nano-editor.org](https://www.nano-editor.org/).

## License & credits

GPL-3.0-or-later, same as GNU nano. See `COPYING` / `COPYING.DOC`.

- **Rust port:** Mike Fara
- **Original GNU nano:** Chris Allegretta and the nano contributors

Not created, maintained, or endorsed by the GNU nano project.
