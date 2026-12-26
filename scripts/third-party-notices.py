#!/usr/bin/env python3
"""Writes the copyright notices and licenses of everything inside a phonehop download.

Usage: third-party-notices.py TARGET OUTPUT

It lists the crates that `cargo` builds into the program for TARGET, with every license file
they come with, then scrcpy, Rust's standard library, and for Linux the C library musl.
It stops with an error when a crate has no license file in its top folder, unless the MIT text
is enough for that crate. It cannot tell whether a crate brings every text it needs, or whether
a file only points to another one: look at the files of a new crate yourself.
"""

import html
import json
import os
import re
import subprocess
import sys

LICENSE_FILE = re.compile(r"^(licen[cs]e|copying|copyright|notice|unlicense)", re.IGNORECASE)
CODE = (".rs", ".c", ".h", ".py", ".toml", ".json", ".html")

MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this
software and associated documentation files (the "Software"), to deal in the Software
without restriction, including without limitation the rights to use, copy, modify, merge,
publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons
to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED,
INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR
PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE
FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE."""


def output_of(*command):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE).stdout.decode("utf-8")


def crates_in(target):
    """The crates that end up in the program: no build scripts' or tests' dependencies."""
    meta = json.loads(
        output_of("cargo", "metadata", "--locked", "--format-version", "1", "--filter-platform", target)
    )
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] == "phonehop" and p["source"] is None]
    seen = set(todo)
    while todo:
        for dep in nodes[todo.pop()]["deps"]:
            if dep["pkg"] not in seen and any(k["kind"] is None for k in dep["dep_kinds"]):
                seen.add(dep["pkg"])
                todo.append(dep["pkg"])
    found = [packages[i] for i in seen if packages[i]["source"]]
    return sorted(found, key=lambda p: (p["name"], p["version"]))


def read(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = [line.rstrip() for line in f.read().replace("\r\n", "\n").split("\n")]
    return "\n".join(lines).strip("\n")


def license_texts(package):
    folder = os.path.dirname(package["manifest_path"])
    own, bundled = [], []
    for place, folders, files in os.walk(folder):
        folders.sort()
        in_licenses = os.path.basename(place).lower() in ("licenses", "licences")
        for name in sorted(files):
            if (in_licenses or LICENSE_FILE.match(name)) and not name.endswith(CODE):
                text = read(os.path.join(place, name))
                if text:
                    (own if place == folder else bundled).append(text)
    if own:
        return own + bundled
    # A few crates forgot the file. Their license and authors are in Cargo.toml.
    # A file in a subfolder is no answer: it can be for bundled code only.
    # The MIT text does for "MIT" and "MIT OR ...", not for "MIT AND ...".
    words = re.split(r"[\s/()]+", package["license"] or "")
    if "MIT" not in words or "AND" in words:
        sys.exit(f"{package['name']} {package['version']}: no license file in its top folder, and MIT is not enough")
    authors = [re.sub(r"\s*<.*?>", "", a) for a in package["authors"]]
    who = ", ".join(authors) or f"the authors of {package['name']}"
    return [f"Copyright (c) {who}\n\n{MIT}"] + bundled


def rust_library():
    folder = os.path.join(output_of("rustc", "--print", "sysroot").strip(), "share", "doc", "rust")
    page = re.sub(r"(?is)<(style|script)\b.*?</\1>", "", read(os.path.join(folder, "COPYRIGHT-library.html")))
    text = html.unescape(re.sub(r"<[^>]+>", "", page))
    text = "\n".join(line.strip() for line in text.split("\n"))
    return re.sub(r"\n{3,}", "\n\n", text).strip()


def main():
    target, output = sys.argv[1:]
    crates = crates_in(target)
    by_text = {}
    for p in crates:
        for text in license_texts(p):
            names = by_text.setdefault(text, [])
            name = f"{p['name']} {p['version']}"
            if name not in names:
                names.append(name)
    parts = [(", ".join(names), text) for text, names in by_text.items()]
    # How the phone helper reaches Android's content providers is adapted from it.
    here = os.path.dirname(os.path.abspath(__file__))
    parts.append(("scrcpy (parts of phonehop's phone helper)", read(os.path.join(here, "..", "helper", "LICENSE-scrcpy.txt"))))
    parts.append(("the Rust standard library, " + output_of("rustc", "--version").strip(), rust_library()))
    if "musl" in target:
        parts.append(("musl, the C library", read("/usr/share/doc/musl/copyright")))

    line = "=" * 80
    with open(output, "w", encoding="utf-8", newline="\n") as f:
        f.write(
            "phonehop contains software written by others. This file has its copyright notices\n"
            "and licenses. phonehop itself is under the GNU GPL, version 3 or later: see LICENSE.\n\n"
        )
        for p in crates:
            f.write(f"{p['name']} {p['version']}: {p['license']}")
            f.write(f", {p['repository']}\n" if p["repository"] else "\n")
        for names, text in parts:
            f.write(f"\n{line}\n{names}\n{line}\n\n{text}\n")
    print(f"{output}: {len(crates)} crates, {len(parts)} texts, {os.path.getsize(output)} bytes")


main()
