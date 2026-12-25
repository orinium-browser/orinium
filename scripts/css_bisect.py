#!/usr/bin/env python3
"""Find the minimal set of CSS rules that reproduces a page's layout.

The page is rendered through a layout dump command twice: once with every
stylesheet inlined (the reference), and once per candidate subset of rules.
A subset "reproduces" the reference while its dump still matches it within
``--tolerance`` (or while ``--predicate`` says so), and delta debugging shrinks
the set until no rule can be dropped.

    python3 scripts/css_bisect.py \\
        --html https://example.test/ \\
        --dump-cmd './target/debug/examples/tests dump_layout_geometry {html_url} {width} {height}' \\
        --cwd . --tolerance 1 --jobs 8

    # only bisect main.css, compare just the .row subtree
    python3 scripts/css_bisect.py --html https://example.test/ --pool main.css \\
        --selector '.row' --jobs 4

    # treat a vanished node (a structural break) as the reproduced symptom
    python3 scripts/css_bisect.py --html page.html --base-url https://example.test/ \\
        --predicate 'missing or mismatches' --jobs 4

Results are cached under ``--cache-dir`` (keyed by the rule set *and* the whole
configuration), so a repeated bisection costs almost nothing.

The predicate must be monotone: dropping more rules must not turn a reproduction
back into a match. ``--reproduce same`` (the default) is monotone by
construction; custom predicates such as "this node is missing" usually are,
while "the dump differs from a correct page" is not, so use that direction with
care.

Variant HTML and dumps stay inside ``--cache-dir``. Only the Python standard
library is used.
"""

import argparse
import concurrent.futures
import hashlib
import json
import os
import re
import shlex
import subprocess
import sys
import time
import urllib.parse
import urllib.request

# =========================
# Stylesheet model
# =========================


def split_rules(css):
    """Split a stylesheet into top-level rules, preserving their text."""
    rules = []
    depth = 0
    start = 0
    i = 0
    in_str = None
    while i < len(css):
        c = css[i]
        if in_str:
            if c == "\\":
                i += 2
                continue
            if c == in_str:
                in_str = None
        elif c in "\"'":
            in_str = c
        elif c == "/" and css.startswith("/*", i):
            j = css.find("*/", i + 2)
            i = (j + 2) if j >= 0 else len(css)
            continue
        elif c == "{":
            depth += 1
        elif c == "}":
            depth -= 1
            if depth == 0:
                rules.append(css[start : i + 1])
                start = i + 1
        i += 1
    if css[start:].strip():
        rules.append(css[start:])
    return rules


LAYER_OPEN = re.compile(r"\s*@layer\s+[a-zA-Z0-9_.\-]+\s*\{")


def peel_layers(css, max_layers):
    """Strip up to ``max_layers`` wrapping ``@layer`` blocks.

    Returns ``(prefix, inner, suffix, layers)``; ``prefix + inner + suffix``
    rebuilds the sheet, and the inner rules stay addressable so a subset can be
    written back inside the same layer.
    """
    prefix = ""
    suffix = ""
    layers = []
    rest = css
    for _ in range(max_layers):
        match = LAYER_OPEN.match(rest)
        if not match:
            break
        close = rest.rstrip().rfind("}")
        if close < match.end():
            break
        layers.append(rest[match.start() : match.end()].strip())
        prefix += rest[: match.end()]
        suffix = rest[close:] + suffix
        rest = rest[match.end() : close]
    return prefix, rest, suffix, layers


class Sheet:
    """One stylesheet, split into rules that can be kept or dropped."""

    def __init__(self, index, href, css, pool, max_layers):
        self.index = index
        self.href = href
        self.prefix, inner, self.suffix, self.layers = peel_layers(css, max_layers)
        self.rules = split_rules(inner)
        self.pool = pool

    def rebuild(self, kept_local=None):
        # `None` means "every rule"; an empty set means "no rule at all".
        local = range(len(self.rules)) if kept_local is None else kept_local
        body = "".join(self.rules[i] for i in sorted(local))
        return self.prefix + body + self.suffix

    def rule_ids(self):
        return [(self.index, i) for i in range(len(self.rules))]

    def label(self):
        layer = " in " + self.layers[0].rstrip(" {").strip() if self.layers else ""
        return self.href + layer


LINK_TAG = re.compile(r"<link\b[^>]*>", re.IGNORECASE)


def is_stylesheet_tag(tag):
    return re.search(r"""\brel\s*=\s*["']?[^"']*\bstylesheet\b""", tag, re.IGNORECASE) is not None


def href_of(tag):
    match = re.search(r"""\bhref\s*=\s*("([^"]*)"|'([^']*)'|([^\s>]+))""", tag, re.IGNORECASE)
    if not match:
        return None
    return next(group for group in match.groups()[1:] if group is not None)


def style_tag(css):
    return "<style>" + css.replace("</style>", "<\\/style>") + "</style>"


# =========================
# Inputs
# =========================

# Bump when a change alters the variant HTML or the dump parsing: cached
# results from an older build must not be reused.
CACHE_VERSION = 1

_SOURCES = {}


def fetch(url, cache_dir):
    """Fetch a URL once per run, keeping the body on disk for later runs."""
    if url in _SOURCES:
        return _SOURCES[url]
    key = hashlib.sha256(url.encode()).hexdigest()[:32]
    path = os.path.join(cache_dir, "sources", key)
    if os.path.exists(path):
        with open(path, encoding="utf-8", errors="replace") as handle:
            body = handle.read()
    else:
        with urllib.request.urlopen(url, timeout=60) as response:
            body = response.read().decode("utf-8", "replace")
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as handle:
            handle.write(body)
    _SOURCES[url] = body
    return body


def read_html(spec, cache_dir):
    """Return ``(html, page_url)`` for a URL or a local file."""
    if re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*://", spec):
        return fetch(spec, cache_dir), spec
    with open(spec, encoding="utf-8", errors="replace") as handle:
        return handle.read(), None


def resolve(url, base):
    if re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*://", url):
        return url
    if url.startswith("//"):
        return "https:" + url
    if base is None:
        raise SystemExit(f"relative stylesheet {url!r} needs --base-url")
    return urllib.parse.urljoin(base, url)


# =========================
# Dumps
# =========================

RECT = re.compile(
    r"border_box: Rect \{ x: (-?[\d.]+), y: (-?[\d.]+), "
    r"width: (-?[\d.]+), height: (-?[\d.]+) \}"
)
ABS_ORIGIN = re.compile(r"absolute border origin=\((-?[\d.]+), (-?[\d.]+)\)")
DOM_PREFIX = re.compile(r"^\[dom:\d+\]\s*")


def strip_indent(line):
    """Remove the dump's tree decoration, leaving the payload of a line."""
    text = line.rstrip("\n")
    while True:
        stripped = text.lstrip()
        if stripped.startswith("|   "):
            text = stripped[4:]
        elif stripped.startswith("|-- "):
            text = stripped[4:]
        elif stripped.startswith("|"):
            text = stripped[1:]
        else:
            return stripped


def parse_dump(text):
    """Parse a layout dump into ``[{label, tag, x, y, w, h}]`` in document order."""
    nodes = []
    current = None
    for line in text.splitlines():
        payload = strip_indent(line)
        if not payload:
            continue
        if payload.startswith("["):
            current = {"label": payload.strip(), "rect": None, "origin": None}
            nodes.append(current)
            continue
        if current is None:
            continue
        match = RECT.search(payload)
        if match and current["rect"] is None:
            current["rect"] = tuple(float(group) for group in match.groups())
            continue
        match = ABS_ORIGIN.search(payload)
        if match:
            current["origin"] = (float(match.group(1)), float(match.group(2)))

    parsed = []
    for node in nodes:
        rect = node["rect"]
        if rect is None:
            continue
        origin = node["origin"] or (rect[0], rect[1])
        parsed.append(
            {
                "label": normalize_label(node["label"]),
                "tag": tag_info(node["label"]),
                "x": origin[0],
                "y": origin[1],
                "w": rect[2],
                "h": rect[3],
            }
        )
    return parsed


def normalize_label(label):
    return re.sub(r"\s+", " ", DOM_PREFIX.sub("", label)).strip()


TAG_RE = re.compile(r"^<(?P<tag>[a-zA-Z][\w-]*)(?P<attrs>[^>]*)>")
CLASS_RE = re.compile(r"""\bclass\s*=\s*["']([^"']*)["']""")
ID_RE = re.compile(r"""\bid\s*=\s*["']([^"']*)["']""")


def tag_info(label):
    match = TAG_RE.match(DOM_PREFIX.sub("", label))
    if not match:
        return None
    classes = CLASS_RE.search(match.group("attrs"))
    ident = ID_RE.search(match.group("attrs"))
    return {
        "tag": match.group("tag").lower(),
        "class": sorted(classes.group(1).split()) if classes else [],
        "id": ident.group(1) if ident else None,
    }


def selector_matches(selector, record):
    """Match ``*``, ``tag``, ``.class``, ``#id``, ``tag.class``, lists, ``text:``."""
    if selector in (None, "", "*"):
        return True
    for part in selector.split(","):
        part = part.strip()
        if not part:
            continue
        if part.startswith("text:"):
            if part[5:].strip().strip("\"'") in record["label"]:
                return True
            continue
        info = record["tag"]
        if info is None:
            continue
        name, _, rest = part.partition("#")
        ident = rest or None
        name, _, classes = name.partition(".")
        if name and name.lower() != info["tag"]:
            continue
        if ident and ident != info["id"]:
            continue
        if any(cls not in info["class"] for cls in classes.split(".") if cls):
            continue
        return True
    return False


def compare(full, reduced, selector=None):
    """Return ``(max_diff, mismatches, missing, extra)`` for two dumps."""
    if selector:
        full = [record for record in full if selector_matches(selector, record)]
        reduced = [record for record in reduced if selector_matches(selector, record)]
    mismatches = []
    max_diff = 0.0
    for index in range(min(len(full), len(reduced))):
        left, right = full[index], reduced[index]
        if left["label"] != right["label"]:
            mismatches.append((index, left["label"], right["label"]))
        for key in ("x", "y", "w", "h"):
            delta = abs(left[key] - right[key])
            if delta > max_diff:
                max_diff = delta
    missing = [record["label"] for record in full[len(reduced) :]]
    extra = [record["label"] for record in reduced[len(full) :]]
    return max_diff, mismatches, missing, extra


# =========================
# Bisection
# =========================


class Bisector:
    def __init__(self, args, html, link_sheets, pool_sheet, page_url=None):
        self.args = args
        self.html = html
        self.page_url = page_url or args.base_url
        self.link_sheets = link_sheets
        self.pool_sheet = pool_sheet
        self.sheets = link_sheets + ([pool_sheet] if pool_sheet else [])
        self.pools = [sheet for sheet in self.sheets if sheet.pool]
        self.work = os.path.join(args.cache_dir, "variants")
        self.results = os.path.join(args.cache_dir, "results")
        os.makedirs(self.work, exist_ok=True)
        os.makedirs(self.results, exist_ok=True)
        self.reference = None
        self.signature = self._signature()
        self.dumps = 0
        self.hits = 0
        self.failures = 0

    def _signature(self):
        payload = {
            "version": CACHE_VERSION,
            "html": hashlib.sha256(self.html.encode()).hexdigest(),
            "sheets": [[sheet.href, hashlib.sha256(sheet.rebuild().encode()).hexdigest()] for sheet in self.sheets],
            "pool": [sheet.index for sheet in self.pools],
            "tolerance": self.args.tolerance,
            "mode": self.args.reproduce,
            "predicate": self.args.predicate,
            "selector": self.args.selector,
            "dump_cmd": self.args.dump_cmd,
            "width": self.args.width,
            "height": self.args.height,
        }
        return hashlib.sha256(json.dumps(payload, sort_keys=True).encode()).hexdigest()

    def all_rules(self):
        return frozenset(rule for sheet in self.pools for rule in sheet.rule_ids())

    # -- variants -----------------------------------------------------

    def variant_html(self, kept):
        kept_by_sheet = {}
        for sheet_index, rule_index in kept:
            kept_by_sheet.setdefault(sheet_index, set()).add(rule_index)
        position = -1

        def replace(match):
            nonlocal position
            position += 1
            sheet = self.link_sheets[position] if position < len(self.link_sheets) else None
            if sheet is None:
                return match.group(0)
            if sheet.pool:
                return style_tag(sheet.rebuild(kept_by_sheet.get(sheet.index, set())))
            return style_tag(sheet.rebuild())

        html = LINK_TAG.sub(
            lambda match: replace(match) if is_stylesheet_tag(match.group(0)) else match.group(0),
            self.html,
        )
        # Variants live in the cache directory, so relative asset and script
        # URLs have to keep resolving against the page they came from.
        if self.page_url and "<base " not in html.lower():
            base = f'<base href="{self.page_url}">'
            head_end = html.lower().find("</head>")
            html = html[:head_end] + base + html[head_end:] if head_end >= 0 else base + html
        if self.pool_sheet is not None:
            extra = style_tag(self.pool_sheet.rebuild(kept_by_sheet.get(self.pool_sheet.index, set())))
            head_end = html.lower().find("</head>")
            html = html[:head_end] + extra + html[head_end:] if head_end >= 0 else extra + html
        return html

    def _html_path(self, kept):
        digest = hashlib.sha256(repr(sorted(kept)).encode()).hexdigest()[:24]
        path = os.path.join(self.work, digest + ".html")
        if not os.path.exists(path):
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(self.variant_html(kept))
        return path

    # -- dump ---------------------------------------------------------

    def _command(self, html_path):
        absolute = os.path.abspath(html_path)
        values = {
            "html": absolute,
            "html_url": "file://" + absolute,
            "width": str(self.args.width),
            "height": str(self.args.height),
        }
        return [token.format(**values) for token in shlex.split(self.args.dump_cmd)]

    def dump(self, kept):
        """Run the dump command for a rule set, memoized in memory and on disk."""
        key = hashlib.sha256(json.dumps([self.signature, sorted(kept)]).encode()).hexdigest()
        cached_path = os.path.join(self.results, key + ".json")
        if not self.args.no_cache and os.path.exists(cached_path):
            try:
                with open(cached_path, encoding="utf-8") as handle:
                    self.hits += 1
                    return json.load(handle)
            except (OSError, json.JSONDecodeError):
                self.hits -= 1

        self.dumps += 1
        command = self._command(self._html_path(kept))
        completed = None
        try:
            completed = subprocess.run(
                command,
                cwd=self.args.cwd,
                capture_output=True,
                text=True,
                timeout=self.args.timeout,
            )
        except subprocess.TimeoutExpired:
            pass
        if completed is None or completed.returncode != 0:
            self.failures += 1
            payload = {
                "error": "dump failed",
                "returncode": None if completed is None else completed.returncode,
                "stderr": "" if completed is None else completed.stderr[-2000:],
            }
        else:
            payload = {"records": parse_dump(completed.stdout)}
        if not self.args.no_cache:
            # Written atomically: parallel workers share the directory and a
            # half-written result would poison later runs.
            temporary = cached_path + ".tmp"
            with open(temporary, "w", encoding="utf-8") as handle:
                json.dump(payload, handle)
            os.replace(temporary, cached_path)
        return payload

    # -- predicate ----------------------------------------------------

    def reproduces(self, kept):
        result = self.dump(kept)
        if "error" in result:
            # A page that fails to render counts as a change, never a match.
            return self.args.reproduce == "diff"
        diff, mismatches, missing, extra = compare(
            self.reference, result["records"], self.args.selector
        )
        if self.args.predicate:
            namespace = {
                "full": self.reference,
                "reduced": result["records"],
                "diff": diff,
                "mismatches": mismatches,
                "missing": missing,
                "extra": extra,
                "tolerance": self.args.tolerance,
                "len": len,
                "any": any,
                "all": all,
                "sorted": sorted,
            }
            try:
                return bool(eval(self.args.predicate, {"__builtins__": {}}, namespace))
            except Exception as exc:  # noqa: BLE001 - the predicate is user input
                raise SystemExit(f"--predicate failed: {exc}") from exc
        changed = bool(mismatches or missing or extra) or diff > self.args.tolerance
        return changed if self.args.reproduce == "diff" else not changed

    # -- search -------------------------------------------------------

    def reproduce_many(self, rule_sets):
        if len(rule_sets) <= 1 or self.args.jobs <= 1:
            return [self.reproduces(rule_set) for rule_set in rule_sets]
        with concurrent.futures.ThreadPoolExecutor(max_workers=self.args.jobs) as pool:
            futures = [pool.submit(self.reproduces, rule_set) for rule_set in rule_sets]
            return [future.result() for future in futures]

    def run(self):
        active = set(self.all_rules())
        reference = self.dump(frozenset(active))
        if "error" in reference:
            raise SystemExit("reference dump failed: " + json.dumps(reference)[:2000])
        self.reference = reference["records"]
        if not self.reference:
            raise SystemExit("reference dump produced no nodes; check --dump-cmd")

        if self.reproduces(frozenset()) and not self.args.predicate:
            print(
                "warning: the page already satisfies the predicate with no rules "
                "at all; nothing can be attributed",
                file=sys.stderr,
            )

        candidates = set(active)
        while len(candidates) > 1:
            ordered = sorted(candidates)
            half = len(ordered) // 2
            first, second = set(ordered[:half]), set(ordered[half:])
            without_first, without_second = active - first, active - second
            ok_first, ok_second = self.reproduce_many(
                [frozenset(without_first), frozenset(without_second)]
            )
            if ok_first:
                active, candidates = without_first, second
                continue
            if ok_second:
                active, candidates = without_second, first
                continue
            singles = sorted(candidates)
            results = self.reproduce_many([frozenset(active - {rule}) for rule in singles])
            dropped = next((rule for rule, ok in zip(singles, results) if ok), None)
            if dropped is None:
                break
            active.discard(dropped)
            candidates.discard(dropped)
        return sorted(active)


# =========================
# Entry point
# =========================


def build_sheets(html, page_url, args, cache_dir):
    """Return ``(link_sheets, pool_sheet_or_None)`` for the page."""
    links = [tag for tag in LINK_TAG.finditer(html) if is_stylesheet_tag(tag.group(0))]
    if not links:
        raise SystemExit("no <link rel=stylesheet> found in the page")

    external_pool = args.full_css not in (None, "", "auto")
    if external_pool and args.pool:
        raise SystemExit("pass either --full-css or --pool, not both")

    pool_index = None
    if args.pool:
        matches = [i for i, tag in enumerate(links) if args.pool in (href_of(tag.group(0)) or "")]
        if not matches:
            raise SystemExit(f"--pool {args.pool!r} matched no stylesheet")
        pool_index = matches[0]

    sheets = []
    for index, tag in enumerate(links):
        href = href_of(tag.group(0)) or ""
        css = fetch(resolve(href, page_url or args.base_url), cache_dir)
        pool = not external_pool and (pool_index is None or pool_index == index)
        sheets.append(Sheet(index, href, css, pool, args.max_layers))

    pool_sheet = None
    if external_pool:
        css = fetch(resolve(args.full_css, page_url or args.base_url), cache_dir)
        pool_sheet = Sheet(len(sheets), args.full_css, css, True, args.max_layers)
    return sheets, pool_sheet


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Delta-debug the CSS rules that reproduce a page's layout.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("--html", required=True, help="page URL or local HTML file")
    parser.add_argument(
        "--full-css",
        default=None,
        help="stylesheet holding the rules to bisect (URL or path). "
        "Default: bisect the rules of every <link rel=stylesheet> of the page.",
    )
    parser.add_argument(
        "--pool",
        default=None,
        help="bisect only the stylesheet whose href contains this text; "
        "the other stylesheets are always inlined in full",
    )
    parser.add_argument(
        "--dump-cmd",
        default="./target/debug/examples/tests dump_layout_geometry {html_url} {width} {height}",
        help="command template; {html} (path), {html_url} (file:// URL), {width} and "
        "{height} are substituted",
    )
    parser.add_argument("--cwd", default=None, help="working directory for --dump-cmd")
    parser.add_argument("--base-url", default=None, help="base for relative hrefs of a local --html")
    parser.add_argument("--width", type=float, default=1440.0, help="viewport width for the dump")
    parser.add_argument("--height", type=float, default=600.0, help="viewport height for the dump")
    parser.add_argument("--selector", default=None, help="compare only nodes matching this selector")
    parser.add_argument("--tolerance", type=float, default=1.0, help="allowed geometry drift in px")
    parser.add_argument(
        "--reproduce",
        choices=("same", "diff"),
        default="same",
        help="'same' (default): a subset reproduces while it matches the reference dump; "
        "'diff': while it differs from it, for a reference that renders correctly",
    )
    parser.add_argument(
        "--predicate",
        default=None,
        help="python expression over full, reduced, diff, mismatches, missing, extra, "
        "tolerance; truthy means the subset reproduces",
    )
    parser.add_argument("--max-layers", type=int, default=4, help="how many @layer wrappers to peel")
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 1, help="parallel dumps")
    parser.add_argument(
        "--cache-dir", default=".css-bisect-cache", help="where variants and results are kept"
    )
    parser.add_argument("--no-cache", action="store_true", help="ignore previously cached dumps")
    parser.add_argument("--timeout", type=float, default=180.0, help="seconds per dump")
    args = parser.parse_args(argv)

    cache_dir = os.path.abspath(args.cache_dir)
    os.makedirs(cache_dir, exist_ok=True)
    html, page_url = read_html(args.html, cache_dir)
    sheets, pool_sheet = build_sheets(html, page_url, args, cache_dir)
    bisector = Bisector(args, html, sheets, pool_sheet, page_url)

    started = time.monotonic()
    minimal = bisector.run()
    elapsed = time.monotonic() - started

    lookup = {rule: sheet for sheet in bisector.sheets for rule in sheet.rule_ids()}
    print(f"minimal reproducing rules: {len(minimal)}")
    for sheet_index, rule_index in minimal:
        sheet = lookup[(sheet_index, rule_index)]
        print(f"--- {sheet.label()} rule {rule_index}")
        print(sheet.rules[rule_index].strip())
    print(
        f"dumps: {bisector.dumps}, cache hits: {bisector.hits}, "
        f"failures: {bisector.failures}, elapsed: {elapsed:.1f}s",
        file=sys.stderr,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
