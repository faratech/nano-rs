#!/usr/bin/env python3
"""Drive nano with real keystrokes and check that it survives and saves correctly.

Unit tests call editor functions directly, so they miss aborts that need the
real call graph (nested state borrows, prompts, signals, mouse events).  Every
scenario here starts the editor on a PTY, types, and compares the files on disk.
With --reference, the scenarios marked as common to both editors are also run
against GNU nano, which proves that the expectation itself is right.
"""

from __future__ import annotations

import argparse
import concurrent.futures
import os
import re
import select
import signal
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

from pty_integrity import COLS, PASTE_ENABLED, ROWS, PtySession, hermetic_env, resolve_executable

ESC = b"\x1b"
UP, DOWN, RIGHT, LEFT = b"\x1b[A", b"\x1b[B", b"\x1b[C", b"\x1b[D"
HOME, END, DELETE = b"\x1b[H", b"\x1b[F", b"\x1b[3~"
ENTER, SAVE, WRITE_OUT, SEARCH = b"\r", b"\x13", b"\x0f", b"\x17"
REPLACE, EXIT, HELP = b"\x1c", b"\x18", b"\x07"
END_OF_FILE, SPELL, CANCEL = b"\x1b/", b"\x1b[24~", b"\x03"


def meta(key: str) -> bytes:
    return ESC + key.encode()


UNDO, REDO, MARK, COPY = meta("u"), meta("e"), meta("a"), meta("6")


@dataclass
class Scenario:
    name: str
    text: bytes
    steps: list[object]
    expected: bytes | None = None
    args: list[str] = field(default_factory=lambda: ["-I"])
    env: dict[str, str] = field(default_factory=dict)
    # Further files that must exist afterwards, relative to the work directory.
    others: dict[str, bytes] = field(default_factory=dict)
    check: Callable[["Run"], str | None] | None = None
    # Shell scripts that nano finds first in its PATH.
    tools: dict[str, str] = field(default_factory=dict)
    # Prepares the work directory before the editor starts.
    setup: Callable[[Path], object] | None = None
    # Whether GNU nano must behave the same way.
    common: bool = True
    filename: str = "file.txt"
    alive_at_end: bool = True
    settle: float = 0.08
    # Used when the arguments do not say to ignore the startup files.
    rcfile: str = 'syntax c "\\.c$"\ncolor green start="/\\*" end="\\*/"\n'


@dataclass
class Run:
    session: PtySession
    root: Path
    target: Path

    def settle(self, quiet: float, limit: float = 8.0) -> None:
        """Wait until the editor has produced no output for `quiet` seconds."""
        deadline = time.monotonic() + limit
        while time.monotonic() < deadline:
            if self.session.process.poll() is not None:
                break
            ready, _, _ = select.select([self.session.master], [], [], quiet)
            if not ready or not self.session._read_available():
                break


def mouse(kind: str, column: int, row: int) -> bytes:
    """An SGR report for a left-button press ('M') or release ('m'), 1-based."""
    return f"\x1b[<0;{column};{row}{kind}".encode()


def kill_with(number: signal.Signals) -> Callable[[Run], None]:
    def act(run: Run) -> None:
        os.kill(run.session.process.pid, number)

    return act


def expect_saved_copy(content: bytes) -> Callable[[Run], str | None]:
    def check(run: Run) -> str | None:
        copies = list(run.root.glob("*.save"))
        if len(copies) != 1:
            return f"expected one emergency copy, found {len(copies)}"
        if copies[0].read_bytes() != content:
            return f"emergency copy differs: {copies[0].read_bytes()[:80]!r}"
        return None

    return check


def expect_shown(*texts: bytes) -> Callable[[Run], str | None]:
    """Check that the texts appeared, and that the file has the expected content."""

    def check(run: Run) -> str | None:
        for text in texts:
            if text not in run.session.transcript:
                return f"never showed {text!r}"
        return None

    return check


def check_repainted_screen(run: Run) -> str | None:
    """Check that nano, back from another program's screen, draws all of its own."""
    parts = bytes(run.session.transcript).split(b"\x1b[?1049h")
    if len(parts) != 3:
        return f"entered the alternate screen {len(parts) - 1} times"
    if b"Read 0 lines" in parts[1].split(b"\x1b[?1049l")[-1]:
        return "drew a message on the screen of the shell"
    for text in (b"GNU nano", b"one", b"Read 0 lines", b"^G"):
        if text not in parts[2]:
            return f"did not draw {text!r} again"
    return None


def tilde_name(target: Path) -> bytes:
    """Name the file by way of the home directory; for root, nano ignores $HOME."""
    home = Path("~root").expanduser() if os.geteuid() == 0 else target.parent.parent / "home"
    return b"~/" + os.fsencode(os.path.relpath(target, home))


def change_outside(target: Path) -> None:
    """Let the file look like it was saved by another program, later on."""
    target.write_bytes(b"changed by somebody else\n")
    later = time.time() + 100
    os.utime(target, (later, later))


def check_positions(run: Run) -> str | None:
    """Check the positions register for a file whose name is not UTF-8."""
    statedir = run.root.parent / "home" / "state" / "nano"
    if not statedir.is_dir():
        return "no state directory"
    if statedir.stat().st_mode & 0o777 != 0o700:
        return f"the state directory has mode {statedir.stat().st_mode & 0o777:o}"
    wanted = os.fsencode(run.target.resolve()) + b" 2 1\n"
    content = (statedir / "filepos_history").read_bytes()
    return None if content == wanted else f"the register holds {content!r}"


def scenarios() -> list[Scenario]:
    near_edge = b"x" * (COLS - 4)
    long_file = b"x\n" * 1_000_000
    wrapped = b"aaaa bbbb cccc dddd eeee ffff"
    result = [
        Scenario(
            "write-selection-keeps-buffer",
            b"one\ntwo\nthree\nfour\n",
            [MARK, DOWN, RIGHT, WRITE_OUT, b"out.txt", ENTER, MARK, HOME, b"X", SAVE],
            b"one\nXtwo\nthree\nfour\n",
            others={"out.txt": b"one\nt\n"},
        ),
        Scenario("type-with-the-mark-on", b"abc\n", [RIGHT, MARK, b"X", SAVE], b"aXbc\n"),
        Scenario(
            "tab-wraps-the-line",
            b"word " * 9 + b"\n",
            [b"\t", SAVE],
            b"\t" + b"word " * 6 + b"\n" + b"word " * 3 + b"\n",
            args=["-I", "-b", "-r", "40"],
        ),
        Scenario(
            "filter-keeps-the-line",
            b"c\nb\na\n",
            [DOWN, b"\x14", b"|sort" + ENTER, b"X", SAVE],
            b"a\nXb\nc\n",
            settle=0.5,
        ),
        Scenario(
            "filter-only-the-selection",
            b"hello world\nsecond\n",
            [RIGHT * 6, MARK, END, b"\x14|tr a-z A-Z\r", SAVE],
            b"hello WORLD\nsecond\n",
            settle=0.5,
        ),
        Scenario(
            "undo-a-filter",
            b"b\na\n",
            [b"\x14|sort\r", UNDO, b"X", SAVE],
            b"Xb\na\n",
            settle=0.5,
        ),
        Scenario(
            "redo-a-filter",
            b"b\na\n",
            [b"\x14|sort\r", UNDO, REDO, SAVE],
            b"a\nb\n",
            settle=0.5,
        ),
        Scenario(
            "filter-that-fails",
            b"one\ntwo\n",
            [b"\x14|sh -c 'echo changed; echo oops >&2; exit 7'\r", b"X", SAVE],
            b"Xone\ntwo\n",
            settle=0.5,
        ),
        Scenario(
            "insert-the-output-of-a-command",
            b"one\n",
            [END, b"\x14echo out; echo err >&2\r", SAVE],
            b"oneout\nerr\n\n",
            settle=0.5,
        ),
        # GNU nano's sample.nanorc uses "||" together with an undo, because there
        # the text gets cut.  Here the text stays, with and without the undo.
        Scenario(
            "pipe-to-a-command-and-undo",
            b"one\ntwo\n",
            [b"Y", b"\x14||cat >seen.txt\r", UNDO, b"X", SAVE],
            b"YXone\ntwo\n",
            others={"seen.txt": b"Yone\ntwo\n"},
            settle=0.5,
        ),
        Scenario(
            "pipe-to-a-command-keeps-the-text",
            b"one\ntwo\n",
            [b"\x14||cat >seen.txt\r", b"X", SAVE],
            b"Xone\ntwo\n",
            others={"seen.txt": b"one\ntwo\n"},
            settle=0.5,
            common=False,
        ),
        Scenario(
            "the-screen-is-complete-after-a-double-pipe",
            b"one\n",
            [b"\x14||cat >/dev/null\r"],
            settle=0.5,
            common=False,
            check=check_repainted_screen,
        ),
        Scenario(
            "cancel-a-command",
            b"one\n",
            [b"\x14echo partial; sleep 30\r", CANCEL, b"X", SAVE],
            b"Xone\n",
            settle=0.5,
        ),
        Scenario(
            "cancel-a-filter-with-children",
            b"one\n",
            [b"\x14|sh -c 'sleep 30 & sleep 30; cat'\r", CANCEL, b"X", SAVE],
            b"Xone\n",
            settle=0.5,
        ),
        Scenario("shift-tab-unindents", b"\tabc\n", [b"\x1b[Z", SAVE], b"abc\n"),
        Scenario("indent", b"abc\n", [RIGHT, meta("}"), SAVE], b"\tabc\n"),
        Scenario("unindent", b"\tabc\n", [RIGHT, meta("{"), b"X", SAVE], b"Xabc\n"),
        Scenario(
            "indent-undo-redo", b"abc\n", [RIGHT, meta("}"), UNDO, REDO, b"X", SAVE], b"\taXbc\n"
        ),
        Scenario("comment", b"abc\n", [RIGHT, meta("3"), b"X", SAVE], b"#aXbc\n"),
        Scenario("uncomment", b"#abc\n", [RIGHT, meta("3"), b"X", SAVE], b"Xabc\n"),
        Scenario(
            "search-near-right-edge",
            near_edge + b"needle\n",
            [SEARCH, b"needle", ENTER, b"X", SAVE],
            near_edge + b"Xneedle\n",
        ),
        Scenario(
            "replace-near-right-edge",
            near_edge + b"needle\n",
            [REPLACE, b"needle", ENTER, b"pin", ENTER, b"y", SAVE],
            near_edge + b"pin\n",
        ),
        Scenario(
            "case-sensitive-backward-search",
            b"hello\n\nab\n",
            [END_OF_FILE, SEARCH, meta("c"), meta("b"), b"hello", ENTER, b"X", SAVE],
            b"Xhello\n\nab\n",
        ),
        Scenario(
            "bold-interface-without-colour",
            b"one\n",
            [b"x", SAVE],
            b"xone\n",
            args=["-I", "--boldtext"],
            # Each has its own way of writing the same attribute.
            check=lambda run: (
                None
                if re.search(rb"\x1b\[(0;)?1m", run.session.transcript)
                else "nothing was bold"
            ),
        ),
        Scenario(
            "string-bind-that-is-empty",
            b"one\ntwo\n",
            [b"\x0b", b"x", SAVE],
            b"xone\ntwo\n",
            args=[],
            rcfile='bind ^K "" main\n',
        ),
        Scenario(
            "shifted-function-key",
            b"one\n",
            [b"\x1b[24;2~", SAVE],
            b"one\n",
            check=expect_shown(b"Unbound key: F24"),
        ),
        Scenario(
            "search-for-a-bracket-expression",
            b"a\nb]\nx\n",
            [b"\x06\x1br[]x]\r", b"!", SAVE],
            b"a\nb!]\nx\n",
        ),
        Scenario(
            "search-with-a-bad-expression",
            b"one\n",
            [b"\x06\x1br[a\r", SAVE],
            b"one\n",
            check=expect_shown(b"Unmatched [, [^, [:, [., or [="),
        ),
        Scenario(
            "message-after-filtering",
            b"one\ntwo\n",
            [b"\x14|tr a-z A-Z\r", SAVE],
            b"ONE\nTWO\n",
            check=expect_shown(b"Read 2 lines"),
        ),
        Scenario(
            "copy-from-cursor-repeatedly",
            b"one\ntwo\nthree\n",
            [RIGHT, COPY, COPY, COPY, COPY, b"X", SAVE],
            b"one\ntwo\nXthree\n",
            args=["-I", "--cutfromcursor"],
        ),
        Scenario(
            "copy-to-unterminated-last-line",
            b"one\ntwo",
            [COPY, COPY, b"X", SAVE],
            args=["-I", "-L"],
        ),
        Scenario(
            "mouse-click-on-exit-asks-once",
            b"abc\n",
            [b"X", mouse("M", 3, ROWS), mouse("m", 3, ROWS), b"y", ENTER],
            b"Xabc\n",
            args=["-I", "-m"],
            alive_at_end=False,
        ),
        Scenario(
            "terminated-while-in-help",
            b"abc\n",
            [b"X", HELP, kill_with(signal.SIGHUP)],
            b"abc\n",
            check=expect_saved_copy(b"Xabc\n"),
            alive_at_end=False,
        ),
        Scenario(
            "discard-long-cutbuffer",
            long_file,
            [MARK, END_OF_FILE, b"\x0b", UNDO, b"X", SAVE],
            check=lambda run: None
            if run.target.stat().st_size == len(long_file) + len(b"X\n")
            else f"size is {run.target.stat().st_size}",
            settle=0.8,
        ),
        Scenario(
            "close-one-of-two-long-buffers",
            long_file,
            [b"\x12", meta("f"), b"file.txt", ENTER, EXIT, b"X", SAVE],
            check=lambda run: None
            if run.target.stat().st_size == len(long_file) + 1
            else f"size is {run.target.stat().st_size}",
            settle=0.8,
        ),
        Scenario(
            "home-directory-path-while-confined",
            b"abc\n",
            [b"\x12", b"~/none", ENTER, b"X", SAVE],
            b"Xabc\n",
            args=["-I", "-o", "."],
        ),
        Scenario("close-long-buffer", long_file, [EXIT], long_file, alive_at_end=False, settle=0.8),
        Scenario(
            "accented-prompt-without-utf8",
            b"abc\n",
            [SEARCH, "é".encode(), b"\x7f", LEFT, RIGHT, b"\x03", b"X", SAVE],
            b"Xabc\n",
            env={"LC_ALL": "C", "LANG": "C"},
        ),
        Scenario(
            "high-bytes-at-right-edge-without-utf8",
            b"x" * (COLS - 1) + b"\xe9" * 20 + b"\n",
            [END, HOME, b"X", SAVE],
            b"X" + b"x" * (COLS - 1) + b"\xe9" * 20 + b"\n",
            env={"LC_ALL": "C", "LANG": "C"},
        ),
        Scenario(
            "redo-of-wrapped-typing",
            b"",
            [*[bytes([c]) for c in wrapped], UNDO, UNDO, REDO, LEFT, b"X", SAVE],
            b"aaaa bbbb cccc dddd \nXe\n",
            args=["-I", "-b", "-r", "20"],
        ),
        Scenario(
            "justify-to-the-screen-width",
            b"word " * 40 + b"\n",
            [b"\x0a", SAVE],
            (b"word " * 18 + b"\n") * 2 + b"word word word word\n",
        ),
        Scenario(
            "full-justify-without-final-newline",
            b"one\ntwo\n\nthree\nfour",
            [b"\x1bj", b"X", SAVE],
            b"Xone two\n\nthree four",
            args=["-I", "-L"],
        ),
        Scenario(
            "redo-of-full-justify",
            b"one\ntwo\n\nthree\nfour\n",
            [DOWN, b"\x1bj", UNDO, REDO, b"X", SAVE],
            b"one two\nX\nthree four\n",
        ),
        Scenario(
            "string-binding-keeps-its-order",
            b"\n",
            [b"\x1b=", SAVE],
            b"abef\ncd\n",
            args=[],
            rcfile='bind M-= "ab{enter}cd{up}ef" main\n',
        ),
        Scenario(
            "alt-with-control-is-not-control",
            b"one\ntwo\n",
            [b"\x1b\x0b", b"X", SAVE],
            b"Xone\ntwo\n",
        ),
        Scenario(
            "escape-escape-end-is-end",
            b"one\ntwo\n",
            [ESC, ESC, END, b"X", SAVE],
            b"oneX\ntwo\n",
        ),
        Scenario(
            "justify-with-overlong-indent",
            b"a\n" + b" " * 60 + b"b\n",
            [b"\x0a", b"\x0a", SAVE],
            args=["-I", "--fill=40"],
            common=False,
        ),
        Scenario(
            "delete-joins-then-deletes",
            b"ab\ncd\n",
            [END, DELETE, DELETE, UNDO, UNDO, REDO, REDO, SAVE],
            b"abd\n",
        ),
        Scenario(
            "prepend-through-a-symlink",
            b"new\n",
            [WRITE_OUT, meta("p"), b"link" + ENTER, b"y"],
            b"new\n",
            setup=lambda root: (
                (root / "real").write_bytes(b"old\n"),
                (root / "link").symlink_to("real"),
                (root / "hard").hardlink_to(root / "real"),
            ),
            others={"real": b"new\nold\n", "hard": b"new\nold\n"},
            check=lambda run: None if (run.root / "link").is_symlink() else "the link is gone",
        ),
        Scenario(
            "interrupt-reading-from-a-fifo",
            b"abc\n",
            [b"\x12pipe" + ENTER, CANCEL, b"X", SAVE],
            b"Xabc\n",
            setup=lambda root: os.mkfifo(root / "pipe"),
        ),
        Scenario(
            "interrupt-writing-to-a-fifo",
            b"abc\n",
            [WRITE_OUT, b"\x0bpipe" + ENTER, b"y", b"y", CANCEL, b"X", SAVE],
            b"Xabc\n",
            setup=lambda root: os.mkfifo(root / "pipe"),
        ),
        Scenario(
            "remember-the-position-in-a-latin1-name",
            b"one\ntwo\n",
            [DOWN, EXIT],
            args=["-I", "--positionlog"],
            env={"XDG_DATA_HOME": "{root}/../home/state"},
            filename=os.fsdecode(b"caf\xe9"),
            check=check_positions,
            alive_at_end=False,
            setup=lambda root: (root.parent / "home" / "state").mkdir(),
        ),
        Scenario(
            "notice-a-change-behind-a-tilde-name",
            b"abc\n",
            [
                b"X\x0f",
                b"\x01\x0b",
                lambda run: run.session.write_all(tilde_name(run.target)),
                lambda run: change_outside(run.target),
                ENTER,
                b"n",
            ],
            b"changed by somebody else\n",
        ),
        Scenario(
            "open-a-latin1-name-from-the-browser",
            b"abc\n",
            [b"\x12", b"\x14", b"\x17caf", ENTER, ENTER, b"X", SAVE, EXIT],
            b"abc\n",
            args=["-I", "--multibuffer"],
            others={os.fsdecode(b"caf\xe9"): b"Xdrink\n"},
            setup=lambda root: Path(os.fsdecode(bytes(root) + b"/caf\xe9")).write_bytes(
                b"drink\n"
            ),
        ),
        Scenario(
            "override-a-lock-file",
            b"abc\n",
            [b"y", b"X", SAVE],
            b"Xabc\n",
            args=["-I", "--locking"],
            setup=lambda root: (root / ".file.txt.swp").write_bytes(
                b"b0nano 9.4".ljust(28, b"\0") + b"someone".ljust(996, b"\0")
            ),
            check=lambda run: (
                "the lock file is still there" if (run.root / ".file.txt.swp").exists() else None
            ),
        ),
        Scenario(
            "backup-in-a-deep-directory",
            b"abc\n",
            [b"X", SAVE],
            b"Xabc\n",
            args=["-I", "-B", "-C", "{root}/backups"],
            filename="/".join(["subdirectory-with-a-long-name"] * 9) + "/file.txt",
            setup=lambda root: (root / "backups").mkdir(),
            check=lambda run: None if any((run.root / "backups").iterdir()) else "no backup",
            common=False,
        ),
        Scenario(
            "spell-check-under-an-operating-directory",
            b"teh\n",
            [SPELL, b"x" + ENTER, b"y", SAVE],
            b"tehx\n",
            args=["-I", "-o", "{root}"],
            tools={"hunspell": "cat"},
            settle=0.6,
        ),
        Scenario(
            # The list of words does not fit in a pipe.
            "spell-check-many-words",
            b"aaa bbb aaa\n",
            [SPELL, b"x" + ENTER, b"A", CANCEL, END, b"!", SAVE],
            b"aaax bbb aaax!\n",
            tools={"hunspell": "echo aaa; echo aaa; echo bbb; seq 100001 130000 | sed s/^/z/"},
            settle=0.7,
        ),
        Scenario(
            "spell-check-in-a-region",
            b"teh teh bad teh\n",
            [
                RIGHT * 4 + MARK + RIGHT * 7,
                SPELL,
                b"x" + ENTER,
                b"A",
                b"y" + ENTER,
                b"A",
                b"!",
                SAVE,
            ],
            b"teh tehy badx! teh\n",
            tools={"hunspell": "echo teh; echo bad"},
            settle=0.7,
        ),
        Scenario(
            "break-line-near-multiline-syntax",
            b"/* one\n two\n three */\nint x;\n",
            [DOWN, ENTER + b"typed ahead", SAVE],
            b"/* one\n\ntyped ahead two\n three */\nint x;\n",
            args=[],
            filename="file.c",
        ),
        Scenario(
            "modern-bindings",
            b"one\ntwo\nthree\n",
            [b"\x18\x16\x16", DOWN + b"\x03" + END + b"\x16\x1a", SAVE, b"\x11"],
            b"one\none\ntwo\nthree\n",
            args=[],
            rcfile="set modernbindings\n",
            alive_at_end=False,
        ),
        Scenario(
            "modern-bindings-from-the-command-line",
            b"one\ntwo\n",
            [b"\x18\x16\x16", SAVE, b"\x11"],
            b"one\none\ntwo\n",
            args=["-I", "--modern"],
            alive_at_end=False,
        ),
        Scenario(
            "modern-bindings-switched-off-again",
            b"one\ntwo\n",
            [b"\x0b\x15\x15", SAVE],
            b"one\none\ntwo\n",
            args=[],
            rcfile="set modernbindings\nunset modernbindings\n",
        ),
        Scenario(
            "modern-bindings-after-a-bind-command",
            b"one\n",
            [b"\x11"],
            args=[],
            rcfile="bind ^T undo main\nset modernbindings\n",
            check=expect_shown(b"Put 'set modernbindings' before first 'bind' command"),
            alive_at_end=False,
        ),
        Scenario(
            "read-into-a-new-buffer-by-default",
            b"one\n",
            [b"\x12" + b"extra.txt", ENTER, b"X", SAVE, EXIT, b"Y", SAVE],
            b"Yone\n",
            args=[],
            rcfile="set newbuffer\n",
            setup=lambda root: (root / "extra.txt").write_bytes(b"more\n"),
            others={"extra.txt": b"Xmore\n"},
        ),
        Scenario(
            "hint-at-top-of-file",
            b"one\n",
            [b"\x08"],
            check=expect_shown(b"^F = Ctrl+F    M-F = Alt+F"),
        ),
        Scenario(
            "refuse-a-name-that-ends-in-a-slash",
            b"one\n",
            [b"\x12" + b"absent/", ENTER, b"X", SAVE],
            b"Xone\n",
            args=["-I", "missing/"],
            check=expect_shown(b"'missing/' is an invalid filename", b"'absent/' is an invalid"),
        ),
        Scenario(
            "linter-messages-for-two-files",
            b"one\ntwo\nthree\n",
            [
                b"\x14\x19",
                b"\x16",
                b"y",
                CANCEL,
                b"X" + SAVE,
                EXIT,
                b"Y" + SAVE,
            ],
            b"one\ntYwo\nthree\n",
            args=[],
            filename="file.lint",
            rcfile='syntax lint "\\.lint$"\nlinter lint-it\n',
            tools={"lint-it": "echo \"$1:2,2: first\"; echo other.txt:2:3: second >&2; exit 1"},
            setup=lambda root: (root / "other.txt").write_bytes(b"four\nfive\n"),
            others={"other.txt": b"four\nfiXve\n"},
            check=expect_shown(b"Message for 'other.txt'. Open this file? "),
            settle=0.4,
        ),
        Scenario(
            "linter-without-messages",
            b"one\n",
            [b"\x14\x19"],
            args=[],
            filename="file.lint",
            rcfile='syntax lint "\\.lint$"\nlinter lint-it --all\n',
            tools={"lint-it": "echo nothing to see here"},
            check=expect_shown(b"Zero messages from 'lint-it --all'"),
            settle=0.4,
        ),
        Scenario(
            "linter-that-does-not-exist",
            b"one\n",
            [b"\x14\x19"],
            args=[],
            filename="file.lint",
            rcfile='syntax lint "\\.lint$"\nlinter no-such-linter --all\n',
            check=expect_shown(b"Error invoking 'no-such-linter --all'"),
            settle=0.4,
        ),
    ]
    return result


def run_scenario(executable: str, case: Scenario) -> str | None:
    """Return None on success, or a description of the failure."""
    with tempfile.TemporaryDirectory(prefix="nano-scenario-") as temp:
        root = Path(temp) / "work"
        home = Path(temp) / "home"
        root.mkdir()
        home.mkdir()
        target = root / case.filename
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(case.text)
        if case.setup is not None:
            case.setup(root)
        args = [arg.replace("{root}", str(root)) for arg in case.args]
        if "-I" not in args:
            # For root, nano ignores $HOME, so name the file explicitly.
            (home / "nanorc").write_text(case.rcfile, encoding="ascii")
            args.insert(0, f"--rcfile={home / 'nanorc'}")
        env = hermetic_env(home) | {
            name: value.replace("{root}", str(root)) for name, value in case.env.items()
        }
        if case.tools:
            tooldir = Path(temp) / "tools"
            tooldir.mkdir()
            for name, body in case.tools.items():
                (tooldir / name).write_text(f"#!/bin/sh\n{body}\n", encoding="ascii")
                (tooldir / name).chmod(0o755)
            env["PATH"] = f"{tooldir}:{env.get('PATH') or os.defpath}"
        # A session leader that opens a terminal makes it the controlling one,
        # which is needed for ^C to produce a signal.
        wrapper = 'exec 0<>"$(tty)"; exec "$0" "$@"'
        command = ["-c", wrapper, executable, *args, case.filename]
        session = PtySession("/bin/sh", command, root, env)
        run = Run(session, root, target)
        try:
            if not session.wait_for(PASTE_ENABLED, 10.0):
                return "editor did not start"
            run.settle(case.settle)
            for index, step in enumerate(case.steps):
                if session.process.poll() is not None:
                    return f"editor died ({session.process.returncode}) before step {index}"
                if callable(step):
                    step(run)
                else:
                    session.write_all(step)
                run.settle(case.settle)
            if case.alive_at_end:
                # A second save round trip proves that the editor still listens.
                session.write_all(EXIT)
                if session.wait(10.0) is None:
                    session.write_all(b"n")
            status = session.wait(10.0)
            if status is None:
                return "editor did not exit"
            if status < 0 or b"panicked at" in session.transcript:
                return f"editor crashed (status {status})"
            actual = target.read_bytes()
            if case.expected is not None and actual != case.expected:
                return f"saved {actual[:120]!r}, expected {case.expected[:120]!r}"
            for name, content in case.others.items():
                if not (root / name).exists():
                    return f"{name} was not written"
                if (root / name).read_bytes() != content:
                    return f"{name} holds {(root / name).read_bytes()[:120]!r}"
            return case.check(run) if case.check else None
        except Exception as exc:  # a dead editor makes writes to the PTY fail
            return f"{type(exc).__name__}: {exc} (status {session.process.poll()})"
        finally:
            session.terminate()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--candidate", required=True, help="nano-rs executable to test")
    parser.add_argument("--reference", help="GNU nano executable for the common scenarios")
    parser.add_argument("--only", help="run only the scenarios whose name contains this text")
    parser.add_argument("--jobs", type=int, default=4)
    args = parser.parse_args()
    runs: list[tuple[str, str, Scenario]] = []
    for case in scenarios():
        if args.only and args.only not in case.name:
            continue
        runs.append(("candidate", resolve_executable(args.candidate), case))
        if args.reference and case.common:
            runs.append(("reference", resolve_executable(args.reference), case))
    failures = 0
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        outcomes = pool.map(lambda item: run_scenario(item[1], item[2]), runs)
        for (role, _, case), error in zip(runs, outcomes):
            print(f"[{'FAIL' if error else 'PASS'}] {role:9s} {case.name}", flush=True)
            if error:
                failures += 1
                print(f"       {error}", flush=True)
    print(f"{len(runs) - failures} passed, {failures} failed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
