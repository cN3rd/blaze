#!/usr/bin/env python3
# /// script
# requires-python = ">=3.10"
# dependencies = ["tree-sitter==0.25.2", "tree-sitter-rust==0.24.0"]
# ///
"""Deterministic Blaze Rust++ -> Rust 2024 codemods.

    uv run tools/rustify/rustify.py RULE [--apply] PATH...

PATH may be a .rs file or a directory (walked for *.rs). Without --apply the
unified diff is printed. Sites the rule cannot rewrite safely are reported on
stderr as `path:line: rule: reason` and left unchanged.

Rules, in the order they must run (each step relies on the ones before it):

  1 using-params  `fn f(a: A) -> R using alloc: Alloc<'_> {` -> `fn f(a: A, alloc: Alloc<'_>) -> R {`.
                  Every `using` binding (bare or parenthesized) becomes a trailing parameter.
  2 with-scopes   `with alloc = X { body }` -> `{ let alloc = X; body }`; `with alloc = alloc`
                  just drops the header. The binding carries X to the calls of step 4/5.
  3 register-tool PATHs are crate roots using `#[blaze::...]`: adds `#![register_tool(blaze)]`
                  and merges `register_tool`/`custom_inner_attributes` into `#![feature]`.
  4 alloc-args    Appends `alloc` to calls whose callee takes a trailing `alloc: ...Alloc...`,
                  decided from an index of every signature in the given files: only when the
                  argument count fits an alloc-taking definition, no same-named workspace
                  definition without it fits, no core/alloc/std/Cargo.lock definition of that
                  kind and arity exists, and the name is not bound locally. The rest is rustc's.
  5 rustc-args    PATHs are `cargo check --message-format=json` output. Applies, then loop
                  `cargo check` -> rustc-args until it applies nothing:
                  - E0061/E0057: add a missing `Alloc` argument as `alloc`; drop a surplus one;
                  - E0425/E0308 on `alloc`: use the place value of the enclosing `with` in HEAD;
                  - E0502/E0503/E0505/E0382 on a place argument: bind it at the block top;
                  - E0609/E0599 on a `Guarded<..>` receiver: reach it through `.as_ref()`;
                  - rustc's machine-applicable fix for the lints in MACHINE_LINTS (braces,
                    parens, imports unused under every cfg, `unreachable_pub`, ...).
  6 inline-alloc  `{ let alloc = PLACE; .. f(x, alloc) .. }` -> `{ .. f(x, PLACE) .. }` for a
                  local or field path; a call value keeps its `let` (evaluated once). Only
                  after step 5's fixpoint for that code: an unused binding is kept. Skips
                  bodies that rebind `alloc` or the place, macros, and closures over a field.
  7 unwrap-blocks Inlines bare statement blocks `{ a; b; }` that declare nothing at their own
                  level; skips macro bodies, operands and multi-line literals. Then step 5
                  again (rustc-args also removes braces rustc calls unused).
    with-restore  Each bare `alloc` inside a HEAD `with alloc = PLACE { .. }` scope -> `PLACE`
                  (token-aligned to HEAD). Repairs bindings dropped before rustc added
                  their arguments, in one pass instead of one rustc round per crate.
    strip-pure    `pure fn` -> `fn` (items and fn-pointer types); syntax only, any time.
  8 parse-semis   rustc's machine-applicable "expected `;`" fixes from a parse-only run of
                  each file, so it also works outside buildable crates.
"""

import argparse
import difflib
from pathlib import Path
import json
import os
import re
import subprocess
import sys

from tree_sitter import Language, Parser
import tree_sitter_rust

_PARSER = Parser(Language(tree_sitter_rust.language()))


class _CachedParser:
    """`PARSER.parse(source)` memoized by the source's bytes: diagnostic modes parse one file once
    per diagnostic, and sources do not change while edits are collected."""

    def __init__(self):
        self._cache = {}

    def parse(self, source, *args, **kwargs):
        if args or kwargs:
            return _PARSER.parse(source, *args, **kwargs)
        key = bytes(source)
        tree = self._cache.get(key)
        if tree is None:
            if len(self._cache) > 4096:
                self._cache.clear()
            tree = self._cache[key] = _PARSER.parse(key)
        return tree


PARSER = _CachedParser()
COMMENTS = {"block_comment", "line_comment"}
OPAQUE = COMMENTS | {"string_literal", "raw_string_literal", "char_literal"}
IDENT = re.compile(rb"(?:r#)?[A-Za-z_][A-Za-z0-9_]*")


def walk(root, opaque=OPAQUE):
    stack = [root]
    while stack:
        node = stack.pop()
        yield node
        if node.type not in opaque:
            stack.extend(reversed(node.children))


class Tok:
    __slots__ = ("type", "text", "start_byte", "end_byte")

    def __init__(self, type_, text, start, end):
        self.type, self.text, self.start_byte, self.end_byte = type_, text, start, end


_LEAVES = {}


def leaves(source):
    """Memoized: the same file is re-tokenized for every diagnostic that touches it."""
    key = hash(source), len(source)
    if key not in _LEAVES:
        _LEAVES[key] = _leaves(source)
    return _LEAVES[key]


def _leaves(source):
    """Significant tokens: no comments, literals as one token, `->`/`=>` glued.

    Inside error-recovery regions tree-sitter lexes `->` as `-` `>`; gluing keeps
    the `>` from being counted as a closing angle bracket.
    """
    out = []
    for n in walk(PARSER.parse(source).root_node):
        if n.child_count and n.type not in OPAQUE or n.type in COMMENTS or n.is_missing:
            continue
        if n.end_byte == n.start_byte:
            continue
        prev = out[-1] if out else None
        if n.text == b">" and prev and prev.text in (b"-", b"=") and prev.end_byte == n.start_byte:
            out[-1] = Tok(prev.text.decode() + ">", prev.text + b">", prev.start_byte, n.end_byte)
            continue
        out.append(Tok(n.type, n.text, n.start_byte, n.end_byte))
    return out


def error_count(source):
    return sum(1 for n in walk(PARSER.parse(source).root_node) if n.is_error or n.is_missing)


def split_top(source, toks):
    """Split a token run at depth-0 commas; returns (start, end) byte spans."""
    parts, depth, first = [], 0, None
    for t in toks:
        text = t.text
        if text in (b",",) and depth == 0:
            if first is not None:
                parts.append((first, prev))
            first = None
            continue
        if first is None:
            first = t.start_byte
        prev = t.end_byte
        if text in (b"(", b"[", b"{", b"<"):
            depth += 1
        elif text in (b")", b"]", b"}", b">"):
            depth -= 1
        elif text == b">>":
            depth -= 2
    if first is not None:
        parts.append((first, prev))
    return parts


# ---------------------------------------------------------------- using-params

def find_using_clauses(source, toks):
    """Yield (using_index, end_index_exclusive, binding_spans | None)."""
    texts = [t.text for t in toks]
    i = 0
    while i < len(toks):
        if texts[i] != b"using":
            i += 1
            continue
        nxt = texts[i + 1:i + 3]
        if nxt[:1] == [b"("]:
            depth, j = 0, i + 1
            while j < len(toks):
                if texts[j] in (b"(", b"[", b"{"):
                    depth += 1
                elif texts[j] in (b")", b"]", b"}"):
                    depth -= 1
                    if depth == 0:
                        break
                j += 1
            inner = toks[i + 2:j]
            yield i, j + 1, split_top(source, inner)
            i = j + 1
        elif len(nxt) == 2 and nxt[1] == b":":
            depth, j = 0, i + 1
            while j < len(toks):
                text = texts[j]
                if depth == 0 and text in (b"{", b";", b"where", b"="):
                    break
                if text in (b"(", b"[", b"<"):
                    depth += 1
                elif text in (b")", b"]", b">"):
                    depth -= 1
                elif text == b">>":
                    depth -= 2
                if depth < 0:
                    break
                j += 1
            yield i, j, split_top(source, toks[i + 1:j])
            i = j
        else:
            i += 1


def signature_params(toks, i):
    """Token indices (fn, open, close) of the parameter list owning the clause at `i`.

    Walks back from `using` to the nearest `fn NAME` at bracket depth 0 without
    crossing a body or statement boundary. Token-based on purpose: tree-sitter's
    error recovery around other Blaze syntax often loses the enclosing item.
    """
    texts = [t.text for t in toks]
    depth, k = 0, i - 1
    while k >= 0:
        text = texts[k]
        if text in (b")", b"]", b">"):
            depth += 1
        elif text == b">>":
            depth += 2
        elif text in (b"(", b"[", b"<"):
            depth -= 1
        elif depth == 0 and text in (b"{", b"}", b";"):
            return None
        elif depth == 0 and text == b"fn" and k + 1 < i and IDENT.fullmatch(texts[k + 1]):
            j = k + 2
            if j < i and texts[j] == b"<":
                angle = 0
                while j < i:
                    angle += {b"<": 1, b">": -1, b">>": -2}.get(texts[j], 0)
                    j += 1
                    if angle <= 0:
                        break
            if j >= i or texts[j] != b"(":
                return None
            parens, c = 0, j
            while c < i:
                parens += {b"(": 1, b"[": 1, b"{": 1, b")": -1, b"]": -1, b"}": -1}.get(texts[c], 0)
                if parens == 0:
                    return k, j, c
                c += 1
            return None
        if depth < 0:
            return None
        k -= 1
    return None


def insert_params(source, toks, open_i, close_i, bindings):
    """Text edit appending `bindings` to the parameter list, matching its layout."""
    inner = toks[open_i + 1:close_i]
    if not inner:
        at = toks[close_i].start_byte
        return at, at, ", ".join(bindings)
    trailing = inner[-1].text == b","
    last = inner[-2] if trailing else inner[-1]
    if b"\n" not in source[toks[open_i].start_byte:toks[close_i].end_byte]:
        return last.end_byte, last.end_byte, "".join(f", {b}" for b in bindings)
    line_start = source.rfind(b"\n", 0, last.start_byte) + 1
    indent = source[line_start:last.start_byte].decode()
    if indent.strip():
        indent = " " * (len(indent) - len(indent.lstrip()))
    lines = [f"\n{indent}{b}" for b in bindings]
    if trailing:
        return inner[-1].end_byte, inner[-1].end_byte, ",".join(lines) + ","
    return last.end_byte, last.end_byte, "," + ",".join(lines)


def using_params(source):
    toks = leaves(source)
    edits, problems = [], []
    for i, end, spans in find_using_clauses(source, toks):
        start, stop = toks[i].start_byte, toks[end - 1].end_byte
        owner = signature_params(toks, i)
        if owner is None:
            problems.append((start, "not in a fn signature (closure, fn type, macro body?)"))
            continue
        bindings = [source[a:b].decode() for a, b in spans]
        if any(":" not in b for b in bindings):
            problems.append((start, "binding without a type: " + ", ".join(bindings)))
            continue
        # Drop the clause together with the whitespace separating it from the signature;
        # a clause alone on its line takes its line with it.
        cut = start
        while cut > 0 and source[cut - 1] in b" \t":
            cut -= 1
        rest = stop
        while rest < len(source) and source[rest] in b" \t\r":
            rest += 1
        at_line_start = cut == 0 or source[cut - 1] == 0x0A
        if at_line_start and source[rest:rest + 1] == b"\n":
            stop = rest + 1
        elif at_line_start:
            stop = rest
        fn_i, open_i, close_i = owner
        site = [(cut, stop, "")]
        if bindings:
            site.append(insert_params(source, toks, open_i, close_i, bindings))
        # Guard per site: the signature alone must parse at least as well after the move.
        sig = toks[fn_i].start_byte
        before = source[sig:start] + b" " * (toks[end - 1].end_byte - start) + b" {}"
        after = apply_edits(source[sig:stop], [(a - sig, b - sig, t) for a, b, t in site]) + b" {}"
        if error_count(after) > error_count(before):
            problems.append((start, "moved parameters do not parse; left unchanged"))
            continue
        edits += site
    return apply_edits(source, edits), problems


# ---------------------------------------------------------------- with-scopes

BRACE_OWNERS = {b"unsafe", b"match", b"if", b"loop", b"while", b"for", b"async", b"const", b"move", b"|", b"||"}
POSTFIX = {b".", b"?", b"[", b"as"}


def matching(texts, i):
    """Index of the delimiter closing the one opened at `i`."""
    depth = 0
    for k in range(i, len(texts)):
        if texts[k] in (b"(", b"[", b"{"):
            depth += 1
        elif texts[k] in (b")", b"]", b"}"):
            depth -= 1
            if depth == 0:
                return k
    return None


def with_scopes(source):
    """`with a = x, b = y { body }` (or `with (a = x) { .. }`) -> `{ let a = x; let b = y; body }`."""
    toks = leaves(source)
    texts = [t.text for t in toks]
    edits, problems = [], []
    for i, text in enumerate(texts):
        if text != b"with" or i + 2 >= len(toks) or (i and texts[i - 1] in (b".", b"::", b"fn")):
            continue
        paren = texts[i + 1] == b"("
        first = i + 2 if paren else i + 1
        name = first + 1 if texts[first] == b"mut" else first
        if not IDENT.fullmatch(texts[name]) or texts[name + 1:name + 2] != [b"="]:
            continue
        start = toks[i].start_byte
        if paren:
            bind_end = matching(texts, i + 1)
            k = bind_end + 1 if bind_end is not None else len(toks)
        else:
            depth, k = 0, i + 1
            while k < len(toks) and not (depth == 0 and texts[k] in (b"{", b";", b"}")):
                depth += {b"(": 1, b"[": 1, b")": -1, b"]": -1}.get(texts[k], 0)
                k += 1
            bind_end = k
        if k >= len(toks) or texts[k] != b"{":
            problems.append((start, "no body block after the bindings"))
            continue
        if not paren and any(t in BRACE_OWNERS for t in texts[i + 1:k]):
            problems.append((start, "binding value may own the `{`; rewrite by hand"))
            continue
        close = matching(texts, k)
        if close is None:
            problems.append((start, "unbalanced body block"))
            continue
        lets = []
        for a, b in split_top(source, toks[first:bind_end]):
            binding = source[a:b].decode()
            if "=" not in binding:
                break
            lhs, rhs = (part.strip() for part in binding.split("=", 1))
            if lhs != rhs:
                lets.append(f"let {binding};")
        else:
            statement = i == 0 or texts[i - 1] in (b";", b"{", b"}")
            wrap = statement and close + 1 < len(texts) and texts[close + 1] in POSTFIX
            body_open = toks[k].end_byte
            spacing = "" if source[body_open:body_open + 1] in (b" ", b"\n", b"\r") else " "
            edits.append((start, body_open, ("({" if wrap else "{") + "".join(" " + l for l in lets) + spacing))
            if wrap:
                edits.append((toks[close].end_byte, toks[close].end_byte, ")"))
            continue
        problems.append((start, "binding without `=`"))
    return apply_edits(source, edits), problems


# ---------------------------------------------------------------- alloc-args

ALLOC_PARAM = "alloc"


def external_names(repo):
    """Every `fn` name defined outside the workspace: core/alloc/std and Cargo.lock registry crates.

    A call whose name is also defined there may target that definition; only
    type information can tell, so `alloc-args` leaves it to rustc.
    """
    sysroot = subprocess.run(["rustc", "+nightly", "--print", "sysroot"], capture_output=True,
                             text=True, check=True).stdout.strip()
    library = Path(sysroot, "lib/rustlib/src/rust/library")
    roots = [library / crate / "src" for crate in ("core", "alloc", "std")]
    lock = (repo / "Cargo.lock").read_text()
    registries = list(Path.home().glob(".cargo/registry/src/*"))
    for name, version in re.findall(
            r'\[\[package\]\]\nname = "([^"]+)"\nversion = "([^"]+)"\nsource = "registry', lock):
        found = [r / f"{name}-{version}" for r in registries if (r / f"{name}-{version}").is_dir()]
        if not found:
            sys.exit(f"alloc-args: source of {name} {version} not in ~/.cargo/registry; run `cargo fetch`")
        roots.append(found[0])
    missing = [r for r in roots if not r.is_dir()]
    if missing:
        sys.exit(f"alloc-args: missing {missing[0]}; run `rustup +nightly component add rust-src`")
    index = {}
    for root in roots:
        for path in root.rglob("*.rs"):
            for name, has_self, arity in rough_signatures(path.read_bytes()):
                index.setdefault(name, set()).add((has_self, arity))
    return index


FN_HEAD = re.compile(rb"\bfn\s+([A-Za-z_][A-Za-z0-9_]*)\s*")


def rough_signatures(source):
    """(name, has_self, arity) by bracket counting; fast enough for all of std.

    Over-approximates (doc examples count too), which only defers more calls to rustc.
    """
    for m in FN_HEAD.finditer(source):
        i = m.end()
        if source[i:i + 1] == b"<":
            depth = 0
            while i < len(source):
                depth += {60: 1, 62: -1}.get(source[i], 0)
                i += 1
                if depth == 0:
                    break
        if source[i:i + 1] != b"(":
            continue
        depth, commas, j, start = 0, 0, i, i + 1
        while j < len(source):
            c = source[j]
            if c in b"([{<":
                depth += 1
            elif c in b")]}>" and not (c == 62 and source[j - 1:j] in (b"-", b"=")):
                depth -= 1
                if depth == 0:
                    break
            elif c == 44 and depth == 1:
                commas += 1
            j += 1
        params = source[start:j].strip()
        if not params:
            yield m.group(1).decode(), False, 0
            continue
        count = commas + (0 if params.endswith(b",") else 1)
        has_self = re.match(rb"(?:&\s*(?:'\w+\s+)?)?(?:mut\s+)?self\b", params) is not None
        yield m.group(1).decode(), has_self, count - has_self


def signatures(source, toks=None):
    """(name, has_self, arity_without_self, takes_alloc) for every `fn NAME(...)`."""
    toks = toks or leaves(source)
    texts = [t.text for t in toks]
    for k, text in enumerate(texts):
        if text != b"fn" or k + 2 >= len(toks) or not IDENT.fullmatch(texts[k + 1]):
            continue
        j = k + 2
        if texts[j] == b"<":
            angle = 0
            while j < len(toks):
                angle += {b"<": 1, b">": -1, b">>": -2}.get(texts[j], 0)
                j += 1
                if angle <= 0:
                    break
        if j >= len(toks) or texts[j] != b"(":
            continue
        close = matching(texts, j)
        if close is None:
            continue
        params = split_top(source, toks[j + 1:close])
        texts_of = [source[a:b] for a, b in params]
        has_self = bool(texts_of) and re.search(rb"\bself\b", texts_of[0].split(b":")[0]) is not None
        takes_alloc = bool(texts_of) and re.fullmatch(
            rb"(?:mut\s+)?" + ALLOC_PARAM.encode() + rb"\s*:\s*[^,]*\bAlloc\b[^,]*", texts_of[-1].strip()) is not None
        yield texts[k + 1].decode(), has_self, len(params) - has_self, takes_alloc


def build_index(paths):
    index = {}
    for path in paths:
        source = path.read_bytes()
        if b"fn " not in source:
            continue
        for name, has_self, arity, takes_alloc in signatures(source):
            index.setdefault(name, set()).add((has_self, arity, takes_alloc))
    return index


def call_needs_alloc(index, external, name, method, nargs, bare=False, imported=()):
    """True / False / None (ambiguous: leave to rustc)."""
    defs = index.get(name)
    if not defs:
        return False
    takes, plain = set(), set()
    for has_self, arity, takes_alloc in defs:
        if method and not has_self:
            continue
        total = arity + (has_self and not method)
        (takes if takes_alloc else plain).add(total)
    if nargs + 1 not in takes:
        return False
    if nargs in plain or nargs in takes:
        return None
    if bare and name not in imported:
        return True  # an unqualified call reaches an external fn only through a `use`
    for has_self, arity in external.get(name, ()):
        if (has_self and method and arity == nargs) or (not method and arity + has_self == nargs):
            return None
    return True


def alloc_args(source, index, external):
    toks = leaves(source)
    texts = [t.text for t in toks]
    edits, problems = [], []
    imported, in_use = set(), False
    for t in texts:
        in_use = (in_use or t == b"use") and t != b";"
        if in_use and IDENT.fullmatch(t):
            imported.add(t.decode())
    # Names bound locally (`let NAME`, parameters `NAME:`) may be closures or fn values
    # that shadow a same-named workspace fn. Over-approximated per file; those go to rustc.
    local = set()
    for k in range(1, len(texts) - 1):
        if IDENT.fullmatch(texts[k]) and (
                texts[k - 1] == b"let" or (texts[k - 1] == b"mut" and texts[k - 2:k - 1] == [b"let"])
                or (texts[k + 1] == b":" and texts[k - 1] in (b"(", b",", b"|"))):
            local.add(texts[k])
    for k in range(1, len(toks) - 1):
        if texts[k + 1] != b"(" or not IDENT.fullmatch(texts[k]) or texts[k - 1] == b"fn":
            continue
        close = matching(texts, k + 1)
        if close is None:
            continue
        method = texts[k - 1] == b"." and (k < 2 or texts[k - 2] != b".")
        nargs = len(split_top(source, toks[k + 2:close]))
        bare = texts[k - 1] not in (b".", b"::")
        if bare and texts[k] in local:
            continue
        if call_needs_alloc(index, external, texts[k].decode(), method, nargs, bare, imported):
            edits.append(insert_params(source, toks, k + 1, close, [ALLOC_PARAM]))
    return apply_edits(source, edits), problems


# ---------------------------------------------------------------- inline-alloc

EXPR_START = {b"=", b"(", b",", b"{", b"}", b";", b"=>", b"|", b"||", b"[", b":", b"&", b"!", b"return", b"in"}
KEYWORDS = {b"let", b"mut", b"fn", b"if", b"else", b"match", b"loop", b"while", b"for", b"return", b"move",
            b"unsafe", b"as", b"in", b"ref", b"const", b"static", b"struct", b"enum", b"impl", b"crate", b"super"}


def place_value(texts, a, b):
    """True when texts[a:b] is `ident(.ident|.N)*`: a place, so reading it twice is reading it once."""
    if b <= a or not IDENT.fullmatch(texts[a]) or texts[a] in KEYWORDS:
        return False
    k = a + 1
    while k < b:
        if texts[k] != b"." or k + 1 >= b or not (IDENT.fullmatch(texts[k + 1]) or texts[k + 1].isdigit()):
            return False
        k += 2
    return True


def pattern_binds(texts, lo, hi, name):
    """True when `name` is bound by a pattern in texts[lo:hi]: `let PAT =`, `for PAT in`,
    closure parameters `|PAT|` and match arms `PAT =>`. Destructuring counts
    (`let [[a, b], [cx, cy]] = q;` binds `cx`)."""
    def bound_in(a, b):
        return any(texts[k] == name and texts[k - 1] not in (b".", b"::")
                   and texts[k + 1] not in (b"(", b"{", b"::", b"!") for k in range(a, b))

    def scan(a, stops):
        depth, k = 0, a
        while k < hi:
            t = texts[k]
            if t in (b"(", b"[", b"{"):
                depth += 1
            elif t in (b")", b"]", b"}"):
                if depth == 0:
                    return k
                depth -= 1
            elif depth == 0 and t in stops:
                return k
            k += 1
        return k

    for k in range(lo, hi):
        t = texts[k]
        if t == b"let" and bound_in(k + 1, scan(k + 1, (b"=", b":", b";", b"else"))):
            return True
        if t == b"for" and bound_in(k + 1, scan(k + 1, (b"in",))):
            return True
        if t == b"|" and texts[k - 1] in EXPR_START | {b"move"}:
            end = k + 1
            while end < hi and texts[end] != b"|":
                end += 1
            if bound_in(k + 1, end):
                return True
        if t == b"=>":
            depth, a = 0, k - 1
            while a > lo:
                if texts[a] in (b")", b"]", b"}"):
                    depth += 1
                elif texts[a] in (b"(", b"[", b"{"):
                    if depth == 0:
                        break
                    depth -= 1
                elif depth == 0 and texts[a] == b",":
                    break
                a -= 1
            if bound_in(a + 1, k):
                return True
    return False


def inline_alloc(source):
    """`{ let alloc = PLACE; ... f(x, alloc) ... }` -> `{ ... f(x, PLACE) ... }`."""
    toks = leaves(source)
    texts = [t.text for t in toks]
    edits, problems, busy = [], [], []
    for i in range(1, len(toks) - 4):
        if texts[i] != b"{" or texts[i + 1:i + 4] != [b"let", b"alloc", b"="] or texts[i - 1] not in EXPR_START:
            continue
        semi = i + 4
        while semi < len(toks) and texts[semi] not in (b";", b"{", b"}"):
            semi += 1
        close = matching(texts, i)
        if close is None or semi >= close or texts[semi] != b";" or not place_value(texts, i + 4, semi):
            continue
        if any(a < i < b for a, b in busy):
            continue  # nested inside a block being rewritten in this pass; next pass gets it
        body = range(semi + 1, close)
        root, field_path = texts[i + 4], semi - (i + 4) > 1
        reason = None
        if pattern_binds(texts, semi + 1, close, root):
            reason = f"a pattern in the body binds `{root.decode()}`"
        elif pattern_binds(texts, semi + 1, close, b"alloc"):
            reason = "a pattern in the body binds `alloc`"
        for k in body:
            if reason:
                break
            t, prev, nxt = texts[k], texts[k - 1], texts[k + 1]
            if t == b"$":
                reason = "macro metavariable in body"
            elif t == b"alloc" and (prev in (b"let", b"mut", b"|", b"fn") or (nxt == b":" and prev in (b"(", b"|"))):
                reason = "body rebinds `alloc`"
            elif t == b"alloc" and nxt == b"=" :
                reason = "body assigns `alloc`"
            elif t == root and (prev in (b"let", b"mut", b"|") or nxt == b"=" or (prev == b"&" and nxt == b"mut")):
                reason = f"body rebinds or mutates `{root.decode()}`"
            elif field_path and t in (b"|", b"||", b"move"):
                reason = "closure would capture the field path by reference"
            elif field_path and t == root and prev != b"." and not (
                    nxt == b"." and IDENT.fullmatch(texts[k + 2]) and texts[k + 2] != texts[i + 6]
                    and texts[k + 3] != b"("):
                # Only sibling fields of the root are disjoint for the borrow checker;
                # `self.x.0.f(.., self.x.1)` or `self.consume(self.a)` are not.
                reason = "body uses the place's root other than through a sibling field"
            if reason:
                break
        if not reason and not any(texts[k] == b"alloc" and texts[k - 1] not in (b".", b"::") for k in body):
            # No call takes the allocator yet; `rustc-args` may still add some. Keep the binding.
            reason = "binding not used yet"
        if reason:
            problems.append((toks[i].start_byte, reason))
            continue
        value = source[toks[i + 4].start_byte:toks[semi - 1].end_byte].decode()
        stack = []  # enclosing delimiter for struct-literal shorthand / field names
        site = []
        for k in range(i + 1, close):
            t = texts[k]
            if t in (b"(", b"[", b"{"):
                stack.append(t)
            elif t in (b")", b"]", b"}"):
                stack.pop() if stack else None
            if k <= semi or t != b"alloc":
                continue
            prev, nxt = texts[k - 1], texts[k + 1]
            if prev in (b".", b"::") or nxt in (b"::", b"!"):
                continue  # field access, path segment or macro
            if nxt == b":":
                continue  # field or argument label
            shorthand = stack[-1:] == [b"{"] and prev in (b"{", b",") and nxt in (b"}", b",")
            text = f"alloc: {value}" if shorthand else value
            site.append((toks[k].start_byte, toks[k].end_byte, text))
        cut = toks[i + 1].start_byte
        while source[cut - 1:cut] == b" " and cut - 1 > toks[i].start_byte:
            cut -= 1
        end = toks[semi].end_byte
        while source[end:end + 1] == b" ":
            end += 1
        site.append((cut, end, " " if source[end:end + 1] not in (b"\n", b"\r") else ""))
        edits += site
        busy.append((i, close))
    return apply_edits(source, edits), problems


# ---------------------------------------------------------------- unwrap-blocks

ITEM_WORDS = {b"let", b"fn", b"struct", b"enum", b"union", b"impl", b"trait", b"use", b"mod", b"const",
              b"static", b"type", b"macro_rules", b"extern"}


def macro_regions(texts):
    """Token ranges inside `name!(...)`/`name! {...}` (including `macro_rules!` bodies)."""
    regions = []
    for k in range(1, len(texts) - 2):
        if texts[k] == b"!" and IDENT.fullmatch(texts[k - 1]):
            open_k = k + 1 if texts[k + 1] in (b"(", b"[", b"{") else k + 2  # `macro_rules! name {`
            if open_k < len(texts) and texts[open_k] in (b"(", b"[", b"{"):
                close = matching(texts, open_k)
                if close is not None:
                    regions.append((open_k, close))
    return regions


def line_start(source, at):
    return source.rfind(b"\n", 0, at) + 1


def unwrap_blocks(source):
    """Inline a bare statement block `{ a; b; }` that declares nothing at its own level.

    Equivalent: each statement's temporaries drop at its `;` either way, and without
    `let`/items/labels the braces scope nothing.
    """
    toks = leaves(source)
    texts = [t.text for t in toks]
    macros = macro_regions(texts)
    edits, busy = [], []
    for i in range(1, len(toks) - 1):
        if texts[i] != b"{" or texts[i - 1] not in (b";", b"{", b"}") or toks[i].type != "{":
            continue
        if texts[i - 1] == b"}":
            # A `}` can end an expression (`if x != const { .. } {`, a struct literal in a
            # condition); only a bare block statement before us proves statement position.
            opener = next((k for k in range(i - 2, -1, -1) if texts[k] == b"{" and matching(texts, k) == i - 1), None)
            if opener is None or opener == 0 or texts[opener - 1] not in (b";", b"{"):
                continue
        if any(a < i < b for a, b in macros) or any(a <= i <= b for a, b in busy):
            continue
        close = matching(texts, i)
        if close is None or close == i + 1:
            continue
        nxt = texts[close + 1] if close + 1 < len(toks) else b""
        newline_after = close + 1 >= len(toks) or b"\n" in source[toks[close].end_byte:toks[close + 1].start_byte]
        if nxt not in (b";", b"}") and not newline_after:
            continue  # the block is an operand: `{ .. }.map(..)`, `{ .. } + 1`
        depth, ok = 0, True
        for k in range(i + 1, close):
            t = texts[k]
            if t in (b"(", b"[", b"{"):
                depth += 1
            elif t in (b")", b"]", b"}"):
                depth -= 1
            elif depth == 0 and (t in ITEM_WORDS or (t == b"'" and texts[k + 2:k + 3] == [b":"])
                                 or (t == b"#" and texts[k + 1:k + 2] == [b"!"])):
                ok = False
                break
        if not ok:
            continue
        inner_start, inner_end = toks[i + 1].start_byte, toks[close - 1].end_byte
        if any(t.type in OPAQUE and b"\n" in t.text for t in toks[i + 1:close]):
            continue  # a multi-line literal cannot be re-indented
        double_semi = nxt == b";" and texts[close - 1] == b";"
        stop = toks[close + 1].end_byte if double_semi else toks[close].end_byte
        # `{ v.push(x) }` is a complete statement; unwrapped, `v.push(x)` needs a `;`
        # unless it was the enclosing block's tail value.
        tail_semi = "" if texts[close - 1] in (b";", b"}") or nxt in (b";", b"}") else ";"
        open_line, close_line = line_start(source, toks[i].start_byte), line_start(source, toks[close].start_byte)
        if open_line == close_line:
            edits.append((toks[i].start_byte, inner_start, ""))
            edits.append((inner_end, stop, tail_semi))
        else:
            outer = source[open_line:toks[i].start_byte]
            first_body_line = line_start(source, inner_start)
            body_indent = source[first_body_line:inner_start]
            if outer.strip() or body_indent.strip() or not body_indent.startswith(outer):
                continue  # only the plain layout rustfmt writes
            delta = len(body_indent) - len(outer)
            head_alone = first_body_line > toks[i].start_byte
            tail_alone = not source[close_line:toks[close].start_byte].strip()
            if not (head_alone and tail_alone):
                continue
            edits.append((open_line, first_body_line, ""))  # the `{` line
            pos = first_body_line
            while pos < close_line:
                end = source.find(b"\n", pos, close_line)
                end = close_line if end < 0 else end + 1
                line = source[pos:end]
                if line.strip() and not line.startswith(b" " * delta):
                    break
                if line.strip():
                    edits.append((pos, pos + delta, ""))
                pos = end
            else:
                tail_end = source.find(b"\n", stop)
                if tail_semi:
                    edits.append((inner_end, inner_end, tail_semi))
                edits.append((close_line, len(source) if tail_end < 0 else tail_end + 1, ""))
                busy.append((i, close))
                continue
            edits = [e for e in edits if not (open_line <= e[0] < close_line + 1)]
            continue
        busy.append((i, close))
    return apply_edits(source, edits), []


# ---------------------------------------------------------------- parse-semis

def parse_semis(source):
    """Apply rustc's machine-applicable "expected `;`" fixes from a parse of this file alone.

    `-Zparse-crate-root-only` stops after parsing, so it runs on any file, in or out of a
    buildable crate. Other syntax errors (remaining Blaze syntax) are ignored here.
    """
    run = subprocess.run(["rustc", "+nightly", "--edition", "2024", "-Zparse-crate-root-only",
                          "--error-format=json", "--crate-type", "lib", "-o", "/dev/null", "-"],
                         input=source, capture_output=True)
    edits = set()
    for line in run.stderr.decode(errors="replace").splitlines():
        if not line.startswith("{"):
            continue
        msg = json.loads(line)
        if not msg.get("message", "").startswith("expected `;`"):
            continue
        for child in msg.get("children", []):
            for span in child.get("spans", []):
                if span.get("suggestion_applicability") == "MachineApplicable" and span.get(
                        "suggested_replacement") == ";" and span["byte_start"] == span["byte_end"]:
                    edits.add((span["byte_start"], span["byte_end"], ";"))
    return apply_edits(source, sorted(edits)), []


# ---------------------------------------------------------------- strip-pure

FN_QUALIFIERS = {b"fn", b"comptime", b"unsafe", b"const", b"extern", b"async"}


def strip_pure(source):
    """`pure fn` / `pure fn(..) -> T` -> `fn`: Blaze's no-effects qualifier has no Rust form."""
    toks = leaves(source)
    texts = [t.text for t in toks]
    edits = []
    for k in range(len(toks) - 1):
        if texts[k] == b"pure" and texts[k + 1] in FN_QUALIFIERS and (k == 0 or texts[k - 1] not in (b".", b"::", b"fn", b"let", b"mut")):
            edits.append((toks[k].start_byte, toks[k + 1].start_byte, ""))
    return apply_edits(source, edits), []


# ---------------------------------------------------------------- register-tool

TOOL_FEATURES = ("register_tool", "custom_inner_attributes")


def register_tool(source):
    """Give a crate root `#![register_tool(blaze)]` and the features it needs."""
    toks = leaves(source)
    texts = [t.text for t in toks]
    attrs, k = [], 0
    while texts[k:k + 3] == [b"#", b"!", b"["]:
        close = matching(texts, k + 2)
        if close is None:
            return source, [(toks[k].start_byte, "unbalanced inner attribute")]
        attrs.append((k, close))
        k = close + 1
    registered = any(texts[a + 3:a + 7] == [b"register_tool", b"(", b"blaze", b")"] for a, _ in attrs)
    edits = []
    feature = next(((a, c) for a, c in attrs if texts[a + 3] == b"feature"), None)
    have = {t.decode() for a, c in attrs if texts[a + 3] == b"feature" for t in texts[a + 4:c]}
    missing = [f for f in TOOL_FEATURES if f not in have]
    if feature and missing:
        at = toks[feature[1] - 1].start_byte  # the `)` closing `feature(...)`
        edits.append((at, at, "".join(", " + f for f in missing)))
    lines = ([] if feature or not missing else [f"#![feature({', '.join(missing)})]"])
    lines += [] if registered else ["#![register_tool(blaze)]"]
    if lines and attrs:
        at = toks[attrs[-1][1]].end_byte
        edits.append((at, at, "".join("\n" + l for l in lines)))
    elif lines:
        at = toks[0].start_byte if toks else len(source)
        edits.append((at, at, "".join(l + "\n" for l in lines) + "\n"))
    return apply_edits(source, edits), []


# ---------------------------------------------------------------- rustc-args

PLACEHOLDER = re.compile(r"/\*\s*([^*]*?)\s*\*/")


def minimal_edit(old, new):
    """Shrink a span replacement to the differing middle: (offset, removed_len, inserted)."""
    p = 0
    while p < min(len(old), len(new)) and old[p] == new[p]:
        p += 1
    q = 0
    while q < min(len(old), len(new)) - p and old[-1 - q] == new[-1 - q]:
        q += 1
    return p, len(old) - p - q, new[p:len(new) - q]


BORROW_CODES = {"E0502", "E0503", "E0505", "E0382"}
PLACE = re.compile(r"(?:[A-Za-z_]\w*)(?:\.(?:[A-Za-z_]\w*|\d+))+")


def statement_start(toks, texts, at):
    """Index of the first token of the statement (of the innermost block) holding token `at`.

    Walks back over balanced groups as units, outward through enclosing `(`/`[` (a call or
    index the token sits in), and stops after a `;` or at the `{` opening the block.
    """
    k = at - 1
    while k >= 0:
        t = texts[k]
        if t in (b")", b"]", b"}"):
            opener = {b")": b"(", b"]": b"[", b"}": b"{"}[t]
            depth = 0
            while k >= 0:
                depth += 1 if texts[k] == t else -1 if texts[k] == opener else 0
                if depth == 0:
                    break
                k -= 1
            if k < 0:
                return None
        elif t == b"{":
            return k + 1
        elif t == b";":
            return k + 1
        k -= 1
    return 0


def hoist_edits(path, spans):
    """Bind each conflicting place once, just before the statement that conflicts on it.

    `spans` are (place_start, place_end, anchor_byte): the place to read, and a byte in the
    statement it must be read before (the conflicting call itself, or the closure that
    captured the place). Undoes `inline-alloc`/`with-restore` exactly where rustc proves a
    direct read conflicts with another borrow of the same root.
    """
    source = path.read_bytes()
    toks = leaves(source)
    texts = [t.text for t in toks]
    index = {t.start_byte: k for k, t in enumerate(toks)}
    stmts = {}
    for start, end, anchor in spans:
        if start not in index:
            continue
        k = index[start]
        while (k + 2 < len(toks) and texts[k + 1] == b"." and (IDENT.fullmatch(texts[k + 2]) or texts[k + 2].isdigit())
               and texts[k + 3:k + 4] != [b"("]):
            k += 2
        end = toks[k].end_byte
        place = source[start:end].decode()
        if not PLACE.fullmatch(place):
            continue  # a whole binding (`self`), not a field argument: not ours to hoist
        a = next((j for j, t in enumerate(toks) if t.start_byte >= anchor), None)
        first = statement_start(toks, texts, a) if a is not None else None
        if first is None or texts[first] == b"let" and texts[first + 1:first + 3] in ([b"held_alloc", b"="],):
            continue
        stmts.setdefault(first, {}).setdefault(place, []).append((start, end))
    edits = []
    for first, places in stmts.items():
        lo = first
        while lo > 0 and texts[lo - 1] not in (b"{",):
            lo -= 1
        used = set(texts[lo:])
        line = source.rfind(b"\n", 0, toks[first].start_byte) + 1
        indent = source[line:toks[first].start_byte]
        own_line = not indent.strip()
        for n, (place, sites) in enumerate(sorted(places.items())):
            name = next(c for c in ("held_alloc", f"held_alloc{n}", f"held_alloc_{n}_") if c.encode() not in used)
            used.add(name.encode())
            at = toks[first].start_byte
            text = f"let {name} = {place};" + ("\n" + indent.decode() if own_line else " ")
            edits.append((at, at, text))
            edits += [(a2, b2, name) for a2, b2 in sites]
    return edits


def head_with_scopes(head):
    """[(brace, close, value)] token spans of every place-valued `with alloc = X {` in `head`."""
    toks = leaves(head)
    texts = [t.text for t in toks]
    scopes = []
    for k in range(len(toks) - 3):
        if texts[k] != b"with" or (k and texts[k - 1] in (b".", b"::", b"fn")):
            continue
        paren = texts[k + 1] == b"("
        first = k + 2 if paren else k + 1
        if texts[first:first + 2] != [b"alloc", b"="]:
            continue
        end = matching(texts, k + 1) if paren else None
        brace = end + 1 if end is not None else first + 2
        while end is None and brace < len(toks) and texts[brace] not in (b"{", b";", b","):
            brace += 1
        value_end = end if end is not None else brace
        if brace >= len(toks) or texts[brace] != b"{" or not place_value(texts, first + 2, value_end):
            continue
        close = matching(texts, brace)
        value = head[toks[first + 2].start_byte:toks[value_end - 1].end_byte].decode()
        if close is not None:
            scopes.append((brace, close, value))  # `alloc` itself: a scope meaning "unchanged"
    return toks, scopes


def binds_alloc(texts, a, b):
    """Whether texts[a:b] binds a new `alloc` (let, closure or fn parameter, pattern)."""
    for k in range(max(a, 1), min(b, len(texts) - 1)):
        if texts[k] != b"alloc":
            continue
        prev, nxt = texts[k - 1], texts[k + 1]
        if prev in (b"let", b"mut", b"|", b"ref", b"@") or (nxt == b":" and prev in (b"(", b",", b"|")):
            return True
    return False


def current_binding(texts, k):
    """What a bare `alloc` at token `k` resolves to now: ("let", value tokens) / ("param",) / None.

    Walks back over earlier statements of each enclosing block, then out of the block.
    """
    depth = 0
    j = k - 1
    while j >= 0:
        t = texts[j]
        if t in (b")", b"]", b"}"):
            depth += 1
        elif t in (b"(", b"[", b"{"):
            if depth == 0:
                j -= 1
                continue  # leaving a group outward: everything before it is still in scope
            depth -= 1
        elif depth == 0 and t == b"alloc":
            prev, nxt = texts[j - 1] if j else b"", texts[j + 1] if j + 1 < len(texts) else b""
            if prev in (b"let", b"mut") and nxt == b"=":
                end = j + 2
                while end < len(texts) and texts[end] != b";":
                    end += 1
                return ("let", j)
            if nxt == b":" and prev in (b"(", b","):
                return ("param", j)
            if prev in (b"|",) or (nxt == b":" and prev == b"|"):
                return ("closure", j)
        elif depth == 0 and t == b"fn":
            return None  # reached the enclosing item boundary without a binding
        j -= 1
    return None


def with_restore(source, path):
    """Each bare `alloc` inside a HEAD `with alloc = PLACE { .. }` scope -> `PLACE`, unless it
    already resolves to `let alloc = PLACE;`.

    That is the scope's meaning: the allocator passed to the calls in its body. Repairs bodies
    whose binding was dropped before rustc added their arguments, including uses that silently
    resolve to an outer `alloc` parameter (a different allocator) instead of failing.
    """
    if b"alloc" not in source:
        return source, []
    m = head_map(path)
    if m is None or not m[1]:
        return source, []
    toks = leaves(source)
    texts = [t.text for t in toks]
    edits, stack = [], []
    for k, t in enumerate(texts):
        if t in (b"(", b"[", b"{"):
            stack.append(t)
        elif t in (b")", b"]", b"}"):
            stack.pop() if stack else None
        if t != b"alloc" or k == 0 or k + 1 >= len(texts):
            continue
        prev, nxt = texts[k - 1], texts[k + 1]
        if prev in (b".", b"::", b"let", b"mut", b"|", b"ref", b"@", b"fn") or nxt in (b"::", b"!", b"=") \
                or (nxt == b":" and prev in (b"(", b",", b"|", b"{")):
            continue
        at = toks[k].start_byte
        line_start = source.rfind(b"\n", 0, at) + 1
        if source[line_start:at].lstrip().startswith(b"}"):
            # After a block that closes on this line (`}, alloc)` after a closure): attribute
            # the site to the enclosing code, which continues on the next line.
            nl = source.find(b"\n", at)
            at = len(source) - 1 if nl < 0 else nl + 1
        value = head_with_value(path, at)
        if value is None or value == "alloc":
            continue
        # A current `let alloc` or closure parameter is a deliberate binding (an inner `with`
        # of a non-place value, or a callback's own allocator). Only an `alloc` that reaches a
        # function parameter, or nothing, lost its scope.
        bound = current_binding(texts, k)
        if bound and bound[0] == "closure":
            continue
        # A `let alloc` within the same HEAD scope is deliberate (an inner `with` of a
        # non-place value); one from outside the scope is the stale binding to replace.
        if bound and bound[0] == "let" and head_with_value(path, toks[bound[1]].start_byte) == value:
            continue
        shorthand = stack[-1:] == [b"{"] and prev in (b"{", b",") and nxt in (b"}", b",")
        edits.append((toks[k].start_byte, toks[k].end_byte, f"alloc: {value}" if shorthand else value))
    return apply_edits(source, edits), []


_HEAD_MAPS = {}
# The revision holding the Blaze Rust++ source (`--base`); HEAD until the migration is committed.
BASE = "HEAD"


def line_map(path):
    """Current line -> HEAD line for unchanged lines, from `git diff -U0` (Myers, fast)."""
    run = subprocess.run(["git", "diff", "--no-ext-diff", "-U0", BASE, "--", str(path)],
                         capture_output=True, text=True)
    hunks = [tuple(int(x or 1) for x in m) for m in re.findall(
        r"^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@", run.stdout, re.M)]
    def to_head(line, exact=False):
        """1-based current line -> 1-based HEAD line, or None if the line was changed.

        With `exact`, a changed line inside a hunk that replaced as many lines as it removed
        (an in-place edit) maps to its counterpart in HEAD.
        """
        shift = 0
        for old, old_n, new, new_n in hunks:
            old_n = old_n if old_n is not None else 1
            if line < new:
                break
            if line < new + new_n:
                return old + (line - new) if exact and old_n == new_n else None
            shift = (old + old_n) - (new + new_n)
        return line + shift
    return to_head


def head_map(path):
    """(line mapper, HEAD scopes as (first_line, last_line, value)), once per file."""
    if path not in _HEAD_MAPS:
        run = subprocess.run(["git", "show", f"{BASE}:{path}"], capture_output=True)
        if run.returncode:
            _HEAD_MAPS[path] = None
            return None
        head = run.stdout
        htoks, scopes = head_with_scopes(head)
        line = lambda k: head.count(b"\n", 0, htoks[k].start_byte) + 1
        spans = [(line(a), line(b), v) for a, b, v in scopes]
        _HEAD_MAPS[path] = (line_map(path), spans)
    return _HEAD_MAPS[path]


def head_with_value(path, byte):
    """The `X` of the innermost HEAD `with alloc = X {` around `byte` (a place value), or None.

    The line holding `byte` was edited (an `alloc` was added), so it is anchored on the
    nearest unchanged line above it; a scope must span that line and still be open.
    """
    m = head_map(path)
    if m is None:
        return None
    to_head, spans = m
    source = path.read_bytes()
    line = source.count(b"\n", 0, byte) + 1
    total = source.count(b"\n") + 2
    exact = to_head(line, exact=True)
    if exact is not None and to_head(line) is None:
        # An in-place edit: the scopes on or around that very HEAD line decide.
        here = sorted((last - first, first, last, v) for first, last, v in spans if first <= exact <= last)
        if here:
            _, first, last, value = here[0]
            if any(not (f <= first and last <= l) and v != value for _, f, l, v in here[1:]):
                return None
            if sum(1 for _, f, l, v in here if (f, l) == (first, last) and v != value):
                return None
            return value
    # The site lies strictly between the nearest unchanged lines around it; its own `with`
    # header may be among the changed lines, so a scope only has to overlap that gap.
    before = next((h for l in range(line, 0, -1) if (h := to_head(l)) is not None), 0)
    after = next((h for l in range(line, total) if (h := to_head(l)) is not None), 1 << 30)
    found = [(last - first, first, last, v) for first, last, v in spans if first < after and last > before]
    if not found:
        return None
    found.sort()
    _, first, last, value = found[0]
    # The innermost must sit inside every other candidate; otherwise siblings are ambiguous.
    if any(not (f <= first and last <= l) and v != value for _, f, l, v in found[1:]):
        return None
    return value


def feature_removal(source, start, end):
    """Edit deleting the feature name at start..end from its `#![feature(..)]` list."""
    open_at = source.rfind(b"#![feature(", 0, start)
    close_at = source.find(b")]", end)
    if open_at < 0 or close_at < 0:
        return None
    inner = source[open_at + len(b"#![feature("):close_at]
    names = [n.strip() for n in inner.split(b",") if n.strip()]
    if names == [source[start:end]]:
        line_end = source.find(b"\n", close_at)
        return (open_at, line_end + 1 if line_end >= 0 else close_at + 2, "")
    after = re.match(rb"\s*,\s*", source[end:close_at])
    if after:
        return (start, end + after.end(), "")
    before = re.search(rb",\s*$", source[:start])
    return (before.start(), end, "") if before else None


# Lints whose fix reads the same under every cfg (a rename, a redundant token): no consensus.
CFG_FREE = {
    "deprecated", "elided_lifetimes_in_paths", "unused_parens", "unused_braces",
    "explicit_outlives_requirements", "dropping_copy_types",
}

# Lints whose MachineApplicable suggestion is taken as is.
MACHINE_LINTS = {
    "unused_braces", "unused_parens", "unused_imports", "unused_mut", "unreachable_pub",
    "elided_lifetimes_in_paths", "explicit_outlives_requirements", "deprecated",
}


def import_unused_everywhere(msg):
    """An unused import is removed only when no imported name occurs elsewhere in its file.

    rustc sees one cfg; a name used under another (`cfg(blaze)`, another target) is kept.
    """
    names = re.findall(r"`(?:[\w:]+::)?(\w+)`", msg.get("message", ""))
    files = {s["file_name"] for s in msg.get("spans", [])}
    if not names or len(files) != 1:
        return False
    text = Path(next(iter(files))).read_text()
    return all(len(re.findall(rf"\b{re.escape(n)}\b", text)) == 1 for n in names)


def primary_key(code, msg):
    span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
    return span and (code, os.path.normpath(span["file_name"]), span["byte_start"], span["byte_end"])


def dep_files(artifact):
    """Absolute source paths one compiled unit read, from rustc's dep-info beside its output."""
    for out in artifact.get("filenames") or []:
        stem = os.path.basename(out).split(".")[0].removeprefix("lib")
        info = os.path.join(os.path.dirname(out), stem + ".d")
        if os.path.exists(info):
            text = Path(info).read_text().replace("\\ ", "\0")
            return {os.path.abspath(dep.replace("\0", " ")) for line in text.splitlines()
                    if ": " in line for dep in line.split(": ", 1)[1].split()}
    return None


def lint_consensus(records):
    """Lint sites every unit that compiled their file reports (lib and lib-test, ...).

    One `cfg` sees an import, feature or binding unused that another (`cfg(test)`) uses, so
    a lint fix is taken only when each unit whose dep-info lists the file agrees, and no
    unit of that target failed (a failed build reports no lints).
    """
    units, failed, reports = {}, set(), {}
    for record in records:
        target = record.get("target") or {}
        unit = (record.get("package_id"), target.get("name"), tuple(target.get("kind") or ()))
        if record.get("reason") == "compiler-artifact":
            units.setdefault(unit, []).append(dep_files(record))
        elif record.get("reason") == "compiler-message":
            msg = record["message"]
            code = (msg.get("code") or {}).get("code")
            if msg["level"] == "error":
                failed.add(unit)
            elif code and not code.startswith("E") and (key := primary_key(code, msg)):
                reports.setdefault(key, {}).setdefault(unit, 0)
                reports[key][unit] += 1
    agreed = set()
    for key, by_unit in reports.items():
        path = os.path.abspath(key[1])
        ok = True
        for unit, n in by_unit.items():
            read = [files for files in units.get(unit, []) if files is None or path in files]
            if unit in failed or not read or n < len(read):
                ok = False
        if ok:
            agreed.add(key)
    return agreed


def rustc_edits(diagnostics):
    """{path: [(start, end, text)]} from cargo `--message-format=json` diagnostics.

    Errors: missing arguments whose placeholders are all `Alloc` types (filled with
    `alloc`), removal of a surplus `alloc`, unbound `alloc` and borrow-conflict hoists.
    Lints: only sites every compiled variant of the crate reports (`lint_consensus`).
    """
    edits, seen, conflicts = {}, set(), {}
    records = [json.loads(line) for line in diagnostics.read_text().splitlines() if line.startswith("{")]
    agreed = lint_consensus(records)
    for record in records:
        msg = record.get("message") or {}
        code = (msg.get("code") or {}).get("code")
        if code and not code.startswith("E") and code not in CFG_FREE and primary_key(code, msg) not in agreed:
            continue
        if code == "dropping_copy_types":
            # `drop(E)` of a `Copy` value does nothing; `let _ = E;` says the same plainly.
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or span.get("expansion"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            start, end = span["byte_start"], span["byte_end"]
            call = re.fullmatch(rb"(?:core::mem::|std::mem::|mem::)?drop\((.*)\)", source[start:end], re.S)
            if not call:
                continue
            inner = call[1].decode()
            if source[end:end + 1] == b";":
                edit = (start, end, f"let _ = {inner}")
            elif re.search(rb"(?:\|[^|]*\||=>)\s*$", source[:start]):
                edit = (start, end, f"{{ let _ = {inner}; }}")
            else:
                continue
            if (path, start) not in seen:
                seen.add((path, start))
                edits.setdefault(path, []).append(edit)
            continue
        # E0423 when a crate named `alloc` is also visible; E0434 inside a nested fn item.
        unbound = (code in ("E0425", "E0423") and msg.get("message") == "cannot find value `alloc` in this scope") or (
            code == "E0434" and any(s.get("is_primary") and Path(os.path.normpath(s["file_name"])).read_bytes()[
                s["byte_start"]:s["byte_end"]] == b"alloc" for s in msg.get("spans", [])))
        shadowed = code == "E0308" and any(
            s.get("is_primary") and re.match(r"expected `(?:[\w:]+::)?Alloc<", s.get("label") or "")
            and Path(os.path.normpath(s["file_name"])).read_bytes()[s["byte_start"]:s["byte_end"]] == b"alloc"
            for s in msg.get("spans", []))
        if unbound or shadowed:
            span = next(s for s in msg["spans"] if s.get("is_primary"))
            path = Path(os.path.normpath(span["file_name"]))
            value = head_with_value(path, span["byte_start"])
            value = None if value == "alloc" else value
            key = (path, span["byte_start"], span["byte_end"], value)
            if value and key not in seen:
                seen.add(key)
                edits.setdefault(path, []).append(key[1:])
            continue
        if code == "unused_variables":
            # A leftover `let alloc = PLACE;` (or a getter: `x.handle()`) from a `with` scope
            # whose calls now name the place directly: evaluating it has no effect, so drop it.
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or span.get("expansion"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            start, end = span["byte_start"], span["byte_end"]
            tail = re.match(rb"\s*=\s*\*?[A-Za-z_]\w*(?:\.\w+(?:\(\))?)*\s*;[ \t]*", source[end:])
            if source[start:end] in (b"alloc", b"held_alloc") and source[start - 4:start] == b"let " and tail:
                if (path, start - 4) not in seen:
                    seen.add((path, start - 4))
                    edits.setdefault(path, []).append((start - 4, end + tail.end(), ""))
                continue
            # Anything else (a parameter the signature keeps): rustc's `_name`.
        if code in ("stable_features", "unused_features", "duplicate_features"):
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or span.get("expansion"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            start, end = span["byte_start"], span["byte_end"]
            succeeded = re.search(r"succeeded by the feature `(\w+)`", msg["message"])
            enabled = b",".join(re.findall(rb"#!\[feature\(([^)]*)\)", path.read_bytes()))
            if succeeded and succeeded[1].encode() not in {n.strip() for n in enabled.split(b",")}:
                edit = (start, end, succeeded[1])
            elif succeeded or code != "stable_features" or "no longer requires an attribute" in msg["message"]:
                edit = feature_removal(path.read_bytes(), start, end)
            else:
                continue
            if edit and (path, edit[0]) not in seen:
                seen.add((path, edit[0]))
                edits.setdefault(path, []).append(edit)
            continue
        if code in MACHINE_LINTS or code == "unused_variables":
            # rustc's own machine-applicable fix, never inside a macro expansion (one edit
            # there changes every expansion, including ones the lint did not see).
            if any(s.get("expansion") for s in msg.get("spans", [])):
                continue
            if code == "unused_imports" and not import_unused_everywhere(msg):
                continue
            for child in msg.get("children", []):
                for span in child.get("spans", []):
                    if span.get("suggestion_applicability") == "MachineApplicable" and not span.get("expansion"):
                        key = (Path(os.path.normpath(span["file_name"])), span["byte_start"], span["byte_end"],
                               span["suggested_replacement"])
                        if key not in seen:
                            seen.add(key)
                            edits.setdefault(key[0], []).append(key[1:])
            continue
        if code in ("E0609", "E0599") and re.search(r"on type `&?(?:[\w:]+::)?(?:Guarded)<|for struct `(?:[\w:]+::)?(?:Guarded)<", msg.get("message", "")):
            # `blaze_scope::Guarded` derefs to its private pair; outside its crate the value
            # is reached through `AsRef`: `x.field` -> `x.as_ref().field`.
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or span.get("expansion"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            dot = source.rfind(b".", 0, span["byte_start"])
            if dot >= 0 and not source[dot + 1:span["byte_start"]].strip() and (path, dot) not in seen:
                seen.add((path, dot))
                edits.setdefault(path, []).append((dot, dot, ".as_ref()"))
            continue
        if code in BORROW_CODES:
            spans = msg.get("spans", [])
            # A place captured by a closure: read it before the statement making the closure.
            closure = next((sp for sp in spans if re.search(r"borrow occurs here", sp.get("label") or "")
                            and Path(os.path.normpath(sp["file_name"])).read_bytes()[sp["byte_start"]:sp["byte_start"] + 1] in (b"|", b"m")), None)
            for span in spans:
                label = span.get("label") or ""
                path = Path(os.path.normpath(span["file_name"]))
                captured = re.match(r"first borrow occurs due to use of `([^`]+)` in closure", label)
                if captured and closure:
                    conflicts.setdefault(path, set()).add((span["byte_start"], span["byte_end"], closure["byte_start"]))
                    continue
                if not re.search(r"immutable borrow occurs here|borrowed here after move|use of borrowed|"
                                 r"value used here|value borrowed here", label):
                    continue
                text = path.read_bytes()[span["byte_start"]:span["byte_end"]].decode()
                if PLACE.fullmatch(text) or IDENT.fullmatch(text.encode()):
                    conflicts.setdefault(path, set()).add((span["byte_start"], span["byte_end"], span["byte_start"]))
            continue
        if code not in ("E0061", "E0057"):
            continue
        for child in msg.get("children", []):
            for span in child.get("spans", []):
                new = span.get("suggested_replacement")
                if new is None:
                    continue
                path = Path(os.path.normpath(span["file_name"]))
                source = path.read_bytes()
                start, end = span["byte_start"], span["byte_end"]
                old = source[start:end].decode()
                # `/* .. */` already in the call (a string literal's text) is not a hole.
                present = PLACEHOLDER.findall(old)
                holes = PLACEHOLDER.findall(new)
                for text in present:
                    if text in holes:
                        holes.remove(text)
                if holes:
                    if not all(re.fullmatch(r"(?:[\w:]+::)?Alloc(?:<'\w+>)?", h) for h in holes):
                        continue
                    flat_old = re.sub(r"\s+", "", old)
                    head = flat_old[:-1].rstrip(",")
                    tail = ",".join("/*" + h.replace(" ", "") + "*/" for h in holes) + ")"
                    takes = re.match(r"this (?:function|method) takes (\d+) arguments? but (\d+)", msg["message"])
                    last = takes and len(holes) == 1 and int(takes[1]) == int(takes[2]) + 1 and any(
                        re.fullmatch(rf"argument #{takes[1]} of type `(?:[\w:]+::)?Alloc(?:<'\w+>)?` is missing",
                                     s.get("label") or "") for s in msg.get("spans", []))
                    if old.startswith("(") and old.endswith(")") and (last or (
                            re.sub(r"\s+", "", new).replace(",)", ")") == head + ("," if head != "(" else "") + tail)):
                        # Every missing argument is trailing: insert in the original layout
                        # instead of taking rustc's reflowed line.
                        toks = leaves(source)
                        open_i = next(i for i, t in enumerate(toks) if t.start_byte == start)
                        close_i = matching([t.text for t in toks], open_i)
                        key = (path,) + insert_params(source, toks, open_i, close_i, ["alloc"] * len(holes))
                        if key not in seen:
                            seen.add(key)
                            edits.setdefault(path, []).append(key[1:])
                        continue
                    if present:
                        continue
                    new = PLACEHOLDER.sub("alloc", new)
                offset, removed, inserted = minimal_edit(old, new)
                removed_text = old[offset:offset + removed]
                if holes and removed:
                    continue
                if not holes and (inserted or removed_text.strip(" ,\n") != "alloc"):
                    continue
                key = (path, start + offset, start + offset + removed, inserted)
                if key not in seen:
                    seen.add(key)
                    edits.setdefault(path, []).append(key[1:])
    for path, spans in conflicts.items():
        edits.setdefault(path, []).extend(hoist_edits(path, sorted(spans)))
    return edits


# ---------------------------------------------------------------- driver

def apply_edits(source, edits):
    parts, cursor = [], 0
    for start, end, text in sorted(edits, key=lambda e: (e[0], e[1])):
        if start < cursor:
            raise ValueError(f"overlapping edits at byte {start}")
        parts += [source[cursor:start], text.encode()]
        cursor = end
    parts.append(source[cursor:])
    return b"".join(parts)


# ---------------------------------------------------------------- retired-calls / fold-false

# Policy predicates of the retired blaze editions: each answered `false` for every Rust edition.
RETIRED_FALSE = {
    "is_blaze", "is_blaze_safe_by_default", "forbids_unsafe_by_default", "denies_prod_panics",
    "denies_finite_enum_wildcards", "requires_deterministic_collections", "enforces_bounded_wire_alloc",
    "denies_macros", "enables_comptime_type_fns", "forces_cap_prelude", "forces_auto_drop_with",
    "forces_native_entry_and_test", "forces_comptime_type_position", "forces_safe_defaults",
    "forces_explicit_effects", "forces_single_canonical_syntax", "forces_checked_arith",
    "forces_named_ambiguous_args", "denies_glob_imports", "forces_witness_diagnostics",
    "allows_dir_modules", "allows_pub_signature_inference", "unifies_const_comptime_params",
    "allows_pattern_widening", "allows_explicit_variance", "allows_is_pattern_expr",
    "allows_fn_param_defaults", "allows_scoped_unsafe_hazards", "unifies_callable_effects",
    "closed_effects_by_default", "forbids_scripts_and_proc_macros", "default_arbitrary_ints",
    "is_bl_file",
}
# Calls whose retired answer is a value other than `false`.
RETIRED_VALUE = {"std_crate": '"std"', "default_lang_features": "&[]"}


def node_at(root, start, end):
    """The smallest named node covering bytes start..end."""
    return root.named_descendant_for_byte_range(start, max(start, end - 1))


def enclosing_call(node, name):
    """The call `recv.name(..)`, `path::name(..)` or `name(..)` whose callee ends in `name`."""
    while node is not None:
        if node.type == "call_expression":
            callee = node.child_by_field_name("function")
            tail = callee
            if callee.type == "field_expression":
                tail = callee.child_by_field_name("field")
            elif callee.type == "scoped_identifier":
                tail = callee.child_by_field_name("name")
            if tail is not None and tail.text.decode() == name:
                return node
        node = node.parent
    return None


def retired_edits(diagnostics):
    """{path: [(start, end, text)]}: calls of the retired editions' API rustc no longer finds,
    replaced by the answer every Rust edition gave."""
    out = {}
    for line in diagnostics.read_text().splitlines():
        if not line.startswith("{"):
            continue
        j = json.loads(line)
        msg = j.get("message", j)
        if msg.get("level") != "error":
            continue
        code = (msg.get("code") or {}).get("code")
        if code not in ("E0599", "E0425", "E0433", "E0609", "E0560"):
            continue
        for span in msg["spans"]:
            if not span["is_primary"]:
                continue
            path = Path(span["file_name"])
            if not path.is_absolute():
                path = (Path.cwd() / path).resolve()
            source = path.read_bytes()
            name = source[span["byte_start"]:span["byte_end"]].decode(errors="replace")
            name = name.rsplit("::", 1)[-1]
            root = PARSER.parse(source).root_node
            if code == "E0560" and name in ("blaze", "blaze_edition", "entry"):
                # Removed policy fields: only the Rust-case values are mechanically removable.
                # A populated edition or an implicit entry needs a caller-specific decision.
                node = node_at(root, span["byte_start"], span["byte_end"])
                while node is not None and node.type != "field_initializer":
                    node = node.parent
                value = node.child_by_field_name("value") if node is not None else None
                if value is None or value.text != (b"false" if name == "entry" else b"None"):
                    continue
                start, end = node.start_byte, node.end_byte
                after = source[end:end + 2]
                if after.startswith(b","):
                    end += 2 if after == b", " else 1
                else:
                    while start > 0 and source[start - 1:start] in (b" ", b","):
                        start -= 1
                out.setdefault(path, set()).add((start, end, ""))
                continue
            if name in ("LATEST", "NEXT"):
                # `BlazeEdition::LATEST.pred()`: no edition remains to ask.
                node = node_at(root, span["byte_start"], span["byte_end"])
                while node is not None and node.type != "field_expression":
                    node = node.parent
                field = node.child_by_field_name("field") if node is not None else None
                call = node.parent if node is not None else None
                if field is not None and call is not None and call.type == "call_expression" \
                        and field.text.decode() in RETIRED_FALSE:
                    out.setdefault(path, set()).add((call.start_byte, call.end_byte, "false"))
                continue
            if name == "default_extensions_for_path":
                call = enclosing_call(node_at(root, span["byte_start"], span["byte_end"]), name)
                args = call.child_by_field_name("arguments").named_children if call is not None else []
                if len(args) == 2:
                    out.setdefault(path, set()).add((call.start_byte, call.end_byte, args[1].text.decode()))
                continue
            if code == "E0599" and name == "default_extensions":
                call = enclosing_call(node_at(root, span["byte_start"], span["byte_end"]), name)
                if call is not None:
                    out.setdefault(path, set()).add((call.start_byte, call.end_byte, "edition::Extensions::NONE"))
                continue
            if code == "E0609" and name == "blaze":
                node = node_at(root, span["byte_start"], span["byte_end"])
                while node is not None and node.type != "field_expression":
                    node = node.parent
                if node is not None and node.parent is not None and node.parent.type in (
                        "assignment_expression", "arguments", "field_initializer", "let_declaration"):
                    out.setdefault(path, set()).add((node.start_byte, node.end_byte, "None"))
                    continue
                if node is not None and node.parent is not None and node.parent.type == "match_expression":
                    # `match x.blaze { Some(..) => a, None => b }` -> `b`.
                    body = node.parent.child_by_field_name("body")
                    for arm in body.named_children if body is not None else []:
                        pattern = arm.child_by_field_name("pattern")
                        value = arm.child_by_field_name("value")
                        if arm.type == "match_arm" and pattern is not None and pattern.text == b"None" and value is not None:
                            text = value.text.decode()
                            out.setdefault(path, set()).add((node.parent.start_byte, node.parent.end_byte, text))
                            break
                    continue
                # `x.blaze.is_some()` / `.is_none()`: no package is of a blaze edition now.
                node = node_at(root, span["byte_start"], span["byte_end"])
                while node is not None and node.type != "field_expression":
                    node = node.parent
                call = node.parent.parent if node is not None and node.parent is not None else None
                field = node.parent.child_by_field_name("field") if node is not None and node.parent is not None and node.parent.type == "field_expression" else None
                if call is not None and call.type == "call_expression" and field is not None and field.text in (b"is_some", b"is_none"):
                    out.setdefault(path, set()).add((call.start_byte, call.end_byte, "false" if field.text == b"is_some" else "true"))
                continue
            if name not in RETIRED_FALSE and name not in RETIRED_VALUE:
                continue
            call = enclosing_call(node_at(root, span["byte_start"], span["byte_end"]), name)
            if call is None:
                continue
            text = RETIRED_VALUE.get(name, "false")
            out.setdefault(path, set()).add((call.start_byte, call.end_byte, text))
    return out


def _bool(node):
    """`True`/`False` for a literal (possibly parenthesized or negated) boolean, else None."""
    if node is None:
        return None
    if node.type == "boolean_literal":
        return node.text == b"true"
    if node.type == "parenthesized_expression" and node.named_child_count == 1:
        return _bool(node.named_children[0])
    if node.type == "unary_expression" and node.children[0].type == "!" and node.named_child_count == 1:
        inner = _bool(node.named_children[0])
        return None if inner is None else not inner
    return None


def _fold_edit(node, source):
    """One folding edit at `node`, or None."""
    t = node.type
    if t in ("parenthesized_expression", "unary_expression") and node.parent is not None \
            and _bool(node) is not None and node.parent.type not in ("parenthesized_expression", "unary_expression"):
        if node.text not in (b"true", b"false"):
            return (node.start_byte, node.end_byte, "true" if _bool(node) else "false")
    if t == "binary_expression":
        op = node.child_by_field_name("operator").type
        left, right = node.child_by_field_name("left"), node.child_by_field_name("right")
        lb, rb = _bool(left), _bool(right)
        text = lambda n: source[n.start_byte:n.end_byte].decode()
        if op == "&&":
            if lb is False or rb is False:
                return (node.start_byte, node.end_byte, "false")
            if lb is True:
                return (node.start_byte, node.end_byte, text(right))
            if rb is True:
                return (node.start_byte, node.end_byte, text(left))
        if op == "||":
            if lb is True or rb is True:
                return (node.start_byte, node.end_byte, "true")
            if lb is False:
                return (node.start_byte, node.end_byte, text(right))
            if rb is False:
                return (node.start_byte, node.end_byte, text(left))
    if t == "if_expression":
        cond = node.child_by_field_name("condition")
        value = _bool(cond)
        if value is None:
            return None
        consequence = node.child_by_field_name("consequence")
        alternative = node.child_by_field_name("alternative")
        if value:
            return (node.start_byte, node.end_byte, source[consequence.start_byte:consequence.end_byte].decode())
        if alternative is not None:
            branch = alternative.named_children[-1]
            return (node.start_byte, node.end_byte, source[branch.start_byte:branch.end_byte].decode())
        parent = node.parent
        if parent is not None and parent.type == "expression_statement":
            start, end = parent.start_byte, parent.end_byte
            while start > 0 and source[start - 1:start] in (b" ", b"\t"):
                start -= 1
            if source[end:end + 1] == b"\n" and (start == 0 or source[start - 1:start] == b"\n"):
                end += 1
            return (start, end, "")
        if parent is not None and parent.type == "block":
            return (node.start_byte, node.end_byte, "{}")
    return None


def fold_false(source):
    """Fold literal booleans: `false && x`, `x || false`, `!true`, and `if false { .. }` (gone,
    or its `else`); `if true { a } else { b }` -> `{ a }`. To a fixpoint."""
    for _ in range(50):
        root = PARSER.parse(source).root_node
        edits, taken = [], []
        for node in walk(root, opaque=()):
            edit = _fold_edit(node, source)
            if edit is None or any(a < edit[1] and edit[0] < b for a, b in taken):
                continue
            edits.append(edit)
            taken.append((edit[0], edit[1]))
        if not edits:
            break
        source = apply_edits(source, edits)
    return source, []


RETIRED_RE = re.compile(rb'BlazeEdition|BLAZE_DEFAULT|\.blaze_edition\b|\bblaze: Some\(|\.blaze\.(?:is_some|is_none|unwrap|expect|map)|\bis_bl_file\b|\.bl"|std_crate\(\)|default_extensions_for_path|KnownBlazeEditions|UnknownBlazeEdition|NoEdition::UnknownBlaze')


def drop_edition_tests(source):
    """Delete `#[test]` fns (with their attributes and doc comments) whose text uses the retired
    blaze editions: they test a language blaze no longer has."""
    root = PARSER.parse(source).root_node
    edits = []
    for node in walk(root, opaque=OPAQUE | {"function_item"}):
        if node.type != "function_item" or not RETIRED_RE.search(node.text):
            continue
        start, k, is_test = node.start_byte, node.prev_named_sibling, False
        while k is not None and k.type in ("attribute_item", "line_comment", "block_comment"):
            if k.type == "attribute_item" and re.match(rb"#\[(?:\w+::)*test\b", k.text):
                is_test = True
            if k.type != "attribute_item" and not k.text.startswith(b"///"):
                break
            start, k = k.start_byte, k.prev_named_sibling
        if not is_test:
            continue
        while start > 0 and source[start - 1:start] in (b" ", b"\t"):
            start -= 1
        end = node.end_byte
        if source[end:end + 1] == b"\n":
            end += 1
        if source[end:end + 1] == b"\n" and start > 0 and source[start - 2:start] == b"\n\n":
            end += 1
        edits.append((start, end, ""))
    return apply_edits(source, edits), []


def retire_edition_strings(source):
    """`blaze-2026.11` / `blaze-2027` inside string literals (fixture manifests, generated
    crates) -> `2024`: the retired editions' code is Rust 2024. Comments are left alone."""
    root = PARSER.parse(source).root_node
    edits = []
    for node in walk(root, opaque=COMMENTS):
        if node.type not in ("string_literal", "raw_string_literal") or b"blaze-20" not in node.text:
            continue
        new = re.sub(rb"blaze-20(?:26\.11|27)\b", b"2024", node.text)
        if new != node.text:
            edits.append((node.start_byte, node.end_byte, new.decode()))
    return apply_edits(source, edits), []



# ---------------------------------------------------------------- own-diags

# Phase 5: `cap::Vec`/`cap::String` are std's. Associated functions std lacks, rewritten to
# std's equivalents: name -> (fallible, template over the arguments but the trailing allocator).
OWN_ASSOC = {
    "from_elem": (False, "{ty}::from_iter(core::iter::repeat_n({0}, {1}))"),
    "try_from_elem": (True, "{ty}::from_iter(core::iter::repeat_n({0}, {1}))"),
    "from_slice": (False, "<[_]>::to_vec({0})"),
    "try_from_slice": (True, "<[_]>::to_vec({0})"),
    "from_str": (False, "core::convert::identity::<&str>({0}).into()"),
    "try_from_str": (True, "str::to_owned({0})"),
}


def span_fresh(span):
    """Whether the file still holds, at `span`'s first line, the line rustc saw: a diagnostic
    read twice, or after an earlier edit moved the bytes, is skipped instead of misapplied."""
    lines = span.get("text") or []
    if not lines:
        return False
    path = Path(os.path.normpath(span["file_name"]))
    try:
        source = path.read_bytes()
    except OSError:
        return False
    start = span["byte_start"]
    if start > len(source):
        return False
    head = source.rfind(b"\n", 0, start) + 1
    tail = source.find(b"\n", start)
    tail = len(source) if tail < 0 else tail
    if source[head:tail].decode(errors="replace") != lines[0]["text"]:
        return False
    # Same line text is not enough: an earlier edit on that line, or a shift that stays
    # within it, moves the offset. The highlight must start at the same column.
    column = lines[0].get("highlight_start")
    return column is None or len(lines[0]["text"][:column - 1].encode()) == start - head


def innermost_call(source, start, end, args=False):
    """The innermost call whose function (or, with `args`, argument list) covers start..end."""
    best = None
    for node in walk(PARSER.parse(source).root_node):
        if node.type != "call_expression":
            continue
        part = node.child_by_field_name("arguments" if args else "function")
        if part is not None and part.start_byte <= start and end <= part.end_byte:
            if best is None or node.start_byte >= best.start_byte:
                best = node
    return best


def from_str_call(msg):
    """Whether an E0061's primary span names a `::from_str` callee (std's is `FromStr`'s)."""
    span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
    if span is None:
        return False
    source = Path(os.path.normpath(span["file_name"])).read_bytes()
    return source[max(0, span["byte_end"] - 10):span["byte_end"]].endswith(b"from_str") or b"::from_str(" in source[span["byte_start"]:span["byte_end"]]


def own_failure(path):
    """`AllocFailure` as `path` names it: blaze-own's own sources say `crate::`."""
    return "crate::AllocFailure" if str(path).startswith("crates/blaze-own/src") else "blaze_own::AllocFailure"


ALLOC_TYPE = re.compile(r"\b(?:Alloc|SharedAlloc|Bump|Arena|Global|Erased|Scratch|Frame|Heap|Stretch|Region|Branded\w+|TestHeap|\w*Allocator)\b")
ALLOC_WORD = re.compile(r"(?i)alloc|arena|bump|heap|scratch|frame|handle|stretch|region|global|shared|storage|owner|^a$|^cx$")
PLACE_CHAIN = re.compile(r"[&*]*\s*(?:[A-Za-z_]\w*(?:\(\))?(?:::|\.))*[A-Za-z_]\w*(?:\(\))?")


def surplus_allocator(msg, removed):
    """Whether rustc's 'remove the extra argument' removes an allocator, never a value: the
    argument rustc calls unexpected is typed as an allocator handle, or (untyped, when it did
    not typecheck) is a place or empty-call chain naming one. rustc picks the argument whose
    type is wrong, which mid-migration can be the value rather than the allocator."""
    typed = [m[1] for s in msg.get("spans", []) for m in [re.match(r"unexpected argument(?: #\d+)?(?: of type `(.*)`)?$", s.get("label") or "")] if m]
    text = removed.strip().strip(",").strip()
    if any(t and not ALLOC_TYPE.search(t) for t in typed):
        return False
    if typed and all(typed):
        return True
    return bool(PLACE_CHAIN.fullmatch(text)) and bool(ALLOC_WORD.search(text.split("::")[-1] if "::" in text and "." not in text else text))


def surplus_by_name(msg):
    """(path, edit) removing the one allocator-named argument of a call with one argument too
    many, when rustc's own pick is not an allocator: next to a closure or a plant, rustc may
    call the closure surplus once the allocator parameter is gone. None unless exactly one
    argument is a place or empty-call chain naming an allocator."""
    counts = re.match(r"this (?:method|function|enum variant|struct) takes (\d+) arguments? but (\d+) arguments? (?:was|were) supplied", msg.get("message", ""))
    span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
    if counts is None or int(counts[2]) != int(counts[1]) + 1 or span is None or span.get("expansion"):
        return None
    path = Path(os.path.normpath(span["file_name"]))
    source = path.read_bytes()
    call = innermost_call(source, span["byte_start"], span["byte_end"])
    if call is None:
        return None
    args = [a for a in call.child_by_field_name("arguments").named_children if a.type not in ("line_comment", "block_comment", "attribute_item")]
    if len(args) != int(counts[2]):
        return None
    hits = [i for i, a in enumerate(args) if surplus_allocator({}, source[a.start_byte:a.end_byte].decode(errors="replace"))]
    if len(hits) != 1:
        return None
    i = hits[0]
    if i + 1 < len(args):
        return path, (args[i].start_byte, args[i + 1].start_byte, "")
    if i > 0:
        return path, (args[i - 1].end_byte, args[i].end_byte, "")
    return path, (args[i].start_byte, args[i].end_byte, "")


COMPAT_IMPORT = re.compile(r"\b(?:VecCompat|StringCompat|VecInCompat|VecBytesCompat|BoxCompat|BoxSliceCompat|TryAlloc|CloneIn|VecIntoGlobal|DequeCompat|DequeInCompat|BTreeMapCompat|BTreeSetCompat|VacantEntryCompat|SharedSliceIn|SharedStrIn);")


def own_edits(diagnostics):
    """{path: [(start, end, text)]}: rustc's own fixes for the `cap` → std switch.

    E0061 "remove the extra argument" (a surplus allocator), E0599 "perhaps you want to import
    it" (a compat trait; one import per file), and E0599 on a std `Vec`/`String` associated
    function `cap` had (`OWN_ASSOC`), the call rewritten.
    """
    edits, seen, imports = {}, set(), set()

    def add(path, edit):
        if (path, edit) not in seen:
            seen.add((path, edit))
            edits.setdefault(path, []).append(edit)

    for line in diagnostics.read_text().splitlines():
        if not line.startswith("{"):
            continue
        record = json.loads(line)
        msg = record.get("message") or record
        if not isinstance(msg, dict) or msg.get("level") != "error":
            continue
        code = (msg.get("code") or {}).get("code")
        primary = [sp for sp in msg.get("spans", []) if sp.get("is_primary")]
        if not primary or not all(span_fresh(sp) for sp in primary):
            continue
        if code == "E0277" and "ActionSink" in msg.get("message", ""):
            for span in primary:
                path = Path(os.path.normpath(span["file_name"]))
                source = path.read_bytes()
                if re.fullmatch(rb"&mut \*[A-Za-z_][A-Za-z_0-9]*", source[span["byte_start"]:span["byte_end"]]):
                    add(path, (span["byte_start"] + 5, span["byte_start"] + 6, ""))
            continue
        if code == "E0061" and from_str_call(msg):
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or span.get("expansion"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            call = innermost_call(source, span["byte_start"], span["byte_end"])
            fn = call and call.child_by_field_name("function")
            if fn is not None and fn.text.endswith(b"::from_str"):
                args = call.child_by_field_name("arguments")
                parts = split_top(source, [t for t in leaves(source) if args.start_byte < t.start_byte and t.end_byte < args.end_byte])
                if len(parts) == 2:
                    head = source[fn.start_byte:fn.end_byte - len(b"from_str")].decode()
                    first = source[parts[0][0]:parts[0][1]].decode()
                    add(path, (call.start_byte, call.end_byte, f"core::convert::identity::<&str>({first}).into()"))
        elif code in ("E0061", "E0057"):
            taken = False
            for child in msg.get("children", []):
                if child.get("message") != "remove the extra argument":
                    continue
                # Only a pure removal: rustc may also rewrite other arguments into
                # `/* Type */` placeholders in the same suggestion.
                if any((span.get("suggested_replacement") or "").strip(" ,\n") for span in child.get("spans", [])):
                    continue
                for span in child.get("spans", []):
                    if span.get("expansion") or span.get("suggested_replacement") is None:
                        continue
                    path = Path(os.path.normpath(span["file_name"]))
                    removed = path.read_bytes()[span["byte_start"]:span["byte_end"]].decode(errors="replace")
                    if not surplus_allocator(msg, removed):
                        continue
                    taken = True
                    add(path, (span["byte_start"], span["byte_end"], span["suggested_replacement"]))
            if not taken:
                found = surplus_by_name(msg)
                if found is not None:
                    add(*found)
        elif code == "E0308" and "TryReserveError" in json.dumps(msg.get("spans", [])) and "AllocFailure" in json.dumps(msg.get("spans", [])):
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or span.get("expansion"):
                continue
            label = span.get("label") or ""
            path = Path(os.path.normpath(span["file_name"]))
            failure = own_failure(path)
            if re.search(r"expected `Result<[^`]*AllocFailure>`, found `Result<[^`]*TryReserveError>`", label):
                add(path, (span["byte_end"], span["byte_end"], f".map_err({failure}::from)"))
            elif re.search(r"expected `(?:\w+::)*AllocFailure`, found `(?:\w+::)*TryReserveError`", label):
                source = path.read_bytes()
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                field = ""
                if node is not None and node.parent is not None and node.parent.type == "shorthand_field_initializer":
                    field = source[span["byte_start"]:span["byte_end"]].decode() + ": "
                add(path, (span["byte_start"], span["byte_start"], f"{field}{failure}::from("))
                add(path, (span["byte_end"], span["byte_end"], ")"))
        elif code == "E0658" and "map_try_insert" in msg.get("message", ""):
            # std's unstable inherent `BTreeMap::try_insert` shadows the compat trait's only while
            # the trait is out of scope: import the trait into the call's module, never the
            # feature (std's form errs on an occupied key where blaze's replaced the value).
            span = primary[0]
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            root = "crate" if str(path).startswith("crates/blaze-own/") else "blaze_own"
            text = f"use {root}::cap::BTreeMapCompat;\n"
            scope = PARSER.parse(source).root_node
            node = scope.descendant_for_byte_range(span["byte_start"], span["byte_end"])
            while node is not None:
                if node.type == "declaration_list" and node.parent is not None and node.parent.type == "mod_item":
                    scope = node
                    break
                node = node.parent
            at = None
            for item in scope.children:
                if item.type in ("{", "inner_attribute_item", "line_comment", "block_comment"):
                    continue
                at = item.start_byte
                break
            if at is not None and (path, at, "BTreeMapCompat") not in imports and b"BTreeMapCompat" not in source[scope.start_byte:scope.end_byte]:
                imports.add((path, at, "BTreeMapCompat"))
                indent = source[source.rfind(b"\n", 0, at) + 1:at].decode()
                add(path, (at, at, text + indent))
        elif code == "E0658" and (feat := re.search(r"add `#!\[feature\((\w+)\)\]` to the crate attributes", json.dumps(msg))) and record.get("target", {}).get("src_path"):
            root = Path(os.path.relpath(record["target"]["src_path"]))
            source = root.read_bytes()
            attr = f"#![feature({feat[1]})]"
            if attr.encode() not in source and (root, attr) not in seen:
                seen.add((root, attr))
                # After the last complete inner attribute (or inner doc comment) at the top.
                at = 0
                for node in PARSER.parse(source).root_node.children:
                    if node.type == "inner_attribute_item" or (node.type == "line_comment" and source[node.start_byte:node.start_byte + 3] == b"//!"):
                        at = node.end_byte
                        continue
                    if node.type in ("line_comment", "block_comment"):
                        continue
                    break
                if at and source[at:at + 1] == b"\n":
                    at += 1
                add(root, (at, at, attr + "\n"))
        elif (code == "E0609" and re.match(r"no field `(?:why|value)` on type `(?:\w+::)*AllocError`", msg.get("message", ""))) \
                or (code == "E0277" and msg.get("message", "").startswith("`?` couldn't convert the error") and "AllocError" in json.dumps(msg)):
            # std's `Box::try_new_in` gives `AllocError`, blaze's gave `Refused`: `try_box_in`.
            # A `?` error's span sits in the desugaring's expansion but names the real operand.
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or (span.get("expansion") and code != "E0277"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
            while node is not None:
                found = next((sub for sub in walk(node) if sub.type == "call_expression"
                              and sub.child_by_field_name("function").text.endswith(b"::try_new_in")), None)
                if found is not None:
                    fn = found.child_by_field_name("function")
                    root = "crate" if str(path).startswith("crates/blaze-own/") else "blaze_own"
                    owner = fn.text.decode().removesuffix("::try_new_in").split("::")[-1].split("<")[0]
                    helper = "try_arc_in" if owner.endswith("Arc") else "try_rc_in" if owner.endswith("Rc") else "try_box_in"
                    add(path, (fn.start_byte, fn.end_byte, f"{root}::{helper}"))
                    break
                if node.type in ("expression_statement", "let_declaration", "function_item"):
                    break
                node = node.parent
        elif (code == "E0599" or (code == "E0277" and not any(
                "AllocatorClone" in (sp.get("suggested_replacement") or "") for ch in msg.get("children", []) for sp in ch.get("spans", [])))) \
                and re.search(r"`\w+: (?:core::alloc::)?AllocatorClone`", json.dumps(msg)):
            # An unsatisfied `X: AllocatorClone` with no suggestion (a bound one item up, or a
            # method whose impl needs it): add it where `X` is declared, the innermost generic
            # item around the span. Not on a trait impl's own method (stricter than the trait).
            names = set(re.findall(r"`(\w+): (?:core::alloc::)?AllocatorClone`", json.dumps(msg)))
            span = primary[0] if primary else None
            if not names or span is None or span.get("expansion"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
            pending = set(names)
            while node is not None and pending:
                params = node.child_by_field_name("type_parameters") if node.type in ("function_item", "impl_item", "struct_item", "enum_item", "trait_item") else None
                trait_method = node.type == "function_item" and node.parent is not None and node.parent.parent is not None \
                    and node.parent.parent.type == "impl_item" and node.parent.parent.child_by_field_name("trait") is not None
                for param in (params.children if params is not None else []):
                    name = param.child_by_field_name("name") if param.type == "type_parameter" else None
                    if name is None or name.text.decode() not in pending:
                        continue
                    pending.discard(name.text.decode())
                    if trait_method:
                        continue
                    bounds = param.child_by_field_name("bounds")
                    if bounds is None:
                        add(path, (name.end_byte, name.end_byte, ": core::alloc::AllocatorClone"))
                    elif b"AllocatorClone" not in bounds.text:
                        add(path, (bounds.end_byte, bounds.end_byte, " + core::alloc::AllocatorClone"))
                node = node.parent
        elif code == "E0277" and (marker := next((m for m in ("AllocatorNightly", "AllocatorClone") if m in msg.get("message", "")), None)):
            # std's allocator-API collections bound their allocator on these marker traits: take
            # rustc's "further restrict the type parameter" suggestion.
            for child in msg.get("children", []):
                for span in child.get("spans", []):
                    text = span.get("suggested_replacement") or ""
                    # rustc spells the path `std::alloc::` (or not at all, in a where clause).
                    text = re.sub(r"(?<![\w:])(?:std::alloc::)?(AllocatorNightly|AllocatorClone)\b", r"core::alloc::\1", text)
                    if marker in text and not span.get("expansion"):
                        add(Path(os.path.normpath(span["file_name"])), (span["byte_start"], span["byte_end"], text))
        elif code in ("E0277", "E0658"):
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            question = msg.get("message", "").startswith("`?` couldn't convert the error")
            if span is None or (span.get("expansion") and not question):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            text = msg.get("message", "")
            convert = f".map_err({own_failure(path)}::from)"
            if code == "E0277" and text.startswith("`?` couldn't convert the error") and "TryReserveError" in json.dumps(msg):
                add(path, (span["byte_start"], span["byte_start"], convert))
            elif code == "E0277" and re.match(r"expected `FnOnce\((?:alloc::collections::)?TryReserveError\)` signature", text):
                source = path.read_bytes()
                call = innermost_call(source, span["byte_start"], span["byte_end"], args=True)
                fn = call and call.child_by_field_name("function")
                if fn is not None and fn.type == "field_expression" and fn.child_by_field_name("field").text == b"map_err":
                    dot = fn.child_by_field_name("value").end_byte
                    add(path, (dot, dot, convert))
            elif code == "E0658" and "`try_with_capacity`" in text:
                source = path.read_bytes()
                call = innermost_call(source, span["byte_start"], span["byte_end"])
                if call is not None:
                    body = source[call.start_byte:call.end_byte].decode().replace("try_with_capacity", "with_capacity", 1)
                    add(path, (call.start_byte, call.end_byte, f"Ok::<_, {own_failure(path)}>({body})"))
        elif code == "E0308":
            span = primary[0]
            path = Path(os.path.normpath(span["file_name"]))
            label = span.get("label") or ""
            source = path.read_bytes()
            convert = f".map_err({own_failure(path)}::from)"
            if re.match(r"expected `(?:[\w:]+::)?AllocFailure`, found `(?:[\w:]+::)?TryReserveError`", label) and IDENT.fullmatch(source[span["byte_start"]:span["byte_end"]]):
                name = source[span["byte_start"]:span["byte_end"]].decode()
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                shorthand = node is not None and "shorthand_field_initializer" in (node.type, node.parent.type if node.parent else "")
                failure = own_failure(path)
                if shorthand:
                    add(path, (span["byte_start"], span["byte_end"], f"{name}: {failure}::from({name})"))
                else:
                    add(path, (span["byte_start"], span["byte_end"], f"{failure}::from({name})"))
            elif re.match(r"expected `(?:[\w:]+::)?AllocFailure`, found `(?:[\w:]+::)?TryReserveError`", label):
                call = innermost_call(source, span["byte_start"], span["byte_end"], args=True)
                fn = call and call.child_by_field_name("function")
                if fn is not None and fn.type == "field_expression" and fn.child_by_field_name("field").text == b"map_err":
                    dot = fn.child_by_field_name("value").end_byte
                    add(path, (dot, dot, convert))
            elif re.match(r"expected `Result<.*AllocFailure>`, found `Result<.*TryReserveError>`", label):
                add(path, (span["byte_end"], span["byte_end"], convert))
            elif re.match(r"expected `(?:[\w:]+::)?String`, found `Result<(?:[\w:]+::)?String, (?:!|Infallible)>`", label):
                call = innermost_call(source, span["byte_start"], span["byte_end"], args=True) or None
                for node in walk(PARSER.parse(source).root_node):
                    if node.type == "call_expression" and node.start_byte >= span["byte_start"] and node.end_byte <= span["byte_end"]:
                        fn = node.child_by_field_name("function")
                        if fn is not None and fn.text.endswith(b"::from_str"):
                            add(path, (fn.end_byte - len(b"from_str"), fn.end_byte, "from"))
                            break
        elif code == "E0624" and re.match(r"method `try_push_str` is private", msg.get("message", "")):
            span = primary[0]
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            for node in walk(PARSER.parse(source).root_node):
                fn = node.child_by_field_name("function") if node.type == "call_expression" else None
                if fn is not None and fn.type == "field_expression" and fn.child_by_field_name("field").start_byte <= span["byte_start"] < fn.child_by_field_name("field").end_byte:
                    args = node.child_by_field_name("arguments")
                    parts = split_top(source, [t for t in leaves(source) if args.start_byte < t.start_byte and t.end_byte < args.end_byte])
                    recv = source[fn.child_by_field_name("value").start_byte:fn.child_by_field_name("value").end_byte].decode()
                    if parts:
                        text = source[parts[0][0]:parts[0][1]].decode()
                        add(path, (node.start_byte, node.end_byte, f"Ok::<_, {own_failure(path)}>({recv}.push_str({text}))"))
                    break
        elif code == "E0599" and re.match(r"no method named `try_insert` found for [^`]*`[^`]*(?<![\w])(?:blaze_hash::)?(?:cap::)?Map<", msg.get("message", "")) and "BTree" not in msg.get("message", ""):
            # blaze-hash's capability map named its replacing insert `try_put` before the move to
            # hashbrown, whose inherent `try_insert` refuses an occupied key: rename by type.
            span = primary[0]
            path = Path(os.path.normpath(span["file_name"]))
            if path.read_bytes()[span["byte_start"]:span["byte_end"]] == b"try_insert":
                add(path, (span["byte_start"], span["byte_end"], "try_put"))
        elif code == "E0599" and re.match(r"no method named `(?:free|drop_in_bump)` found for (?:mutable reference `&mut )?struct `(?:(?:(?:alloc|std)::collections::(?:btree::)?(?:map::|set::)?)?BTree(?:Map|Set)|(?:(?:alloc|std)::(?:sync|rc)::)?(?:Arc|Rc))<", msg.get("message", "")):
            # The capability B-trees freed into the allocator passed; std's free on drop.
            span = primary[0]
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            call = innermost_call(source, span["byte_start"], span["byte_end"])
            fn = call and call.child_by_field_name("function")
            if fn is not None and fn.type == "field_expression":
                recv = fn.child_by_field_name("value")
                add(path, (call.start_byte, call.end_byte, "drop(" + source[recv.start_byte:recv.end_byte].decode() + ")"))
        elif code == "E0599":
            done = False
            receiver = "StringCompat" if re.search(r"found for (?:mutable reference `&mut )?struct `(?:alloc|std)::string::String", msg.get("message", "")) else "VecCompat"
            for child in msg.get("children", []):
                if "perhaps you want to import" not in child.get("message", "") and "trait is in scope" not in child.get("message", ""):
                    continue
                spans = [s for s in child.get("spans", []) if s.get("suggested_replacement") and not s.get("expansion") and COMPAT_IMPORT.search(s["suggested_replacement"])]
                span = next((s for s in spans if receiver in s["suggested_replacement"]), spans[0] if spans else None)
                if span is None:
                    continue
                path = Path(os.path.normpath(span["file_name"]))
                text = span["suggested_replacement"]
                if str(path).startswith("crates/blaze-own/"):
                    text = re.sub(r"\bblaze_own::cap::compat::", "crate::cap::", text)
                    text = re.sub(r"\bblaze_own::", "crate::", text)
                text = re.sub(r"\bcap::compat::", "cap::", text)
                name = re.search(r"(\w+);\s*$", text)
                key = (path, span["byte_start"], name[1] if name else text)
                held = path.read_bytes()[span["byte_start"]:span["byte_start"] + len(text.encode())]
                if key not in imports and held != text.encode():
                    imports.add(key)
                    add(path, (span["byte_start"], span["byte_end"], text))
                done = True
            if done:
                continue
            m = re.match(r"no associated function or constant named `(\w+)` found for struct `(?:\w+::)*?\w*(?:alloc|std)::(vec::Vec|string::String)", msg.get("message", ""))
            if not m or m[1] not in OWN_ASSOC:
                continue
            span = next((s for s in msg.get("spans", []) if s.get("is_primary")), None)
            if span is None or span.get("expansion"):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            call = None
            for node in walk(PARSER.parse(source).root_node):
                if node.type == "call_expression" and node.child_by_field_name("function") is not None:
                    fn = node.child_by_field_name("function")
                    if fn.start_byte <= span["byte_start"] and span["byte_end"] <= fn.end_byte:
                        if call is None or node.start_byte >= call.start_byte:
                            call = node
            if call is None:
                continue
            fn = call.child_by_field_name("function")
            ty = source[fn.start_byte:span["byte_start"]].decode().removesuffix("::")
            args = call.child_by_field_name("arguments")
            parts = [source[a:b].decode() for a, b in split_top(source, [t for t in leaves(source) if args.start_byte < t.start_byte and t.end_byte < args.end_byte])]
            fallible, template = OWN_ASSOC[m[1]]
            if parts and surplus_allocator({}, parts[-1]):
                parts = parts[:-1]
            try:
                text = template.format(*parts, ty=ty)
            except IndexError:
                continue
            if fallible:
                text = f"Ok::<_, {own_failure(path)}>({text})"
            add(path, (call.start_byte, call.end_byte, text))
    return edits



# ---------------------------------------------------------------- own-refallible

MARKER = re.compile(rb"Ok::<_, ((?:blaze_own|crate)::)AllocFailure>")


UNUSED_NAME = re.compile(r"(?i)alloc|arena|scratch|heap|^(?:erased|owner|storage|provider)$")
# Reads with no side effect: fields, tuple indices, and argument-free calls from a list of
# accessors (never `take()`, `pop()`, `lock()`, ...), optionally wrapped once in a handle maker.
_PURE_CALL = r"(?:alloc|handle|allocator|get|clone|shared|local|heap|arena|scratch|global|root|erased|as_ref|copied)\(\)"
_PLACE = rf"[&*]*\s*(?:{_PURE_CALL}|[A-Za-z_]\w*)(?:(?:::|\.)(?:{_PURE_CALL}|[A-Za-z_]\w*|\d+))*"
UNUSED_INIT = re.compile(rf"{_PLACE}|(?:\w+::)*(?:Erased::new|Alloc::of|handle)\(\s*{_PLACE}\s*\)")


def unparam_site(node, source):
    """The (start, end) bytes to delete for an unused allocator named by `node`, or None.

    A parameter goes only from a free function or an inherent method (a trait or a trait
    impl fixes its signature; a closure's is fixed by its caller), and only when it is typed
    as an allocator. A `let` goes only when it binds a plain name to a place or a chain of
    argument-free calls, so no side effect is lost. A parameter's callers then fail with
    E0061, which `own-diags` answers by removing the allocator argument."""
    name = source[node.start_byte:node.end_byte].decode()
    if node.type != "identifier" or not UNUSED_NAME.search(name):
        return None
    up = node.parent
    if up is not None and up.type == "mut_pattern":
        up = up.parent
    if up is not None and up.type == "parameter" and up.child_by_field_name("pattern") in (node, node.parent):
        kind = up.child_by_field_name("type")
        fn = up.parent.parent if up.parent is not None else None
        if kind is None or fn is None or fn.type != "function_item":
            return None
        if not ALLOC_TYPE.search(source[kind.start_byte:kind.end_byte].decode()):
            return None
        holder = fn.parent
        if holder is not None and holder.type == "declaration_list":
            owner = holder.parent
            if owner.type == "trait_item" or (owner.type == "impl_item" and owner.child_by_field_name("trait") is not None):
                return None
        if fn.prev_named_sibling is not None and fn.prev_named_sibling.type == "attribute_item":
            text = source[fn.prev_named_sibling.start_byte:fn.prev_named_sibling.end_byte]
            if b"no_mangle" in text or b"export_name" in text:
                return None
        nxt, prev = up.next_sibling, up.prev_sibling
        after_comma = prev is not None and prev.type == ","
        if nxt is not None and nxt.type == ",":
            end = nxt.end_byte
            while end < len(source) and source[end:end + 1] in b" \t\r\n":
                end += 1
            if source[end:end + 1] != b")":
                return up.start_byte, end
            # The last parameter, with a trailing comma: keep the line layout.
            return (prev.start_byte if after_comma else up.start_byte), nxt.end_byte
        return (prev.start_byte if after_comma else up.start_byte), up.end_byte
    if up is not None and up.type == "let_declaration" and up.child_by_field_name("pattern") in (node, node.parent):
        value = up.child_by_field_name("value")
        if value is None or up.child_by_field_name("alternative") is not None:
            return None
        if not UNUSED_INIT.fullmatch(source[value.start_byte:value.end_byte].decode().strip()):
            return None
        start, end = up.start_byte, up.end_byte
        head = source.rfind(b"\n", 0, start) + 1
        tail = source.find(b"\n", end)
        if source[head:start].strip() == b"" and (tail < 0 or source[end:tail].strip() == b""):
            return head, (len(source) if tail < 0 else tail + 1)
        return start, end
    return None


def own_unparam_edits(diagnostics):
    """{path: [(start, end, "")]}: unused allocator parameters and bindings from
    `unused_variables` warnings (see `unparam_site`)."""
    edits, trees, seen = {}, {}, set()
    for line in diagnostics.read_text().splitlines():
        if not line.startswith("{"):
            continue
        record = json.loads(line)
        msg = record.get("message") if record.get("reason") == "compiler-message" else None
        if not msg or (msg.get("code") or {}).get("code") != "unused_variables":
            continue
        span = next((s for s in msg["spans"] if s.get("is_primary")), None)
        if span is None or span.get("expansion") or not span_fresh(span):
            continue
        path = Path(os.path.normpath(span["file_name"]))
        if (path, span["byte_start"]) in seen:
            continue
        seen.add((path, span["byte_start"]))
        if path not in trees:
            source = path.read_bytes()
            trees[path] = (PARSER.parse(source).root_node, source)
        root, source = trees[path]
        node = root.descendant_for_byte_range(span["byte_start"], span["byte_end"])
        site = unparam_site(node, source) if node is not None else None
        if site is not None:
            edits.setdefault(path, []).append((site[0], site[1], ""))
            orphan = orphan_generic(node, source, site)
            if orphan is not None:
                edits[path].append((orphan[0], orphan[1], ""))
    return edits


def orphan_generic(node, source, site):
    """The (start, end) bytes of a function's type parameter that only the removed parameter
    (at `site`) named, so callers are not left with one they cannot infer (E0283)."""
    fn = node
    while fn is not None and fn.type != "function_item":
        fn = fn.parent
    if fn is None or not (fn.start_byte <= site[0] < site[1] <= fn.end_byte):
        return None
    generics = fn.child_by_field_name("type_parameters")
    if generics is None:
        return None
    removed = source[site[0]:site[1]].decode()
    rest = (source[fn.start_byte:site[0]] + source[site[1]:fn.end_byte]).decode()
    params = [c for c in generics.named_children if c.type in ("type_parameter", "constrained_type_parameter", "optional_type_parameter")]
    for param in params:
        name_node = param.child_by_field_name("name") or (param.child_by_field_name("left") if param.type == "constrained_type_parameter" else None)
        if name_node is None and param.named_child_count:
            name_node = param.named_children[0]
        if name_node is None:
            continue
        name = source[name_node.start_byte:name_node.end_byte].decode()
        word = re.compile(rf"\b{re.escape(name)}\b")
        own = source[param.start_byte:param.end_byte].decode()
        if not word.search(removed) or len(word.findall(rest)) != len(word.findall(own)):
            continue
        if len(generics.named_children) == 1:
            return generics.start_byte, generics.end_byte
        nxt, prev = param.next_sibling, param.prev_sibling
        if nxt is not None and nxt.type == ",":
            end = nxt.end_byte
            while end < len(source) and source[end:end + 1] in b" \t\r\n":
                end += 1
            return param.start_byte, end
        if prev is not None and prev.type == ",":
            return prev.start_byte, param.end_byte
    return None


# A place, indexed only by a name or literal, so naming it twice reads the same element.
INDEXED_PLACE = re.compile(r"[&*]*\s*(?:[A-Za-z_]\w*(?:\(\))?|\d+)(?:(?:::|\.)(?:[A-Za-z_]\w*(?:\(\))?|\d+)|\[\s*(?:[A-Za-z_]\w*|\d+)\s*\])*")
STD_NAMES = {"get_mut_at": "get_mut", "remove_shift": "remove", "remove_swap": "swap_remove",
             "insert_shift": "insert", "extend_from_iter": "extend", "clone_in": "clone",
             "sort_stable_by": "sort_by",
             # Owners and guards of values that free themselves are the values (Phase 5b).
             "push_in": "push", "reserve_in": "reserve", "extend_from_slice_in": "extend_from_slice",
             "extend_in": "extend", "insert_shift_in": "insert", "resize_in": "resize",
             "push_str_in": "push_str", "clone_into_in": "clone"}


def own_std_edits(diagnostics):
    """{path: [(start, end, text)]}: calls of compat methods deleted from `VecCompat` /
    `StringCompat`, as rustc reports them (E0599), rewritten to std: a rename (`STD_NAMES`),
    `x.free()` → `drop(x)`, `x.drop_with_fn(drop)` → `drop(x)`, `x.drop_with_fn(f)` →
    `x.into_iter().rev().for_each(f)` (last to first, as the arena vector tore down), and a
    `x.clear_and_free();` statement → `x.clear(); x.shrink_to_fit();`."""
    edits, seen = {}, set()
    for line in diagnostics.read_text().splitlines():
        if not line.startswith("{"):
            continue
        record = json.loads(line)
        msg = record.get("message") if record.get("reason") == "compiler-message" else None
        code = (msg.get("code") or {}).get("code") if msg else None
        if not msg or msg.get("level") != "error" or code not in ("E0599", "E0658"):
            continue
        # A B-tree's `try_insert` left the compat trait: std's unstable inherent one answers (E0658).
        named = re.match(r"no method named `(\w+)` found", msg.get("message", "")) if code == "E0599" \
            else re.match(r"use of unstable library feature `map_try_(insert)`", msg.get("message", ""))
        if named is not None and code == "E0658":
            named = ["", "try_insert"]
        span = next((s for s in msg["spans"] if s.get("is_primary")), None)
        if named is None or span is None or span.get("expansion") or not span_fresh(span):
            continue
        name = named[1]
        path = Path(os.path.normpath(span["file_name"]))
        if (path, span["byte_start"]) in seen:
            continue
        seen.add((path, span["byte_start"]))
        source = path.read_bytes()
        if name in STD_NAMES:
            if source[span["byte_start"]:span["byte_end"]].decode() == name:
                edits.setdefault(path, []).append((span["byte_start"], span["byte_end"], STD_NAMES[name]))
            continue
        call = innermost_call(source, span["byte_start"], span["byte_end"])
        fn = call and call.child_by_field_name("function")
        if fn is None or fn.type != "field_expression":
            continue
        recv = fn.child_by_field_name("value")
        recv_text = source[recv.start_byte:recv.end_byte].decode()
        args = [a for a in call.child_by_field_name("arguments").named_children if a.type not in ("line_comment", "block_comment")]
        if name in ("free", "drop_in_bump") and not args:
            edits.setdefault(path, []).append((call.start_byte, call.end_byte, f"drop({recv_text})"))
        elif name == "drop_with_fn" and len(args) == 1:
            arg = source[args[0].start_byte:args[0].end_byte].decode()
            text = f"drop({recv_text})" if arg in ("drop", "core::mem::drop", "std::mem::drop") else f"{recv_text}.into_iter().rev().for_each({arg})"
            edits.setdefault(path, []).append((call.start_byte, call.end_byte, text))
        elif name == "clear_and_free" and not args and call.parent is not None and INDEXED_PLACE.fullmatch(recv_text):
            if call.parent.type == "expression_statement":
                stmt = call.parent
                edits.setdefault(path, []).append((stmt.start_byte, stmt.end_byte, f"{recv_text}.clear(); {recv_text}.shrink_to_fit();"))
            elif call.parent.type == "block" and call.next_named_sibling is None:
                edits.setdefault(path, []).append((call.start_byte, call.end_byte, f"{recv_text}.clear(); {recv_text}.shrink_to_fit()"))
    return edits


INFALLIBLE = {"try_push": "push", "try_push_str": "push_str", "try_insert_shift": "insert", "try_extend_from_iter": "extend",
              # std's deque and B-trees, whose blocks cannot be refused (option A).
              "try_push_back": "push_back", "try_push_front": "push_front", "try_insert": "insert",
              "try_get_or_insert_with": "get_or_insert_with", "try_split_off": "split_off",
              # std's stable sort takes its buffer from the global heap and cannot refuse.
              "try_sort_stable_by": "sort_by"}
# Ways of consuming a fallible result that become nothing once the call cannot fail.
DISCARDING = ("map_err", "expect", "unwrap", "ok", "map")


# Teardown methods of the capability model; on a value that frees itself each is a plain drop.
TEARDOWN = ("drop_with", "drop_with_alloc_elems", "drop_with_each", "drop_in_bump", "free", "free_in")
# Unwrapping a value from an owner/guard that is now the value itself.
UNWRAP = ("into_inner", "dismiss", "into_value")
# A guard's accessors to its value (no arguments); on the value itself, the value.
ACCESSORS = ("get_mut", "get", "value_mut", "value", "get_ref", "inner", "inner_mut", "as_inner", "as_mut_inner")
# Functions that wrap `value` in a teardown guard: `name(value, alloc)`. On a value that frees
# itself the guard is the value.
GUARD_FNS = ("scoped", "guarded", "scratch", "guard", "guard_in", "guard_vec", "guard_vec_linear", "covariant", "linear")
# Guard types over a value (the value is the last type argument), and their constructors.
GUARD_TYPES = ("Guarded", "GuardedIn", "Scoped", "Guard", "Covariant", "Scratch", "Owned", "SharedOwned", "Owner")
DISMISS = ("dismiss", "dismiss_in", "into_inner", "into_value")
# The same std container under the workspace's aliases.
SAME_HEAD = {"CapVec": "Vec", "CapString": "String", "ScratchVec": "Vec", "CompactVec": "Vec", "SmallVec": "Vec",
             "CompactString": "String", "SmallString": "String", "StdVec": "Vec", "SVec": "Vec"}


def guard_inner(node):
    """The guarded value's type node of a guard generic (`Guarded<'a, X>` -> X,
    `LinearGuard<X, F>` -> X), or None."""
    if node is None or node.type != "generic_type":
        return None
    name = node.child_by_field_name("type").text.decode().split("::")[-1]
    if not (name in GUARD_TYPES or "Guard" in name):
        return None
    targs = node.child_by_field_name("type_arguments")
    kinds = [c for c in (targs.named_children if targs is not None else []) if c.type != "lifetime"]
    if not kinds:
        return None
    return kinds[0] if name in ("LinearGuard", "Scoped", "Owner") else kinds[-1]


_STRUCTS = {}


def struct_field_type(path, struct, field):
    """(file, field type node, source) of `struct.field`'s declaration in `path`'s crate."""
    crate = Path(*path.parts[:2]) if path.parts[0] == "crates" else path.parent
    key = (crate, struct)
    if key not in _STRUCTS:
        found = []
        for f in sorted((crate / "src").rglob("*.rs")) if (crate / "src").is_dir() else []:
            src = f.read_bytes()
            if b"struct " + struct.encode() not in src:
                continue
            for n in walk(PARSER.parse(src).root_node):
                if n.type == "struct_item" and n.child_by_field_name("name").text.decode() == struct:
                    found.append((f, n, src))
        _STRUCTS[key] = found
    for f, n, src in _STRUCTS[key]:
        body = n.child_by_field_name("body")
        for decl in (body.named_children if body is not None else []):
            if decl.type == "field_declaration" and decl.child_by_field_name("name").text.decode() == field:
                return f, decl.child_by_field_name("type"), src
    return None


def in_guard_definition(node):
    """Whether `node` sits in an impl header (`impl .. for Scoped<..>`) or a type alias: the
    guard's own definitions, which a rewrite of its uses must leave alone."""
    while node is not None:
        parent = node.parent
        if parent is not None and parent.type == "impl_item" and node.type != "declaration_list":
            return True
        if node.type in ("type_item", "declaration_list", "block", "field_declaration_list"):
            return node.type == "type_item"
        node = parent
    return False


def type_head(text):
    head = re.sub(r"<.*", "", text.strip().lstrip("&").replace("mut ", "")).split("::")[-1].strip()
    return SAME_HEAD.get(head, head)


def own_teardown_edits(diagnostics):
    """{path: [(start, end, text)]}: Phase 5b, teardown of values that free themselves (std's
    containers on the global heap or in their own allocator): `x.drop_with(a)` and the other
    `TEARDOWN` calls rustc no longer finds (E0599, or E0599 with unsatisfied `DropWith` bounds)
    become `drop(x)`; `x.into_inner()` on such a value becomes `x`."""
    edits, seen = {}, set()
    for line in diagnostics.read_text().splitlines():
        if not line.startswith("{"):
            continue
        record = json.loads(line)
        msg = record.get("message") if record.get("reason") == "compiler-message" else None
        if msg and msg.get("level") == "error" and (msg.get("code") or {}).get("code") == "E0277" \
                and re.match(r"the trait bound `[^`]*: (?:for<'\w+> )?(?:[\w:]+::)?(?:MayDangle)?DropWith<", msg.get("message", "")):
            span = next((sp for sp in msg["spans"] if sp.get("is_primary")), None)
            if span is None or span.get("expansion") or not span_fresh(span):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            required = next((re.search(r"required by a bound in `(?:[\w:]+::)?(\w+)`", ch.get("message", "")) for ch in msg.get("children", [])
                             if "required by a bound in" in ch.get("message", "")), None)
            ctor = next((re.search(r"required by a bound in `(?:[\w:]+::)?(\w+)(?:::<[^`]*>)?::new`", ch.get("message", "")) for ch in msg.get("children", [])
                         if "required by a bound in" in ch.get("message", "")), None)
            if ctor and ctor[1] in GUARD_TYPES:
                required = ["", "new"]
                guard_names = ("new",)
            else:
                guard_names = GUARD_FNS
            if required and required[1] in GUARD_TYPES:
                # `Covariant::new(x, alloc)` (the span the path or the whole call): `x`.
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                call = node
                while call is not None and call.type != "call_expression":
                    call = call.parent
                fn = call.child_by_field_name("function") if call is not None else None
                segs = fn.text.decode().split("::") if fn is not None else []
                args = call.child_by_field_name("arguments") if call is not None else None
                if len(segs) >= 2 and segs[-1] == "new" and segs[-2].split("<")[0] in GUARD_TYPES and args.named_child_count >= 1 \
                        and fn.start_byte <= span["byte_start"] and (path, call.start_byte) not in seen:
                    seen.add((path, call.start_byte))
                    first = args.named_children[0]
                    edits.setdefault(path, []).append((call.start_byte, call.end_byte, source[first.start_byte:first.end_byte].decode()))
                    continue
                # A field or binding typed `Guarded<'a, X>`: the type is `X`.
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                # The bound names the guard (`Scoped`); the source may name an alias of it (`Guarded`).
                is_guard = lambda n: n.type == "generic_type" and (n.child_by_field_name("type").text.decode().split("::")[-1] == required[1] or guard_inner(n) is not None)
                # The span may cover a type around the guard (`Option<Guarded<'a, X>>`).
                inner = next((n for n in walk(node) if is_guard(n)), None) if node is not None else None
                if inner is not None:
                    node = inner
                while node is not None and not is_guard(node):
                    node = node.parent
                targs = node.child_by_field_name("type_arguments") if node is not None else None
                kinds = [c for c in (targs.named_children if targs is not None else []) if c.type != "lifetime"]
                if kinds and (path, node.start_byte) not in seen and not in_guard_definition(node):
                    seen.add((path, node.start_byte))
                    inner = kinds[0] if required[1] in ("Scoped",) else kinds[-1] if required[1] not in ("Owner",) else kinds[0]
                    edits.setdefault(path, []).append((node.start_byte, node.end_byte, source[inner.start_byte:inner.end_byte].decode()))
                continue
            if required and (required[1] in guard_names or (guard_names is GUARD_FNS and re.fullmatch(r"(?:\w+_)?guard(?:_\w+)?", required[1]))):
                # `guard(value, alloc)` whose value frees itself: the value.
                call = innermost_call(source, span["byte_start"], span["byte_end"], args=True)
                fn = call and call.child_by_field_name("function")
                args = call and call.child_by_field_name("arguments")
                if fn is not None and fn.text.decode().split("::")[-1].split("<")[0] == required[1] and args.named_child_count >= 1 \
                        and (required[1] != "new" or fn.text.decode().split("::")[0].split("<")[0] in GUARD_TYPES or fn.text.decode().split("::")[-2:-1] in ([t] for t in GUARD_TYPES)):
                    first = args.named_children[0]
                    # The span must be the guarded value itself, not an expression inside it (a
                    # field of a struct literal whose own teardown is still needed).
                    if first.start_byte == span["byte_start"] and span["byte_end"] == first.end_byte and (path, call.start_byte) not in seen:
                        seen.add((path, call.start_byte))
                        edits.setdefault(path, []).append((call.start_byte, call.end_byte, source[first.start_byte:first.end_byte].decode()))
                continue
            if required and required[1] in TEARDOWN:
                # `v.drop_with_alloc_elems(alloc)` over elements that free themselves (the span is
                # the method or its argument).
                call = innermost_call(source, span["byte_start"], span["byte_end"]) or innermost_call(source, span["byte_start"], span["byte_end"], args=True)
                fn = call and call.child_by_field_name("function")
                if fn is not None and fn.type == "field_expression" and fn.child_by_field_name("field").text.decode() == required[1] and (path, call.start_byte) not in seen:
                    seen.add((path, call.start_byte))
                    recv = fn.child_by_field_name("value")
                    edits.setdefault(path, []).append((call.start_byte, call.end_byte, f"drop({source[recv.start_byte:recv.end_byte].decode()})"))
                continue
            # The marker `unsafe impl MayDangleDropWith<..> for X {}` of a type that frees itself.
            node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
            while node is not None and node.type != "impl_item":
                node = node.parent
            trait = node.child_by_field_name("trait") if node is not None else None
            if trait is None or b"MayDangleDropWith" not in trait.text or (path, node.start_byte) in seen:
                continue
            seen.add((path, node.start_byte))
            start = node.start_byte
            prev = node.prev_sibling
            while prev is not None and prev.type == "line_comment" and source[prev.end_byte:start].strip() == b"":
                start = prev.start_byte
                prev = prev.prev_sibling
            start = source.rfind(b"\n", 0, start) + 1
            end = node.end_byte
            while source[end:end + 1] == b"\n":
                end += 1
            edits.setdefault(path, []).append((start, end, ""))
            continue
        code = (msg.get("code") or {}).get("code") if msg else None
        if msg and msg.get("level") == "error" and code == "E0392" and re.match(r"lifetime parameter `'\w+` is never used", msg.get("message", "")):
            # A struct's lifetime left with its guard fields: the parameter goes (E0107 then fixes uses).
            span = next((sp for sp in msg["spans"] if sp.get("is_primary")), None)
            if span is None or span.get("expansion") or not span_fresh(span):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
            while node is not None and node.type not in ("lifetime_parameter", "lifetime"):
                node = node.parent
            if node is not None and node.parent is not None and node.parent.type == "lifetime_parameter":
                node = node.parent
            params = node.parent if node is not None else None
            if params is None or params.type != "type_parameters" or (path, node.start_byte) in seen:
                continue
            seen.add((path, node.start_byte))
            named = params.named_children
            if len(named) == 1:
                edits.setdefault(path, []).append((params.start_byte, params.end_byte, ""))
            else:
                at = named.index(next(n for n in named if n.start_byte == node.start_byte))
                end = named[at + 1].start_byte if at + 1 < len(named) else node.end_byte
                start = node.start_byte if at + 1 < len(named) else named[at - 1].end_byte
                edits.setdefault(path, []).append((start, end, ""))
            continue
        if msg and msg.get("level") == "error" and code in ("E0061", "E0599"):
            # `g.get_mut()` of a former guard: std's `get_mut` takes an index (E0061), or there is none.
            span = next((sp for sp in msg["spans"] if sp.get("is_primary")), None)
            if span is not None and not span.get("expansion") and span_fresh(span):
                path = Path(os.path.normpath(span["file_name"]))
                source = path.read_bytes()
                call = innermost_call(source, span["byte_start"], span["byte_end"]) or innermost_call(source, span["byte_start"], span["byte_end"], args=True)
                fn = call and call.child_by_field_name("function")
                args = call and call.child_by_field_name("arguments")
                zero = (code == "E0061" and re.match(r"this method takes \d+ arguments? but 0 arguments were supplied", msg.get("message", ""))) \
                    or (code == "E0599" and re.match(r"no method named `(\w+)` found", msg.get("message", "")) and re.match(r"no method named `(\w+)`", msg.get("message", ""))[1] in ACCESSORS)
                if zero and fn is not None and fn.type == "field_expression" and fn.child_by_field_name("field").text.decode() in ACCESSORS \
                        and args.named_child_count == 0 and (path, call.start_byte) not in seen:
                    seen.add((path, call.start_byte))
                    recv = fn.child_by_field_name("value")
                    edits.setdefault(path, []).append((call.start_byte, call.end_byte, source[recv.start_byte:recv.end_byte].decode()))
                    continue
        if msg and msg.get("level") == "error" and code == "E0107":
            for child in msg.get("children", []):
                for sp2 in child.get("spans", []):
                    # rustc marks "remove the lifetime argument" MaybeIncorrect; a pure removal is safe.
                    if sp2.get("suggested_replacement") == "" and sp2.get("suggestion_applicability") in ("MachineApplicable", "MaybeIncorrect") and not sp2.get("expansion"):
                        opath = Path(os.path.normpath(sp2["file_name"]))
                        if True:
                            osrc = opath.read_bytes()
                            start, end = sp2["byte_start"], sp2["byte_end"]
                            # The span is the lifetime alone: take its comma, and the brackets if
                            # nothing is left between them.
                            bare = osrc[start:start + 1] == b"'"
                            after = bare and re.match(rb",\s*", osrc[end:])
                            before = bare and re.search(rb",\s*$", osrc[:start])
                            if after:
                                end += after.end()
                            elif before:
                                start = before.start()
                            if bare and osrc[start - 1:start] == b"<" and osrc[end:end + 1] == b">":
                                start, end = start - 1, end + 1
                            # Two suggestions can name one removal (`<'_>` whole, and `'_` widened).
                            if any(a < end and start < b for a, b, _ in edits.get(opath, [])):
                                continue
                            edits.setdefault(opath, []).append((start, end, ""))
            continue
        if msg and msg.get("level") == "error" and code in ("E0609", "E0308", "E0614"):
            span = next((sp for sp in msg["spans"] if sp.get("is_primary")), None)
            if span is None or span.get("expansion") or not span_fresh(span):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            if code == "E0609" and re.match(r"no field `0` on type", msg.get("message", "")):
                # `g.0` of a tuple guard `(value, alloc)` that is now the value.
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                while node is not None and node.type != "field_expression":
                    node = node.parent
                if node is not None and node.child_by_field_name("field").text == b"0" and (path, node.start_byte) not in seen:
                    seen.add((path, node.start_byte))
                    value = node.child_by_field_name("value")
                    edits.setdefault(path, []).append((value.end_byte, node.end_byte, ""))
                elif node is None and source[span["byte_start"]:span["byte_end"]] == b"0" and source[span["byte_start"] - 1:span["byte_start"]] == b"." \
                        and (path, span["byte_start"]) not in seen and re.match(r"no field `0` on type `(?:[\w:]+::)?(?:String|Vec<|BTreeMap<|BTreeSet<)", msg.get("message", "")):
                    # Inside a macro's token tree (`assert_eq!(x.0.len(), ..)`): rustc's span is the `0`.
                    seen.add((path, span["byte_start"]))
                    edits.setdefault(path, []).append((span["byte_start"] - 1, span["byte_end"], ""))
            elif code == "E0308" and (lambda c: c is not None and (c.child_by_field_name("function").text.decode().split("::")[-1] in DISMISS))(innermost_call(source, span["byte_start"], span["byte_end"], args=True)):
                # `dismiss(g)` / `LinearGuard::dismiss(g)` of a value that is no longer a guard.
                call = innermost_call(source, span["byte_start"], span["byte_end"], args=True)
                fn = call and call.child_by_field_name("function")
                args = call and call.child_by_field_name("arguments")
                if fn is not None and fn.text.decode().split("::")[-1] in DISMISS and args.named_child_count == 1 \
                        and re.search(r"expected `[^`]*(?:LinearGuard|Guarded|Scoped|Guard|Covariant|Owner)\b", json.dumps(msg)) and (path, call.start_byte) not in seen:
                    seen.add((path, call.start_byte))
                    arg = args.named_children[0]
                    edits.setdefault(path, []).append((call.start_byte, call.end_byte, source[arg.start_byte:arg.end_byte].decode()))
            elif code == "E0308" and (found := re.search(r"expected `[^`]*\b(?:LinearGuard|Guarded|Scoped|Guard|Covariant|Owner)\b[^`]*`, found `([^`]*)`", span.get("label") or "")) \
                    and any(sp2 is not span for sp2 in msg["spans"] + [x for ch in msg.get("children", []) for x in ch.get("spans", [])]):
                # A declaration still typed as a guard of a value that is now plain: the struct field,
                # return type or binding rustc points at becomes the value's type.
                head = type_head(found[1])
                done = False
                for other in [x for x in msg["spans"] if not x.get("is_primary")] + [x for ch in msg.get("children", []) for x in ch.get("spans", [])]:
                    opath = Path(os.path.normpath(other["file_name"]))
                    if not opath.is_file() or str(opath).startswith("/"):
                        continue
                    osrc = opath.read_bytes()
                    onode = PARSER.parse(osrc).root_node.descendant_for_byte_range(other["byte_start"], other["byte_end"])
                    item = onode
                    while item is not None and item.type not in ("struct_item", "function_item", "function_signature_item", "let_declaration", "field_declaration", "const_item", "static_item", "enum_variant"):
                        item = item.parent
                    if item is None:
                        continue
                    scopes = [item]
                    if item.type in ("function_item", "function_signature_item"):
                        # The signature, not the body.
                        scopes = [c for c in (item.child_by_field_name("parameters"), item.child_by_field_name("return_type")) if c is not None]
                    for n in (x for scope in scopes for x in walk(scope)):
                        inner = guard_inner(n)
                        if inner is not None and type_head(inner.text.decode()) == head and (opath, n.start_byte) not in seen and not in_guard_definition(n):
                            seen.add((opath, n.start_byte))
                            edits.setdefault(opath, []).append((n.start_byte, n.end_byte, osrc[inner.start_byte:inner.end_byte].decode()))
                            done = True
                    if done:
                        break
            elif code == "E0308" and re.search(r"expected `[^`]*\b(?:LinearGuard|Guarded|Scoped|Guard|Covariant|Owner)\b", span.get("label") or ""):
                # A struct literal's field or `self.field = ..`, the field still typed as a guard.
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                target = None
                walker = node
                while walker is not None and walker.type not in ("field_initializer", "shorthand_field_initializer", "assignment_expression", "function_item"):
                    walker = walker.parent
                if walker is not None and walker.type in ("field_initializer", "shorthand_field_initializer"):
                    lit = walker.parent.parent if walker.parent is not None else None
                    name = walker.child_by_field_name("field") if walker.type == "field_initializer" else walker.named_children[0]
                    if lit is not None and lit.type == "struct_expression" and name is not None:
                        target = (lit.child_by_field_name("name").text.decode().split("::")[-1].split("<")[0], name.text.decode())
                elif walker is not None and walker.type == "assignment_expression":
                    left = walker.child_by_field_name("left")
                    if left.type == "field_expression" and left.child_by_field_name("value").text == b"self":
                        impl = walker
                        while impl is not None and impl.type != "impl_item":
                            impl = impl.parent
                        if impl is not None:
                            target = (impl.child_by_field_name("type").text.decode().split("<")[0].split("::")[-1], left.child_by_field_name("field").text.decode())
                if target is not None and target[0] == "Self":
                    impl = walker
                    while impl is not None and impl.type != "impl_item":
                        impl = impl.parent
                    target = (impl.child_by_field_name("type").text.decode().split("<")[0].split("::")[-1], target[1]) if impl is not None else None
                hit = struct_field_type(path, *target) if target is not None else None
                if hit is not None:
                    f, ty, fsrc = hit
                    for n in walk(ty):
                        inner = guard_inner(n)
                        if inner is not None and (f, n.start_byte) not in seen:
                            seen.add((f, n.start_byte))
                            edits.setdefault(f, []).append((n.start_byte, n.end_byte, fsrc[inner.start_byte:inner.end_byte].decode()))
                            break
            elif code == "E0308" and re.search(r"expected `[^`]*Global[^`]*`, found `[^`]*Alloc", span.get("label") or "") :
                # `X::new_in(alloc)` / `X::with_capacity_in(n, alloc)` of a global-heap container.
                call = innermost_call(source, span["byte_start"], span["byte_end"], args=True)
                fn = call and call.child_by_field_name("function")
                args = call and call.child_by_field_name("arguments")
                name = fn.text.decode().split("::")[-1] if fn is not None else ""
                if name in ("new_in", "with_capacity_in") and (path, call.start_byte) not in seen:
                    seen.add((path, call.start_byte))
                    head = fn.text.decode()[:-len(name)]
                    keep = ", ".join(source[a.start_byte:a.end_byte].decode() for a in args.named_children[:-1])
                    edits.setdefault(path, []).append((call.start_byte, call.end_byte, f"{head}{name[:-3]}({keep})"))
            elif code == "E0308" and re.search(r"expected `&(?:mut )?[^`\[]*`, found `&(?:mut )?(?:\[[^`]*\]|str)`", span.get("label") or "") \
                    and re.match(rb"&(?:mut )?\*", source[span["byte_start"]:span["byte_end"]]):
                # `&mut *v` of a former guard: `*v` is now the slice.
                star = source.index(b"*", span["byte_start"])
                if (path, star) not in seen:
                    seen.add((path, star))
                    edits.setdefault(path, []).append((star, star + 1, ""))
            elif code == "E0308" and re.search(r"found `\(", span.get("label") or "") :
                # `let (value, _) = value;` of a former `(value, alloc)` pair.
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                parts = [c for c in node.children if c.type not in ("(", ")", ",")] if node is not None else []
                if node is not None and node.type == "tuple_pattern" and len(parts) == 2 \
                        and parts[1].text in (b"_", b"_alloc", b"alloc") and (path, node.start_byte) not in seen:
                    seen.add((path, node.start_byte))
                    first = parts[0]
                    edits.setdefault(path, []).append((node.start_byte, node.end_byte, source[first.start_byte:first.end_byte].decode()))
            elif code == "E0614":
                # `*g` of a former guard.
                node = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
                while node is not None and not (node.type == "unary_expression" and node.text.startswith(b"*")):
                    node = node.parent
                if node is not None and (path, node.start_byte) not in seen:
                    seen.add((path, node.start_byte))
                    edits.setdefault(path, []).append((node.start_byte, node.start_byte + 1, ""))
                elif source[span["byte_start"]:span["byte_end"]].startswith(b"*") \
                        and (path, span["byte_start"]) not in seen:
                    # Macro token trees do not expose unary_expression nodes to tree-sitter,
                    # but rustc identifies the exact rejected dereference token.
                    seen.add((path, span["byte_start"]))
                    edits.setdefault(path, []).append((span["byte_start"], span["byte_start"] + 1, ""))
            continue
        if not msg or msg.get("level") != "error" or code != "E0599":
            continue
        text = msg.get("message", "")
        named = re.match(r"(?:no method named `(\w+)` found|the method `(\w+)` exists for .* but its trait bounds were not satisfied)", text)
        method = named and (named[1] or named[2])
        if method not in TEARDOWN + UNWRAP:
            continue
        span = next((sp for sp in msg["spans"] if sp.get("is_primary")), None)
        if span is None:
            continue
        # A teardown impl made by a macro over a field that now frees itself: the type frees
        # itself too, so the invocation goes (`impl_field_drop!([..] BitCol, tags);`).
        expansion = span.get("expansion")
        while expansion is not None and not re.match(r"impl_\w*drop\w*!", expansion.get("macro_decl_name", "")):
            expansion = expansion["span"].get("expansion")
        if expansion is not None and method == "drop_with":
            site = expansion["span"]
            path = Path(os.path.normpath(site["file_name"]))
            source = path.read_bytes()
            end = site["byte_end"]
            while source[end:end + 1] in (b";", b"\n"):
                end += 1
            if (path, site["byte_start"]) not in seen:
                seen.add((path, site["byte_start"]))
                edits.setdefault(path, []).append((site["byte_start"], end, ""))
            continue
        if span.get("expansion") or not span_fresh(span):
            continue
        path = Path(os.path.normpath(span["file_name"]))
        if (path, span["byte_start"]) in seen:
            continue
        seen.add((path, span["byte_start"]))
        source = path.read_bytes()
        if source[span["byte_start"]:span["byte_end"]] != method.encode():
            continue
        call = innermost_call(source, span["byte_start"], span["byte_end"])
        fn = call and call.child_by_field_name("function")
        if fn is None or fn.type != "field_expression" or fn.child_by_field_name("field").text != method.encode():
            continue
        recv = fn.child_by_field_name("value")
        recv_text = source[recv.start_byte:recv.end_byte].decode()
        out = recv_text if method in UNWRAP else f"drop({recv_text})"
        edits.setdefault(path, []).append((call.start_byte, call.end_byte, out))
    return edits


def own_infallible_edits(diagnostics):
    """{path: [(start, end, text)]}: calls of the fallible one-element compat methods deleted
    from `VecCompat`/`StringCompat` (E0599), made infallible std calls (`INFALLIBLE`), per
    docs/plan/design/allocator-model.md: growth by one element aborts on OOM like std. The
    consumer of the result goes with it — `?`, `.map_err(..)?`, `.expect(..)`, `let _ =`, and an
    `if let Err(..)` / `.is_err()` guard without `else` — and any other use keeps its type as
    `Ok(x.push(v))`."""
    edits, seen = {}, set()
    for line in diagnostics.read_text().splitlines():
        if not line.startswith("{"):
            continue
        record = json.loads(line)
        msg = record.get("message") if record.get("reason") == "compiler-message" else None
        if msg and msg.get("level") == "error" and (msg.get("code") or {}).get("code") == "E0277" \
                and any("cannot be applied to type `()`" in (sp.get("label") or "") for sp in msg["spans"]):
            # The span sits in the `?` desugaring's expansion, but names the real source.
            span = next((sp for sp in msg["spans"] if sp.get("is_primary")), None)
            if span is None or not span_fresh(span):
                continue
            path = Path(os.path.normpath(span["file_name"]))
            source = path.read_bytes()
            tried = PARSER.parse(source).root_node.descendant_for_byte_range(span["byte_start"], span["byte_end"])
            while tried is not None and tried.type != "try_expression":
                tried = tried.parent
            if tried is not None and (path, tried.start_byte) not in seen:
                seen.add((path, tried.start_byte))
                inner = tried.named_children[0]
                edits.setdefault(path, []).append((tried.start_byte, tried.end_byte, source[inner.start_byte:inner.end_byte].decode()))
            continue
        code = (msg.get("code") or {}).get("code") if msg else None
        if not msg or msg.get("level") != "error" or code not in ("E0599", "E0658"):
            continue
        # A B-tree's `try_insert` left the compat trait: std's unstable inherent one answers (E0658).
        named = re.match(r"no method named `(\w+)` found", msg.get("message", "")) if code == "E0599" \
            else re.match(r"use of unstable library feature `map_try_(insert)`", msg.get("message", ""))
        if named is not None and code == "E0658":
            named = ["", "try_insert"]
        span = next((s for s in msg["spans"] if s.get("is_primary")), None)
        if named is None or named[1] not in INFALLIBLE or span is None or span.get("expansion") or not span_fresh(span):
            continue
        path = Path(os.path.normpath(span["file_name"]))
        if (path, span["byte_start"]) in seen:
            continue
        seen.add((path, span["byte_start"]))
        source = path.read_bytes()
        if source[span["byte_start"]:span["byte_end"]] != named[1].encode():
            continue
        call = innermost_call(source, span["byte_start"], span["byte_end"])
        fn = call and call.child_by_field_name("function")
        if fn is None or fn.type != "field_expression" or fn.child_by_field_name("field").text != named[1].encode():
            continue
        recv, args = fn.child_by_field_name("value"), call.child_by_field_name("arguments")
        plain = f"{source[recv.start_byte:recv.end_byte].decode()}.{INFALLIBLE[named[1]]}{source[args.start_byte:args.end_byte].decode()}"
        edits.setdefault(path, []).append(infallible_site(call, source, plain))
    return edits


def infallible_site(call, source, plain, fallback=True):
    """The (start, end, text) replacing `call`, a Result-valued expression that can no longer
    fail, and the consumer of its result by `plain`; with `fallback`, any other use keeps its
    type as `Ok(plain)` (else None)."""
    node = call
    # ( .. ) and { .. } around it alone
    while node.parent is not None and (node.parent.type == "parenthesized_expression" or (node.parent.type == "block" and len(node.parent.named_children) == 1 and node.parent.parent is not None and node.parent.parent.type not in ("function_item", "closure_expression"))):
        node = node.parent
    base = node
    # x.try_push(v).map_err(..) / .expect(..) / .unwrap() / .ok()
    up = node.parent
    if up is not None and up.type == "field_expression" and up.parent is not None and up.parent.type == "call_expression":
        method = source[up.child_by_field_name("field").start_byte:up.child_by_field_name("field").end_byte].decode()
        if method in DISCARDING:
            node = up.parent
    tried = node.parent is not None and node.parent.type == "try_expression"
    outer = node.parent if tried else node
    holder = outer.parent
    if holder is not None and holder.type == "expression_statement" and (tried or node is not base):
        return outer.start_byte, outer.end_byte, plain
    # `x.try_insert(v)?` in any other place: its value is the plain call's.
    if tried:
        return outer.start_byte, outer.end_byte, plain
    if holder is not None and holder.type == "match_arm" and tried:
        return outer.start_byte, outer.end_byte, plain
    if node is base and holder is not None and holder.type == "let_declaration":
        pattern = holder.child_by_field_name("pattern")
        text = source[pattern.start_byte:pattern.end_byte] if pattern is not None else b""
        if text == b"_" and holder.child_by_field_name("type") is None:
            return holder.start_byte, holder.end_byte, plain + ";"
        if text in (b"Ok(())", b"Ok(_)") and holder.child_by_field_name("alternative") is not None:
            return holder.start_byte, holder.end_byte, plain + ";"
    guard = None
    if node is base and holder is not None and holder.type == "let_condition":
        pattern = holder.child_by_field_name("pattern")
        if pattern is not None and source[pattern.start_byte:pattern.end_byte].startswith(b"Err("):
            guard = holder.parent
    up = base.parent
    if node is base and up is not None and up.type == "field_expression" and up.parent is not None and up.parent.type == "call_expression":
        if source[up.child_by_field_name("field").start_byte:up.child_by_field_name("field").end_byte] == b"is_err":
            test = up.parent
            if test.parent is not None and test.parent.type == "if_expression" and test.parent.child_by_field_name("condition") == test:
                guard = test.parent
    if guard is not None and guard.type == "if_expression" and guard.child_by_field_name("alternative") is None:
        if guard.parent is not None and guard.parent.type == "else_clause":
            return guard.start_byte, guard.end_byte, f"{{ {plain}; }}"
        return guard.start_byte, guard.end_byte, plain + ";"
    if not fallback:
        return None
    return call.start_byte, call.end_byte, f"Ok({plain})"


UNIT_GROWTH = {b"push", b"push_str", b"insert", b"extend"}


def held_result(node, source, inner):
    """`let pushed = Ok(x.push(v));` and the one statement after it that only inspects
    `pushed` (`if pushed.is_err() {..}`, `if let Err(..) = pushed {..}`, `pushed.map_err(..)?;`):
    edits making them `x.push(v);`, else None."""
    let = node
    while let.parent is not None and (let.parent.type == "parenthesized_expression" or (let.parent.type == "block" and len(let.parent.named_children) == 1)):
        let = let.parent
    let = let.parent
    if let is None or let.type != "let_declaration" or let.child_by_field_name("alternative") is not None:
        return None
    pattern = let.child_by_field_name("pattern")
    if pattern is None or pattern.type != "identifier":
        return None
    name = source[pattern.start_byte:pattern.end_byte].decode()
    after = let.next_named_sibling
    if after is not None and after.type == "expression_statement" and after.named_child_count == 1:
        after_expr = after.named_children[0]
    else:
        after_expr = after
    if after_expr is None:
        return None
    text = source[after_expr.start_byte:after_expr.end_byte].decode()
    word = re.compile(rf"\b{re.escape(name)}\b")
    rest = source[after.end_byte:let.parent.end_byte].decode() if let.parent is not None else ""
    if word.search(rest):
        return None
    ok = False
    if after_expr.type == "if_expression" and after_expr.child_by_field_name("alternative") is None:
        cond = after_expr.child_by_field_name("condition")
        cond_text = source[cond.start_byte:cond.end_byte].decode()
        ok = cond_text == f"{name}.is_err()" or (cond.type == "let_condition" and cond_text.startswith("let Err(") and cond_text.endswith(f"= {name}"))
    elif after_expr.type == "try_expression":
        ok = re.fullmatch(rf"{re.escape(name)}\s*\.\s*map_err\(.*\)\?", text, re.S) is not None
    if not ok:
        return None
    start, end = after.start_byte, after.end_byte
    head = source.rfind(b"\n", 0, start)
    if source[head + 1:start].strip() == b"" and head < let.end_byte + len(source[let.end_byte:start]) and source[end:end + 1] in (b"\n", b"\r"):
        start, end = head, end
    return [(let.start_byte, let.end_byte, inner + ";"), (start, end, "")]


def own_okunit(source):
    """`Ok(x.push(v))` (left by own-infallible) whose consumer discards the result: the same
    shapes as `infallible_site`, so `Ok(x.push(v)).map_err(..)?;` → `x.push(v);`."""
    edits = []
    for node in walk(PARSER.parse(source).root_node):
        if node.type != "call_expression" or source[node.child_by_field_name("function").start_byte:node.child_by_field_name("function").end_byte] not in (b"Ok", b"Ok::<(), core::convert::Infallible>"):
            continue
        args = [a for a in node.child_by_field_name("arguments").named_children if "comment" not in a.type]
        if len(args) != 1 or args[0].type != "call_expression":
            continue
        fn = args[0].child_by_field_name("function")
        if fn.type != "field_expression" or source[fn.child_by_field_name("field").start_byte:fn.child_by_field_name("field").end_byte] not in UNIT_GROWTH:
            continue
        site = infallible_site(node, source, source[args[0].start_byte:args[0].end_byte].decode(), fallback=False)
        if site is not None:
            edits.append(site)
            continue
        inner = source[args[0].start_byte:args[0].end_byte].decode()
        if node.parent is not None and node.parent.type == "try_expression":
            edits.append((node.parent.start_byte, node.parent.end_byte, inner))
            continue
        arg = node
        while arg.parent is not None and (arg.parent.type == "parenthesized_expression" or (arg.parent.type == "block" and len(arg.parent.named_children) == 1)):
            arg = arg.parent
        if arg is not node and (arg.parent is None or arg.parent.type != "arguments"):
            arg = node
        if arg.parent is not None and arg.parent.type == "arguments":
            call = arg.parent.parent
            callee = source[call.child_by_field_name("function").start_byte:call.child_by_field_name("function").end_byte].decode()
            stmt = call.parent
            if callee.split("::")[-1] in ("ok", "must_ok", "must") and stmt is not None and stmt.type == "expression_statement":
                edits.append((stmt.start_byte, stmt.end_byte, inner + ";"))
            elif arg is node and source[node.child_by_field_name("function").start_byte:node.child_by_field_name("function").end_byte] == b"Ok":
                edits.append((node.start_byte, node.end_byte, f"Ok::<(), core::convert::Infallible>({inner})"))
            continue
        # A `let`-bound closure only (its callers' `?` then goes, via own-infallible); a
        # closure passed straight to a callee keeps the Result type that callee asks for.
        body = node.parent
        closure = body.parent if body is not None and body.type == "block" and len(body.named_children) == 1 else body
        if closure is not None and closure.type == "closure_expression" and closure.parent is not None and closure.parent.type == "let_declaration" \
                and closure.child_by_field_name("return_type") is None:
            target = body if body.type == "block" else node
            edits.append((target.start_byte, target.end_byte, inner))
            continue
        held = held_result(node, source, inner)
        if held is not None:
            edits.extend(held)
            continue
        wrapped = node
        while wrapped.parent is not None and (wrapped.parent.type == "parenthesized_expression" or (wrapped.parent.type == "block" and len(wrapped.parent.named_children) == 1 and wrapped.parent.parent is not None and wrapped.parent.parent.type not in ("function_item", "closure_expression"))):
            wrapped = wrapped.parent
        up = wrapped.parent
        if up is None or up.type != "field_expression" or up.parent is None or up.parent.type != "call_expression":
            continue
        method = source[up.child_by_field_name("field").start_byte:up.child_by_field_name("field").end_byte]
        if method == b"map_err":
            # `Ok(..).map_err(f)` maps nothing: the error type comes from the context instead.
            edits.append((up.parent.start_byte, up.parent.end_byte, f"Ok({inner})"))
        elif method == b"is_err":
            edits.append((up.parent.start_byte, up.parent.end_byte, f"({{ {inner}; false }})"))
        elif method in (b"expect", b"unwrap"):
            edits.append((up.parent.start_byte, up.parent.end_byte, inner))
        elif method == b"is_ok":
            edits.append((up.parent.start_byte, up.parent.end_byte, f"({{ {inner}; true }})"))
    kept, cursor = [], -1
    for edit in sorted(edits):
        if edit[0] >= cursor:
            kept.append(edit)
            cursor = edit[1]
    return apply_edits(source, kept), []


def _param_name(param, source):
    pattern = param.child_by_field_name("pattern")
    if pattern is not None and pattern.type == "mut_pattern":
        pattern = pattern.named_children[0] if pattern.named_child_count else None
    if pattern is None or pattern.type != "identifier":
        return None
    return source[pattern.start_byte:pattern.end_byte].decode()


def _param_span(param, source):
    """Bytes removing `param` and its comma, as `unparam_site` does."""
    nxt, prev = param.next_sibling, param.prev_sibling
    after_comma = prev is not None and prev.type == ","
    if nxt is not None and nxt.type == ",":
        end = nxt.end_byte
        while end < len(source) and source[end:end + 1] in b" \t\r\n":
            end += 1
        if source[end:end + 1] != b")":
            return param.start_byte, end
        return (prev.start_byte if after_comma else param.start_byte), nxt.end_byte
    return (prev.start_byte if after_comma else param.start_byte), param.end_byte


def own_traitparam(files):
    """{path: [(start, end, "")]}: allocator parameters of trait methods that no implementation
    in `files` uses. A (trait, method, position) qualifies when the trait is declared exactly
    once among `files`, the declared parameter is allocator-typed, and the parameter's name
    appears in no impl's body nor in the default body. Callers then fail with E0061, which
    own-diags answers."""
    trees = {}
    decls, impls = {}, {}
    for path in files:
        source = path.read_bytes()
        if b"fn " not in source:
            continue
        root = PARSER.parse(source).root_node
        trees[path] = source
        for node in walk(root):
            if node.type == "trait_item":
                name = source[node.child_by_field_name("name").start_byte:node.child_by_field_name("name").end_byte].decode()
                for item in node.child_by_field_name("body").named_children:
                    if item.type in ("function_signature_item", "function_item"):
                        method = item.child_by_field_name("name").text.decode()
                        decls.setdefault((name, method), []).append((path, item))
            elif node.type == "impl_item" and node.child_by_field_name("trait") is not None:
                trait = node.child_by_field_name("trait")
                base = trait
                while base.type in ("generic_type", "scoped_type_identifier") and base.named_child_count:
                    base = base.child_by_field_name("type") or base.child_by_field_name("name") or base.named_children[-1]
                name = source[base.start_byte:base.end_byte].decode().split("::")[-1].split("<")[0]
                body = node.child_by_field_name("body")
                if body is None:
                    continue
                for item in body.named_children:
                    if item.type == "function_item":
                        method = item.child_by_field_name("name").text.decode()
                        impls.setdefault((name, method), []).append((path, item))
    edits = {}
    for key, found in decls.items():
        if len(found) != 1 or key not in impls:
            continue
        decl_path, decl = found[0]
        decl_source = trees[decl_path]
        params = [p for p in decl.child_by_field_name("parameters").named_children if p.type in ("parameter", "self_parameter")]
        for index, param in enumerate(params):
            if param.type != "parameter":
                continue
            kind = param.child_by_field_name("type")
            if kind is None or not ALLOC_TYPE.search(decl_source[kind.start_byte:kind.end_byte].decode()):
                continue
            sites = [(decl_path, decl)] + impls[key]
            removals, ok = [], True
            for path, item in sites:
                source = trees[path]
                ps = [p for p in item.child_by_field_name("parameters").named_children if p.type in ("parameter", "self_parameter")]
                if len(ps) != len(params):
                    ok = False
                    break
                name = _param_name(ps[index], source)
                body = item.child_by_field_name("body")
                if body is not None:
                    if name is None or (not name.startswith("_") and re.search(rf"\b{re.escape(name)}\b", source[body.start_byte:body.end_byte].decode())):
                        ok = False
                        break
                removals.append((path, _param_span(ps[index], source)))
            if not ok:
                continue
            for path, (start, end) in removals:
                edits.setdefault(path, []).append((start, end, ""))
            break  # one parameter per method per pass: spans of a second would overlap
    return edits


def own_refallible(source):
    """Restore the refusal own-diags lost: `Ok::<_, AllocFailure>(T::with_capacity(n))` and its
    `from_iter(repeat_n(..))`, `<[_]>::to_vec(..)` and string forms become the fallible
    `cap::TryAlloc::try_reserved`, `try_from_elem`, `try_to_vec` and `try_to_owned`."""
    edits = []
    for node in walk(PARSER.parse(source).root_node):
        if node.type != "call_expression":
            continue
        fn = node.child_by_field_name("function")
        marker = fn is not None and MARKER.fullmatch(fn.text)
        if not marker:
            continue
        root = marker[1].decode() + "cap::"
        args = [c for c in node.child_by_field_name("arguments").named_children if c.type not in COMMENTS]
        if len(args) != 1 or args[0].type != "call_expression":
            continue
        inner = args[0]
        ifn = inner.child_by_field_name("function").text.decode()
        iargs = [c for c in inner.child_by_field_name("arguments").named_children if c.type not in COMMENTS]
        text = lambda n: source[n.start_byte:n.end_byte].decode()
        new = None
        if ifn.endswith("::with_capacity") and len(iargs) == 1:
            ty = ifn[: -len("::with_capacity")]
            if "<" not in ty and "String" not in ty.rsplit("::", 1)[-1]:
                ty += "<_>"
            new = f"<{ty} as {root}TryAlloc>::try_reserved({text(iargs[0])})"
        elif ifn.endswith("::from_iter") and len(iargs) == 1 and iargs[0].type == "call_expression":
            rep = iargs[0]
            rargs = [c for c in rep.child_by_field_name("arguments").named_children if c.type not in COMMENTS]
            if rep.child_by_field_name("function").text.endswith(b"repeat_n") and len(rargs) == 2:
                new = f"{root}try_from_elem({text(rargs[0])}, {text(rargs[1])})"
        elif ifn == "<[_]>::to_vec" and len(iargs) == 1:
            new = f"{root}try_to_vec({text(iargs[0])})"
        elif (ifn == "str::to_owned" or re.fullmatch(r"(?:[\w:]+::)?\w*String::from", ifn)) and len(iargs) == 1:
            new = f"{root}try_to_owned({text(iargs[0])})"
        if new is not None:
            edits.append((node.start_byte, node.end_byte, new))
    return apply_edits(source, edits), []


RULES = {"retire-edition-strings": retire_edition_strings, "drop-edition-tests": drop_edition_tests, "retired-calls": None, "fold-false": fold_false, "using-params": using_params, "with-scopes": with_scopes, "alloc-args": alloc_args, "rustc-args": None, "register-tool": register_tool, "inline-alloc": inline_alloc, "unwrap-blocks": unwrap_blocks, "parse-semis": parse_semis, "strip-pure": strip_pure, "with-restore": None, "own-diags": None, "own-refallible": own_refallible, "own-unparam": None, "own-std": None, "own-infallible": None, "own-okunit": own_okunit, "own-traitparam": None, "own-teardown": None}


def rust_files(paths):
    for name in paths:
        path = Path(name)
        if path.is_dir():
            yield from sorted(p for p in path.rglob("*.rs") if "target" not in p.parts)
        else:
            yield path


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("rule", choices=sorted(RULES))
    ap.add_argument("--apply", action="store_true", help="write files instead of printing a diff")
    ap.add_argument("--files-from", type=Path, help="NUL-separated path list (e.g. from `git ls-files -z`)")
    ap.add_argument("--base", default="HEAD",
                    help="revision with the Blaze Rust++ source that `with` scopes are read from")
    ap.add_argument("paths", nargs="*")
    args = ap.parse_args()
    global BASE
    BASE = args.base
    names = list(args.paths)
    if args.files_from:
        names += [n for n in args.files_from.read_bytes().decode().split("\0") if n]
    if not names:
        ap.error("no paths given")
    if args.rule in ("rustc-args", "retired-calls", "own-diags", "own-unparam", "own-std", "own-infallible", "own-teardown"):
        total = 0
        for diag in names:
            found = {"rustc-args": rustc_edits, "retired-calls": retired_edits, "own-diags": own_edits, "own-unparam": own_unparam_edits, "own-std": own_std_edits, "own-infallible": own_infallible_edits, "own-teardown": own_teardown_edits}[args.rule](Path(diag))
            for path, path_edits in found.items():
                source = path.read_bytes()
                # Two diagnostics may touch one span (two names of one list); the later edit
                # waits for the next `cargo check` round, which reports it against the new text.
                kept, cursor = [], -1
                for edit in sorted(set(path_edits)):
                    if edit[0] >= cursor:
                        kept.append(edit)
                        cursor = edit[1]
                path_edits = kept
                rewritten = apply_edits(source, path_edits)
                total += len(path_edits)
                if args.apply:
                    path.write_bytes(rewritten)
                else:
                    sys.stdout.buffer.writelines(difflib.diff_bytes(
                        difflib.unified_diff, source.splitlines(keepends=True),
                        rewritten.splitlines(keepends=True), f"a/{path}".encode(), f"b/{path}".encode()))
        print(f"{args.rule}: {total} edits {'applied' if args.apply else 'proposed'}", file=sys.stderr)
        return
    files = list(rust_files(names))
    if args.rule == "own-traitparam":
        total = 0
        for path, path_edits in own_traitparam(files).items():
            source = path.read_bytes()
            rewritten = apply_edits(source, sorted(set(path_edits)))
            total += len(path_edits)
            if args.apply:
                path.write_bytes(rewritten)
            else:
                sys.stdout.buffer.writelines(difflib.diff_bytes(
                    difflib.unified_diff, source.splitlines(keepends=True),
                    rewritten.splitlines(keepends=True), f"a/{path}".encode(), f"b/{path}".encode()))
        print(f"{args.rule}: {total} edits {'applied' if args.apply else 'proposed'}", file=sys.stderr)
        return
    rule = RULES[args.rule]
    if args.rule == "with-restore":
        rule = None
    if args.rule == "alloc-args":
        index, external = build_index(files), external_names(Path.cwd())
        rule = lambda source: alloc_args(source, index, external)
    changed = flagged = 0
    for path in files:
        source = path.read_bytes()
        rewritten, problems = with_restore(source, path) if args.rule == "with-restore" else rule(source)
        for offset, why in problems:
            print(f"{path}:{source.count(b'\n', 0, offset) + 1}: {args.rule}: {why}", file=sys.stderr)
        flagged += len(problems)
        if rewritten == source:
            continue
        changed += 1
        if args.apply:
            path.write_bytes(rewritten)
            continue
        for line in difflib.diff_bytes(
            difflib.unified_diff, source.splitlines(keepends=True), rewritten.splitlines(keepends=True),
            f"a/{path}".encode(), f"b/{path}".encode(),
        ):
            sys.stdout.buffer.write(line if line.endswith(b"\n") else line + b"\n\\ No newline at end of file\n")
    print(f"{args.rule}: {changed} files {'rewritten' if args.apply else 'would change'}, {flagged} sites flagged",
          file=sys.stderr)


if __name__ == "__main__":
    main()
