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
            "copy-from-cursor-repeatedly",
            b"one\ntwo\nthree\n",
            [RIGHT, COPY, COPY, COPY, COPY, b"X", SAVE],
            b"one\ntwo\ntXhree\n",
            args=["-I", "--cutfromcursor"],
            # Only survival matters; where the cursor ends is checked elsewhere.
            check=lambda run: None,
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
        target.write_bytes(case.text)
        args = list(case.args)
        if "-I" not in args:
            # For root, nano ignores $HOME, so name the file explicitly.
            (home / "nanorc").write_text(case.rcfile, encoding="ascii")
            args.insert(0, f"--rcfile={home / 'nanorc'}")
        env = hermetic_env(home) | case.env
        if case.tools:
            tooldir = Path(temp) / "tools"
            tooldir.mkdir()
            for name, body in case.tools.items():
                (tooldir / name).write_text(f"#!/bin/sh\n{body}\n", encoding="ascii")
                (tooldir / name).chmod(0o755)
            env["PATH"] = f"{tooldir}:{env.get('PATH') or os.defpath}"
        session = PtySession(executable, [*args, target.name], root, env)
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
            if case.check is None and case.expected is not None and actual != case.expected:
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
