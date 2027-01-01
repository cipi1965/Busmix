#!/usr/bin/env python3
"""Writes the licences of everything that goes into the programs, for people who get them.

    tools/licences.py aarch64-apple-darwin target/licences.txt

Fails if there's one that may not go with the GPLv3.
"""

import json
import pathlib
import re
import subprocess
import sys

FITS = {"MIT", "MIT-0", "Apache-2.0", "Zlib", "Unicode-3.0", "BSD-2-Clause", "BSD-3-Clause", "0BSD", "ISC", "BSL-1.0",
        "CC0-1.0", "Unlicense", "MPL-2.0", "NCSA", "GPL-3.0-only", "LGPL-3.0"}
PROGRAMS = ["busmix", "busmix-asio-driver", "busmix-mac-driver", "busmix-plugin-host", "busmix-ui"]
ASIO = """The ASIO interface is from Steinberg's ASIO SDK, used under the GNU General Public License, version 3.
ASIO is a registered trademark of Steinberg Media Technologies GmbH."""


def fits(licence):
    """AND binds closer than OR, and the old / means OR"""
    text = licence.replace("/", " OR ").replace(" WITH LLVM-exception", "")
    words = [w if w in ("AND", "OR", "(", ")") else str(w in FITS) for w in re.findall(r"[()]|[\w.\-]+", text)]
    return bool(words) and eval(" ".join(words).replace("AND", "and").replace("OR", "or"))


def main(target, out):
    root = pathlib.Path(__file__).resolve().parent.parent
    cargo = lambda *args: subprocess.run(["cargo", *args], cwd=root, check=True, capture_output=True, text=True).stdout
    known = json.loads(cargo("metadata", "--locked", "--format-version", "1", "--filter-platform", target))
    packages = {(p["name"], p["version"]): p for p in known["packages"]}
    programs = [arg for name in PROGRAMS for arg in ("-p", name)]
    tree = cargo("tree", "--locked", "-e", "normal", "--target", target, "--prefix", "none", "-f", "{p}", *programs)
    used = sorted({tuple(line.split()[:2]) for line in tree.splitlines() if line.strip()})
    texts, problems = {}, []
    for name, version in used:
        package = packages[name, version[1:]]
        if name in {p["name"] for p in known["packages"] if p["source"] is None}:
            continue
        licence = package["license"] or ""
        if not fits(licence):
            problems.append(f"{name} {version}: {licence or 'no licence given'}")
        home = pathlib.Path(package["manifest_path"]).parent
        files = [f for f in sorted(home.iterdir()) if re.match(r"(?i)(licen[cs]e|copying|notice|copyright)", f.name)]
        text = "\n\n".join(f.read_text(errors="replace").strip() for f in files if f.is_file())
        text = text or "No text comes with it. By " + (", ".join(package["authors"]) or "its authors") + "."
        texts.setdefault(text, []).append(f"{name} {version[1:]} ({licence}) {package['repository'] or ''}".strip())
    if problems:
        sys.exit("May not fit the GPLv3:\n" + "\n".join(problems))
    line = "\n\n" + "-" * 80 + "\n\n"
    parts = ["Busmix is under the GNU General Public License, version 3. These libraries are in it:"]
    if "windows" in target:
        parts.append(ASIO)
    parts += ["\n".join(names) + "\n\n" + text for text, names in sorted(texts.items(), key=lambda t: t[1])]
    pathlib.Path(out).write_text(line.join(parts) + "\n")
    print(f"{sum(map(len, texts.values()))} libraries, {len(texts)} texts: {out}")


main(*sys.argv[1:])
