#!/usr/bin/env python3
"""Find places that would borrow the global STATE while it is already borrowed.

STATE is a RefCell, so such a nested borrow panics, and release builds abort on
a panic: the user loses the unsaved text.  The compiler cannot see this and the
unit tests only notice it on the lines that they run, so look for it by name:

  * a call, inside a with_state()/with_state_mut() closure, of a function that
    borrows STATE itself (directly or through the functions that it calls);
  * the same while a state()/state_mut() guard is alive: in the body of a
    `match`, `if let`, `while let` or `for` on it, and in the arguments of a
    call.

Two shared borrows may overlap; every other combination is reported.  To fix a
report, compute the value before (or after) the closure or the guard.
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

WORD = r"(?<![\w.])(?:crate::global::|global::)?"
SHARED = re.compile(
    WORD + r"(?:with_state|state)\s*\(|\bISSET!\s*[(\[]|\bSTATE\s*\.\s*with\s*\("
)
MUTABLE = re.compile(
    WORD + r"(?:with_state_mut|state_mut)\s*\(|\b(?:SET|UNSET|TOGGLE)!\s*[(\[]"
    r"|\bSTATE\s*\.\s*with\s*\(\s*\|(?P<cell>\w+)\|[^;]*?\b(?P=cell)\s*\.\s*borrow_mut\("
)
CLOSURE = re.compile(WORD + r"with_state(_mut)?\s*\(")
GUARD = re.compile(WORD + r"state(_mut)?\s*\(\s*\)")
CALL = re.compile(r"(?<![\w.!])((?:\w+::)*)(\w+)(!?)\s*(?:::<[^>()]*>\s*)?\(")
FUNCTION = re.compile(r"\bfn\s+(\w+)")
PRIMITIVES = {"with_state", "with_state_mut", "state", "state_mut"}


def blank(text: str) -> str:
    return re.sub(r"[^\n]", " ", text)


def strip_comments_and_literals(source: str) -> str:
    """Replace comments and string/char literals by blanks, keeping offsets."""
    token = re.compile(
        r"""(?P<line>//[^\n]*)
          | (?P<block>/\*)
          | (?P<raw>\bb?r(?P<hashes>\#*)".*?"(?P=hashes))
          | (?P<string>\bb?"(?:\\.|[^"\\])*"|"(?:\\.|[^"\\])*")
          | (?P<char>'(?:\\x[0-9a-fA-F]{2}|\\u\{[^}]*\}|\\.|[^\\'\n])')
        """,
        re.S | re.X,
    )
    pieces, position = [], 0
    while match := token.search(source, position):
        pieces.append(source[position : match.start()])
        end = match.end()
        if match.lastgroup == "block" or match.group("block"):
            depth = 1
            while depth and (edge := re.compile(r"/\*|\*/").search(source, end)):
                depth += 1 if edge.group() == "/*" else -1
                end = edge.end()
        pieces.append(blank(source[match.start() : end]))
        position = end
    pieces.append(source[position:])
    return "".join(pieces)


def closing(code: str, start: int) -> int:
    """Return the offset of the bracket that closes the one at `start`."""
    pairs = {"(": ")", "[": "]", "{": "}"}
    stack = []
    for offset in range(start, len(code)):
        char = code[offset]
        if char in pairs:
            stack.append(pairs[char])
        elif stack and char == stack[-1]:
            stack.pop()
            if not stack:
                return offset
    return len(code) - 1


def functions(code: str):
    """Yield (name, body, is_method) for every function with a body."""
    for match in FUNCTION.finditer(code):
        opening = code.find("(", match.end())
        if opening < 0:
            continue
        end = closing(code, opening)
        brace = re.compile(r"[{;]").search(code, end)
        if not brace or brace.group() == ";":
            continue
        is_method = bool(re.match(r"\(\s*(?:&\s*)?(?:'\w+\s+)?(?:mut\s+)?self\b", code[opening:]))
        yield match.group(1), brace.start(), closing(code, brace.start()), is_method


def called(code: str, start: int, end: int):
    for match in CALL.finditer(code, start, end):
        if not match.group(3) and not re.search(r"\bfn\s*$", code[: match.start()][-8:]):
            yield match.group(2), match.start()


def borrowers(files: dict[str, str], direct: re.Pattern) -> set[str]:
    """Names of the free functions that reach a match of `direct`."""
    bodies: dict[str, list[tuple[str, int, int]]] = {}
    for code in files.values():
        for name, start, end, is_method in functions(code):
            if not is_method and name not in PRIMITIVES:
                bodies.setdefault(name, []).append((code, start, end))
    found = {n for n, v in bodies.items() if any(direct.search(c, s, e) for c, s, e in v)}
    callees = {n: {c for code, s, e in v for c, _ in called(code, s, e)} for n, v in bodies.items()}
    while more := {n for n, c in callees.items() if n not in found and c & found}:
        found |= more
    return found


def guarded_regions(code: str):
    """Yield (start, end, is_mutable) for the code that runs during a borrow."""
    for match in CLOSURE.finditer(code):
        if not re.search(r"\bfn\s*$", code[: match.start()][-8:]):
            yield match.end(), closing(code, match.end() - 1), bool(match.group(1))
    # A guard in the head of these lives until the end of the whole statement.
    for match in re.finditer(r"\b(?:match|if\s+let|while\s+let|for)\b", code):
        brace = match.end()
        while brace < len(code) and code[brace] not in "{;":
            brace = closing(code, brace) + 1 if code[brace] in "([" else brace + 1
        if guard := GUARD.search(code, match.end(), brace):
            # Unless a block or closure in the head already ended it.
            if code.count("{", match.end(), guard.start()) == 0 and brace < len(code):
                yield brace, closing(code, brace), bool(guard.group(1))


def main() -> int:
    files = {
        str(path.relative_to(ROOT)): strip_comments_and_literals(path.read_text())
        for path in sorted((ROOT / "src").glob("*.rs"))
    }
    mutating = borrowers(files, MUTABLE)
    reading = mutating | borrowers(files, SHARED)
    problems = set()

    def report(name: str, code: str, offset: int, callee: str, is_mutable: bool) -> None:
        if callee in (reading if is_mutable else mutating) or callee in (
            PRIMITIVES if is_mutable else {"with_state_mut", "state_mut"}
        ):
            line = code.count("\n", 0, offset) + 1
            kind = "mutable" if is_mutable else "shared"
            problems.add((name, line, f"{callee}() borrows STATE during a {kind} borrow"))

    for name, code in files.items():
        for start, end, is_mutable in guarded_regions(code):
            for callee, offset in called(code, start, end):
                report(name, code, offset, callee, is_mutable)
            macros = r"\b(?:ISSET|SET|UNSET|TOGGLE)!" if is_mutable else r"\b(?:SET|UNSET|TOGGLE)!"
            for macro in re.compile(macros).finditer(code, start, end):
                line = code.count("\n", 0, macro.start()) + 1
                problems.add((name, line, f"{macro.group()} borrows STATE during a borrow"))
        # A guard among the arguments of a call lives until the call returns.
        for match in CALL.finditer(code):
            if match.group(3) or match.group(2) in PRIMITIVES:
                continue
            end = closing(code, match.end() - 1)
            for guard in GUARD.finditer(code, match.end(), end):
                inner = code[match.end() : guard.start()]
                if not re.search(r"[{|]", inner):
                    report(name, code, match.start(), match.group(2), bool(guard.group(1)))

    for name, line, message in sorted(problems):
        print(f"{name}:{line}: {message}")
    if not problems:
        print("No nested borrows of STATE found.")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
