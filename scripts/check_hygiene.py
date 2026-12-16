"""Repo hygiene check: the public repository must not describe anyone's
personal setup. See CONTRIBUTING.md ("Repo hygiene check").

Scans the repository's files, the commit messages of base..head and the
pull request title and body for public patterns (below) and the patterns
of a private denylist. Inputs (env, all optional except the denylist in
CI, GITHUB_ACTIONS=true): HYGIENE_DENYLIST or MC_HYGIENE_DENYLIST_FILE,
HYGIENE_BASE_SHA, HYGIENE_HEAD_SHA, HYGIENE_PR_TITLE, HYGIENE_PR_BODY.
Exceptions: scripts/hygiene-allow.txt.

--extra-path DIR (repeatable) also scans every file under DIR, a directory
outside the repository such as CI evidence: contents line by line (files
with NUL bytes are listed by name, not scanned) and each file's path
relative to DIR. The allow file never exempts these files.

CI logs are public: a hit prints only its location and the pattern's name
or private pattern number, never the matched text, the line or the
pattern, and never the path of a file whose path matched.

Run from anywhere inside the repository; tests: scripts/test-hygiene.sh.
Standard library only. Exit status 0 clean, 1 on any hit or error.
"""

import argparse
import fnmatch
import ipaddress
import os
import re
import subprocess
import sys

RANGES = {
    "rfc1918-ip": ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"),
    "cgnat-ip": ("100.64.0.0/10",),
}
NETWORKS = {
    name: [ipaddress.ip_network(cidr) for cidr in cidrs] for name, cidrs in RANGES.items()
}
# The ranges themselves, written as CIDR, name no host.
RANGE_NAMES = {cidr for cidrs in RANGES.values() for cidr in cidrs}
# A dotted quad standing alone (not part of a longer dotted number), with
# an optional /prefix.
QUAD = re.compile(r"(?<![\w.])(\d{1,3}(?:\.\d{1,3}){3})(/\d{1,2})?(?![\w]|\.\d)")
# Lockfiles pin versions that can look like addresses (four-part versions).
LOCK_VERSION = re.compile(r'^\s*version\s*=\s*"[^"]*"\s*,?\s*$')


def ip_hits(line, path):
    if path.endswith(".lock") and LOCK_VERSION.match(line):
        return
    for match in QUAD.finditer(line):
        if match.group(0) in RANGE_NAMES:
            continue
        try:
            address = ipaddress.IPv4Address(match.group(1))
        except ValueError:
            continue
        for name, networks in NETWORKS.items():
            if any(address in net for net in networks):
                yield name


# Hostnames: dot-separated labels before the suffix, not followed by more
# name characters (x.localhost, config.internals are not hostnames).
TAILNET = re.compile(r"(?<![\w.-])(?:[A-Za-z0-9-]+\.)+ts\.net(?![\w-]|\.\w)", re.I)
PRIVATE_HOST = re.compile(
    r"(?<![\w.$-])((?:[A-Za-z0-9-]+\.)+)(?:local|lan|internal|home\.arpa)(?![\w-]|\.\w|\()"
)
# Field access in code (self.local, this.internal) is not a hostname.
CODE_RECEIVERS = {"self.", "this.", "super.", "cls.", "ctx."}


def host_hits(line):
    if TAILNET.search(line):
        yield "tailnet-host"
    for match in PRIVATE_HOST.finditer(line):
        if match.group(1) not in CODE_RECEIVERS:
            yield "private-hostname"


HOME = re.compile(r"/(?:home|Users)/([A-Za-z0-9][A-Za-z0-9._-]*)")
# Placeholder home directories in docs and examples (runner: GitHub's CI).
HOME_PLACEHOLDERS = {"me", "user", "you", "username", "example", "runner"}

EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@((?:[A-Za-z0-9-]+\.)+[A-Za-z]{2,})(?![\w-])")
EXAMPLE_DOMAINS = ("example.com", "example.org", "example.net", "example")
NOREPLY_LOCAL = re.compile(r"(?i)^no-?reply@")


def email_allowed(address, domain):
    domain = domain.lower()
    return (
        any(domain == d or domain.endswith("." + d) for d in EXAMPLE_DOMAINS)
        or domain == "users.noreply.github.com"
        or NOREPLY_LOCAL.match(address) is not None
    )


def email_hits(text):
    for match in EMAIL.finditer(text):
        if not email_allowed(match.group(0), match.group(1)):
            yield "email"


# Spelled in pieces so this file does not match its own patterns.
TOKENS = {
    "ssh-url": re.compile(r"(?i)\bssh:" + "//"),
    "github-token": re.compile(r"\b(?:ghp" + r"_[A-Za-z0-9]{20,}|github" + r"_pat_)"),
    "tailscale-key": re.compile(r"\btskey" + "-"),
    "private-key": re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE" + " KEY-----"),
    # This project's API tokens (src/tokens.rs): 32 random bytes in hex.
    "mc-token": re.compile(r"\bmc" + r"_[0-9a-f]{64}\b"),
}


def text_hits(line):
    """Public patterns in free text (commit messages, pull requests)."""
    return generic_hits(line, "")


def generic_hits(line, path):
    """Names of the public patterns <line> (of file <path>) matches."""
    yield from ip_hits(line, path)
    yield from host_hits(line)
    for match in HOME.finditer(line):
        if match.group(1).lower() not in HOME_PLACEHOLDERS:
            yield "home-path"
    yield from email_hits(line)
    for name, pattern in TOKENS.items():
        if pattern.search(line):
            yield name


GENERIC_NAMES = (
    *RANGES,
    "tailnet-host",
    "private-hostname",
    "home-path",
    "email",
    *TOKENS,
)

# Always allowed, wherever they appear (removed from a line before any
# pattern sees it): this repository's own public names.
ALWAYS_ALLOWED = (
    "ghcr.io/alanko0511/mission-control",
    "github.com/alanko0511/mission-control",
    "CLAUDE.md",
)
# Allowed only in one file: the copyright holder.
ALLOWED_IN = {"LICENSE": ("Alan Ko",)}


def scrub(line, path=None):
    for literal in ALWAYS_ALLOWED + ALLOWED_IN.get(path, ()):
        line = line.replace(literal, " ")
    return line


class ConfigError(Exception):
    """A setup problem; its message never contains scanned text or patterns."""


# In CI the private denylist is mandatory (no way to turn this off).
NO_DENYLIST_IN_CI = (
    "no private denylist: the repository secret HYGIENE_DENYLIST is not available "
    "to this run (missing or empty, or no patterns; pull requests from forks get no secrets)"
)


def load_denylist():
    """The private patterns as [(line number, compiled regex)], or None when
    no denylist is configured. HYGIENE_DENYLIST (the list itself) wins over
    MC_HYGIENE_DENYLIST_FILE (a path to it)."""
    source = os.environ.get("HYGIENE_DENYLIST", "")
    if not source:
        path = os.environ.get("MC_HYGIENE_DENYLIST_FILE", "")
        if not path:
            return None
        try:
            with open(path, "rb") as f:
                source = f.read().decode("utf-8", "replace")
        except OSError:
            raise ConfigError("the private denylist file cannot be read") from None
    patterns = []
    for number, line in enumerate(source.splitlines(), 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        try:
            patterns.append((number, re.compile(line)))
        except re.error:
            # Only the line number: the message would quote the pattern.
            raise ConfigError(f"private denylist line {number}: invalid regex") from None
    return patterns


ALLOW_FILE = "scripts/hygiene-allow.txt"


class AllowEntry:
    def __init__(self, line_number, glob, selector):
        self.line_number = line_number
        self.glob = glob
        self.selector = selector
        self.used = False

    def exempts(self, path, selector):
        return fnmatch.fnmatchcase(path, self.glob) and (
            self.selector == selector
            or (self.selector == "private:*" and selector.startswith("private:"))
        )


def load_allow(errors):
    """Entries of the allow file; problems are appended to <errors>."""
    if not os.path.isfile(ALLOW_FILE):
        return []
    with open(ALLOW_FILE, "rb") as f:
        text = f.read().decode("utf-8", "replace")
    entries = []
    for number, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        fields = line.split(None, 2)
        where = f"{ALLOW_FILE}:{number}"
        if len(fields) < 3 or not fields[2].strip():
            errors.append(f"{where}: needs <path-glob> <selector> <reason>")
            continue
        glob, selector, _reason = fields
        valid = (
            selector in GENERIC_NAMES
            or selector == "private:*"
            or re.fullmatch(r"private:[1-9][0-9]*", selector)
        )
        if not valid:
            errors.append(f"{where}: unknown selector (a pattern name, private:N or private:*)")
            continue
        entries.append(AllowEntry(number, glob, selector))
    return entries


class Report:
    """Hits as (path or None, selector, printed location). Selectors are
    generic pattern names or private:N."""

    def __init__(self, private, allow):
        self.private = private or []
        self.allow = allow
        self.hits = []

    def add(self, path, selector, location):
        exempting = [e for e in self.allow if path is not None and e.exempts(path, selector)]
        for entry in exempting:
            entry.used = True
        if not exempting:
            self.hits.append((selector, location))

    def private_hits(self, line):
        return [f"private:{n}" for n, rx in self.private if rx.search(line)]

    def scan(self, location, text, generic, path=None, private=True):
        """Check each line of <text>; <location>(n) names line n in the
        output, <generic>(line) yields the public pattern names it matches."""
        for number, line in enumerate(text.splitlines(), 1):
            line = scrub(line, path)
            found = [*generic(line), *(self.private_hits(line) if private else [])]
            for selector in dict.fromkeys(found):
                self.add(path, selector, location(number))

    def check_path(self, path):
        """Check a file's path; True when it matched a private pattern (the
        path must then never be printed)."""
        selectors = self.private_hits(scrub(path))
        for selector in selectors:
            self.add(path, selector, "tracked file path")
        return bool(selectors)

    def lines(self):
        for selector, location in dict.fromkeys(self.hits):
            name = selector.replace("private:", "private pattern #")
            yield f"{location}: {name}"


def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True).stdout


def git_ok(*args):
    return subprocess.run(["git", *args], capture_output=True).returncode == 0


def is_commit(rev):
    return git_ok("rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}")


def commit_range():
    """The git rev-list arguments for the commits to check, or None.

    HYGIENE_BASE_SHA..HYGIENE_HEAD_SHA (head defaults to HEAD); an all-zero
    or unknown base checks only the head commit. Without a base: the
    branch since merge-base(origin/main, HEAD), if origin/main exists."""
    base = os.environ.get("HYGIENE_BASE_SHA", "").strip()
    head = os.environ.get("HYGIENE_HEAD_SHA", "").strip() or "HEAD"
    if not is_commit(head):
        raise ConfigError("HYGIENE_HEAD_SHA is not a commit in this clone")
    if base:
        if set(base) == {"0"}:
            return ["-1", head]
        if not is_commit(base):
            notice("HYGIENE_BASE_SHA is not in this clone; checking only the head commit")
            return ["-1", head]
        return [f"{base}..{head}"]
    if not is_commit("origin/main"):
        return None
    merge_base = git("merge-base", "origin/main", head).decode().strip()
    return [f"{merge_base}..{head}"]


def commits(revs):
    """(sha, identities, message) for each commit of <revs>."""
    out = git("log", "-z", "--format=%H%x1f%an <%ae>%n%cn <%ce>%x1f%B", *revs)
    for record in out.decode("utf-8", "replace").split("\0"):
        if record:
            sha, identities, message = record.split("\x1f", 2)
            yield sha, identities, message


def repo_files():
    """Tracked files plus untracked, not ignored ones (a local run checks
    work before it is committed; a CI checkout has none)."""
    out = git("ls-files", "-z", "--cached", "--others", "--exclude-standard")
    paths = (p.decode("utf-8", "replace") for p in out.split(b"\0") if p)
    # Deleted but not yet staged files have nothing to read.
    return [p for p in dict.fromkeys(paths) if os.path.lexists(p)]


def notice(message):
    print(f"NOTICE: {message}")
    if os.environ.get("GITHUB_ACTIONS") == "true":
        print(f"::notice::{message}")


def scan_files(report):
    paths = repo_files()
    for path in paths:
        # A path that matches a private pattern is never printed, not even
        # for the other hits in that file.
        label = "tracked file with a flagged path" if report.check_path(path) else path
        if os.path.islink(path):
            continue
        with open(path, "rb") as f:
            data = f.read()
        if b"\0" in data:
            continue
        report.scan(
            lambda n, label=label: f"{label}:{n}",
            data.decode("utf-8", "replace"),
            lambda line, path=path: generic_hits(line, path),
            path,
        )
    return len(paths)


def scan_commits(report):
    revs = commit_range()
    if revs is None:
        notice("no commit range (HYGIENE_BASE_SHA or origin/main); commit messages not checked")
        return 0
    count = 0
    for sha, identities, message in commits(revs):
        count += 1
        report.scan(lambda n, sha=sha: f"commit {sha}", message, text_hits)
        # Names and addresses: only the email rule (noreply addresses pass).
        report.scan(
            lambda n, sha=sha: f"commit {sha} author/committer",
            identities,
            email_hits,
            private=False,
        )
    return count


def scan_extra(report, directory):
    """Scan the files under <directory> (not part of the repository): hits
    are reported as extra:<relative path>:<line>, or "extra file path" for
    a path that matched (then the path is never printed). Returns
    (files scanned, binary files listed)."""
    if not os.path.isdir(directory) or os.path.islink(directory):
        raise ConfigError("--extra-path is not a directory")
    scanned = binary = 0
    for parent, subdirectories, names in os.walk(directory):
        subdirectories.sort()
        for name in sorted(names):
            full = os.path.join(parent, name)
            path = os.path.relpath(full, directory)
            hits = [
                *dict.fromkeys(generic_hits(path, "")),
                *report.private_hits(scrub(path)),
            ]
            for selector in hits:
                # path None: allow entries never exempt extra files.
                report.add(None, selector, "extra file path")
            label = "extra file with a flagged path" if hits else f"extra:{path}"
            scanned += 1
            if os.path.islink(full) or not os.path.isfile(full):
                report.add(None, "not-a-regular-file", label)
                continue
            with open(full, "rb") as f:
                data = f.read()
            if b"\0" in data:
                binary += 1
                print(f"extra file not scanned (binary): {label.removeprefix('extra:')}")
                continue
            report.scan(
                lambda n, label=label: f"{label}:{n}",
                data.decode("utf-8", "replace"),
                lambda line: generic_hits(line, ""),
            )
    return scanned, binary


def run(extra_paths=()):
    # The denylist first: a relative MC_HYGIENE_DENYLIST_FILE is relative
    # to where the check was started.
    private = load_denylist()
    if not private and os.environ.get("GITHUB_ACTIONS") == "true":
        raise ConfigError(NO_DENYLIST_IN_CI)
    extra_paths = [os.path.abspath(p) for p in extra_paths]
    os.chdir(git("rev-parse", "--show-toplevel").decode().strip())
    errors = []
    allow = load_allow(errors)
    if private is None:
        notice(
            "no private denylist (HYGIENE_DENYLIST or MC_HYGIENE_DENYLIST_FILE); "
            "only the public patterns were checked"
        )
    report = Report(private, allow)
    files = scan_files(report)
    commit_count = scan_commits(report)
    extra_files = extra_binary = 0
    for directory in extra_paths:
        files_here, binary_here = scan_extra(report, directory)
        extra_files += files_here
        extra_binary += binary_here
    for name, var in (("pr-title", "HYGIENE_PR_TITLE"), ("pr-body", "HYGIENE_PR_BODY")):
        report.scan(lambda n, name=name: name, os.environ.get(var, ""), text_hits)
    for entry in allow:
        if not entry.used and not entry.selector.startswith("private:"):
            errors.append(f"{ALLOW_FILE}:{entry.line_number}: stale entry (nothing to exempt)")

    hits = list(report.lines())
    for line in [*hits, *errors]:
        print(line)
    applied = "not applied" if private is None else f"{len(private)} patterns"
    failed = bool(hits or errors)
    print(
        f"hygiene: files scanned: {files}; commits scanned: {commit_count}; "
        + (
            f"extra files scanned: {extra_files} ({extra_binary} binary, names only); "
            if extra_paths
            else ""
        )
        + f"private denylist: {applied}; "
        + (f"FAILED ({len(hits)} hits, {len(errors)} errors)" if failed else "OK")
    )
    return 1 if failed else 0


def main():
    parser = argparse.ArgumentParser(description="Repo hygiene check (CONTRIBUTING.md).")
    parser.add_argument(
        "--extra-path",
        action="append",
        default=[],
        metavar="DIR",
        help="also scan the files under DIR (e.g. CI evidence); repeatable",
    )
    args = parser.parse_args()
    try:
        return run(args.extra_path)
    except ConfigError as e:
        print(f"hygiene: FAIL: {e}")
    except Exception as e:  # noqa: BLE001
        # CI logs are public, and an exception's message or traceback can
        # quote a scanned line, a file name or a private pattern: report only
        # the exception's type.
        print(f"hygiene: FAIL: internal error ({type(e).__name__}); details suppressed")
    return 1


if __name__ == "__main__":
    sys.exit(main())
