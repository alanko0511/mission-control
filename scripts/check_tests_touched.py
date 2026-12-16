"""Tests-touched check: a change to production code comes with a change to
a test. See CONTRIBUTING.md ("Tests-touched check"). There is no bypass
(no label, trailer, pull request text or env switch); to change what
counts, change this file in a reviewed pull request.

Compares base...head (from their merge base, like a pull request):
HYGIENE_BASE_SHA and HYGIENE_HEAD_SHA, the range CI already passes to the
hygiene check (pull request base and head; a push's before and after).

Production code: Rust under src/ and crates/*/src/ (not the test-support
crate), build.rs, migrations/, templates/ (askama; any non-whitespace
change counts, template comments too). Test evidence: any change under tests/,
crates/*/tests/, crates/test-support/, scripts/test-*.sh, scripts/e2e*.sh,
or an added or removed line inside test code of a production file (an item
under #[cfg(test)] or a test attribute such as #[test], #[tokio::test],
#[sqlx::test]). Not counted as production: changes to comments and
whitespace only (but doc comments on clap derives are --help text, so
code), deleted lines without added code, renames with identical content.

Run from anywhere inside the repository; tests: scripts/test-tests-touched.sh.
Standard library only. Exit status 0 OK or skipped (NOTICE), 1 on failure
or error.
"""

import os
import re
import subprocess
import sys

FIX_HINT = "add or change a test that fails without this change"


class ConfigError(Exception):
    pass


def git_run(*args):
    return subprocess.run(["git", *args], capture_output=True, stdin=subprocess.DEVNULL)


def git(*args):
    result = git_run(*args)
    if result.returncode != 0:
        message = result.stderr.decode("utf-8", "replace").strip().splitlines()
        raise ConfigError(f"git {args[0]} failed: {message[-1] if message else result.returncode}")
    return result.stdout


def is_commit(rev):
    return git_run("rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}").returncode == 0


def notice(message):
    print(f"NOTICE: {message}")
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print(f"::notice::{message}")


def is_test_path(path):
    return (
        path.startswith("tests/")
        or re.match(r"crates/[^/]+/tests/", path) is not None
        or path.startswith("crates/test-support/")
        or re.fullmatch(r"scripts/(test-[^/]*|e2e[^/]*)\.sh", path) is not None
    )


def is_production_path(path):
    if is_test_path(path):
        return False
    return (
        (path.startswith("src/") and path.endswith(".rs"))
        or (re.match(r"crates/[^/]+/src/", path) is not None and path.endswith(".rs"))
        or path == "build.rs"
        or path.startswith("migrations/")
        or path.startswith("templates/")
    )


# --- Rust lexing -----------------------------------------------------------


class Token:
    __slots__ = ("text", "first", "last")

    def __init__(self, text, first, last):
        self.text = text
        self.first = first  # line numbers, 1-based
        self.last = last


IDENT = re.compile(r"[A-Za-z0-9_]|[^\x00-\x7f]")
STRING_PREFIXES = {"r", "b", "br", "c", "cr"}


def lex_rust(source, docs=False):
    """The tokens of Rust <source>: identifiers and numbers (runs of word
    characters), string, char and byte literals (one token each, quotes
    included), lifetimes and single punctuation characters. Comments and
    whitespace are dropped, doc comments too unless <docs>. Lenient: an
    unterminated literal or comment ends at the end of the file."""
    n = len(source)
    tokens = []
    line = 1  # the line of source[pos]
    pos = 0

    def advance(to, keep):
        nonlocal line, pos
        text = source[pos:to]
        last = line + text.count("\n")
        if keep:
            tokens.append(Token(text, line, last))
        line, pos = last, to

    def string_end(j, raw, hashes):
        """Index just past the string whose opening quote is at <j>; a raw
        string has no escapes and ends at a quote and <hashes> #."""
        j += 1
        closing = '"' + "#" * hashes
        while j < n:
            if not raw and source[j] == "\\":
                j += 2
            elif source.startswith(closing, j):
                return j + len(closing)
            else:
                j += 1
        return n

    def char_end(j):
        """Index just past the char literal whose opening quote is at <j>."""
        j += 1
        while j < n and source[j] != "'":
            j += 2 if source[j] == "\\" else 1
        return min(j + 1, n)

    while pos < n:
        i = pos
        c = source[i]
        if c.isspace():
            advance(i + 1, False)
        elif source.startswith("//", i):
            end = source.find("\n", i)
            doc = source.startswith(("///", "//!"), i) and not source.startswith("////", i)
            advance(n if end < 0 else end, docs and doc)
        elif source.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if source.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif source.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    j += 1
            doc = source.startswith(("/**", "/*!"), i) and not source.startswith(
                ("/***", "/**/"), i
            )
            advance(j, docs and doc)
        elif c == '"':
            advance(string_end(i, False, 0), True)
        elif c == "'":
            if source.startswith("\\", i + 1) or source.startswith("'", i + 2):
                advance(char_end(i), True)
            else:
                # A lifetime or a label: the quote and the name.
                j = i + 1
                while j < n and IDENT.match(source[j]):
                    j += 1
                advance(j, True)
        elif IDENT.match(c):
            j = i
            while j < n and IDENT.match(source[j]):
                j += 1
            word = source[i:j]
            if word in STRING_PREFIXES:
                k = j
                while k < n and source[k] == "#" and word.endswith("r"):
                    k += 1
                if k < n and source[k] == '"':
                    j = string_end(k, word.endswith("r"), k - j)
            advance(j, True)
        else:
            advance(i + 1, True)
    return tokens


def lex_sql(source):
    """The tokens of SQL <source>, comments (--, nested /* */) and
    whitespace dropped; quoted strings and identifiers are one token."""
    tokens = []
    pattern = re.compile(
        r"(?P<skip>--[^\n]*|\s+)|(?P<comment>/\*)|'(?:[^']|'')*'?|\"(?:[^\"]|\"\")*\"?"
        r"|(?P<dollar>\$[A-Za-z_]*\$)|\w+|.",
        re.S,
    )
    line, i, n = 1, 0, len(source)
    while i < n:
        match = pattern.match(source, i)
        end = match.end()
        if match.group("comment"):
            depth = 1
            while end < n and depth:
                if source.startswith("/*", end):
                    depth, end = depth + 1, end + 2
                elif source.startswith("*/", end):
                    depth, end = depth - 1, end + 2
                else:
                    end += 1
        elif match.group("dollar"):
            close = source.find(match.group("dollar"), end)
            end = n if close < 0 else close + len(match.group("dollar"))
        text = source[i:end]
        last = line + text.count("\n")
        if not (match.group("skip") or match.group("comment")):
            tokens.append(Token(text, line, last))
        line, i = last, end
    return tokens


def lex_words(source):
    """Whitespace-separated words of any other text."""
    return [
        Token(word, number, number)
        for number, text in enumerate(source.splitlines(), 1)
        for word in text.split()
    ]


# clap turns the doc comments of these derives into --help text.
CLAP_DERIVE = re.compile(r"derive\s*\([^)]*\b(?:Parser|Subcommand|Args|ValueEnum)\b")


def lex(path, source, docs):
    if path.endswith(".rs"):
        return lex_rust(source, docs)
    if path.endswith(".sql"):
        return lex_sql(source)
    return lex_words(source)


# --- test regions ----------------------------------------------------------


def matching(tokens, i, open_, close):
    """Index of the token closing the <open_> at <i> (the last token if
    unbalanced)."""
    depth = 0
    for j in range(i, len(tokens)):
        if tokens[j].text == open_:
            depth += 1
        elif tokens[j].text == close:
            depth -= 1
            if depth == 0:
                return j
    return len(tokens) - 1


def is_test_attribute(words):
    """<words>: the tokens between #[ and ]. A test function attribute
    (#[test], #[tokio::test], #[sqlx::test(...)]) or a cfg that holds only
    under test (cfg(test), cfg(all(test, ...)); not, any: no)."""
    path = []
    for word in words:
        if word in ("(", "="):
            break
        path.append(word)
    if path and path[-1] == "test" and all(w == ":" or IDENT.match(w) for w in path):
        return True
    if path == ["cfg"]:
        return "test" in words and "not" not in words and "any" not in words
    return False


def item_end(tokens, k):
    """Index of the last token of the item starting at <k>: its closing
    brace, or its ';' when it has no body."""
    depth = 0
    for j in range(k, len(tokens)):
        text = tokens[j].text
        if text in "([":
            depth += 1
        elif text in ")]":
            depth -= 1
        elif depth == 0 and text == "{":
            return matching(tokens, j, "{", "}")
        elif depth == 0 and text == ";":
            return j
    return len(tokens) - 1


def test_regions(source):
    """Line ranges [(first, last)] of the test code in Rust <source>: items
    under a test attribute or #[cfg(test)], attributes included; the whole
    file for an inner #![cfg(test)]."""
    tokens = lex_rust(source)
    regions = []
    i = 0
    while i < len(tokens):
        if tokens[i].text != "#":
            i += 1
            continue
        inner = i + 1 < len(tokens) and tokens[i + 1].text == "!"
        bracket = i + 2 if inner else i + 1
        if bracket >= len(tokens) or tokens[bracket].text != "[":
            i += 1
            continue
        if inner:
            close = matching(tokens, bracket, "[", "]")
            words = [t.text for t in tokens[bracket + 1 : close]]
            if is_test_attribute(words):
                return [(1, source.count("\n") + 1)]
            i = close + 1
            continue
        # Outer attributes: all of them, then the item they apply to.
        start, test = i, False
        while i + 1 < len(tokens) and tokens[i].text == "#" and tokens[i + 1].text == "[":
            close = matching(tokens, i + 1, "[", "]")
            test = test or is_test_attribute([t.text for t in tokens[i + 2 : close]])
            i = close + 1
        if test and i < len(tokens):
            end = item_end(tokens, i)
            regions.append((tokens[start].first, tokens[end].last))
            i = end + 1
    return regions


def in_regions(line, regions):
    return any(first <= line <= last for first, last in regions)


# --- git ---------------------------------------------------------------------

HUNK = re.compile(rb"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@")


def diff_args(base, head):
    """git diff arguments for base to head; head None: the working tree."""
    return ["diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M", base] + (
        [head] if head else []
    )


def changed_lines(base, head, status, old_path, new_path):
    """(deleted old line numbers, added new line numbers) of one file."""
    if status == "?":
        return [], list(range(1, read(head, new_path).count("\n") + 2))
    out = git(*diff_args(base, head), "-U0", "--", *dict.fromkeys((old_path, new_path)))
    deleted, added = [], []
    for raw in out.split(b"\n"):
        match = HUNK.match(raw)
        if match:
            a, b, c, d = match.groups()
            a, b, c, d = int(a), int(b or 1), int(c), int(d or 1)
            deleted.extend(range(a, a + b))
            added.extend(range(c, c + d))
    return deleted, added


def read(rev, path):
    """A file at <rev>, or in the working tree (rev None)."""
    if rev is None:
        with open(path, "rb") as f:
            data = f.read()
    else:
        data = git("show", f"{rev}:{path}")
    return data.decode("utf-8", "replace")


def changes(base, head):
    """(status, old path, new path) of each changed file, renames detected;
    for the working tree (head None) untracked files too, status "?"."""
    if head is None:
        out = git("ls-files", "-z", "--others", "--exclude-standard")
        for path in out.split(b"\0"):
            if path:
                path = path.decode("utf-8", "replace")
                yield "?", path, path
    out = git(*diff_args(base, head), "--name-status", "-z")
    fields = [f.decode("utf-8", "replace") for f in out.split(b"\0")]
    i = 0
    while i < len(fields) and fields[i]:
        status = fields[i]
        if status[0] in "RC":
            yield status, fields[i + 1], fields[i + 2]
            i += 3
        else:
            yield status, fields[i + 1], fields[i + 1]
            i += 2


def classify(base, head, status, old_path, new_path):
    """("production" | "cosmetic" | "renamed" | "removed", test regions
    changed) for a changed production file."""
    if status[0] == "D":
        return "removed", 0
    if status == "R100":
        return "renamed", 0
    added_file = status[0] in "A?"
    old = "" if added_file else read(base, old_path)
    new = read(head, new_path)
    docs = bool(CLAP_DERIVE.search(old) or CLAP_DERIVE.search(new))
    new_tokens = lex(new_path, new, docs)
    if [t.text for t in lex(old_path, old, docs)] == [t.text for t in new_tokens]:
        return "cosmetic", 0
    deleted, added = changed_lines(base, head, status, old_path, new_path)
    code_lines = {line for t in new_tokens for line in range(t.first, t.last + 1)}
    rust = new_path.endswith(".rs")
    new_regions = test_regions(new) if rust else []
    old_regions = test_regions(old) if rust and not added_file else []
    # A region changed in place shows up in both versions: count it once.
    touched = max(
        len({r for r in new_regions for line in added if r[0] <= line <= r[1]}),
        len({r for r in old_regions for line in deleted if r[0] <= line <= r[1]}),
    )
    production = any(line in code_lines and not in_regions(line, new_regions) for line in added)
    return ("production" if production else "removed"), touched


def diff_range():
    """(base, head) to compare, head None for the working tree; None when
    there is nothing to compare against.

    HYGIENE_BASE_SHA...HYGIENE_HEAD_SHA (head defaults to HEAD): from their
    merge base, like a pull request. An all-zero base (a new branch) checks
    only the head commit. Without a base: merge-base(origin/main, HEAD) to
    the working tree, untracked files included (a local run checks work
    before it is committed)."""
    base = os.environ.get("HYGIENE_BASE_SHA", "").strip()
    head_sha = os.environ.get("HYGIENE_HEAD_SHA", "").strip()
    head = head_sha or "HEAD"
    if not is_commit(head):
        raise ConfigError("HYGIENE_HEAD_SHA is not a commit in this clone")
    if base and set(base) == {"0"}:
        if is_commit(f"{head}^"):
            return f"{head}^", head
        empty_tree = git("hash-object", "-t", "tree", "--stdin").decode().strip()
        return empty_tree, head
    if base and not is_commit(base):
        notice("HYGIENE_BASE_SHA is not in this clone; tests-touched check skipped")
        return None
    if not base:
        if not is_commit("origin/main"):
            notice("no range (HYGIENE_BASE_SHA or origin/main); tests-touched check skipped")
            return None
        base = "origin/main"
    merge_base = git_run("merge-base", base, head)
    if merge_base.returncode != 0:
        raise ConfigError("the base and the head have no common history")
    return merge_base.stdout.decode().strip(), (head if head_sha else None)


def run():
    os.chdir(git("rev-parse", "--show-toplevel").decode().strip())
    found = diff_range()
    if found is None:
        return 0
    base, head = found
    production, tests, regions, cosmetic = [], [], 0, []
    for status, old_path, new_path in changes(base, head):
        if is_test_path(new_path) or is_test_path(old_path):
            tests.append(new_path)
        elif is_production_path(new_path) or is_production_path(old_path):
            kind, touched = classify(base, head, status, old_path, new_path)
            regions += touched
            if kind == "production":
                production.append(new_path)
            elif kind == "cosmetic":
                cosmetic.append(new_path)
    if cosmetic:
        print(f"not counted (comments or whitespace only): {', '.join(cosmetic)}")
    failed = bool(production) and not (tests or regions)
    if production:
        print("production code changed:")
        for path in production:
            print(f"  {path}")
    if tests or regions:
        print("tests changed:")
        for path in tests:
            print(f"  {path}")
        if regions:
            print(f"  {regions} test region(s) in production files")
    if failed:
        print(
            f"FAIL: no test changed: {FIX_HINT} (tests/, crates/*/tests/, or a #[test] in "
            "a #[cfg(test)] module). There is no bypass; see CONTRIBUTING.md."
        )
    print(
        f"tests-touched: {len(production)} production file(s) changed, "
        f"{len(tests) + regions} test file(s)/region(s) changed; " + ("FAILED" if failed else "OK")
    )
    return 1 if failed else 0


def main():
    try:
        return run()
    except ConfigError as e:
        print(f"tests-touched: FAIL: {e}")
    except Exception as e:  # noqa: BLE001
        print(f"tests-touched: FAIL: internal error ({type(e).__name__}: {e})")
    return 1


if __name__ == "__main__":
    sys.exit(main())
