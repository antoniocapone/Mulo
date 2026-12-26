"""Prints the licenses of the libraries inside the program.

Whoever gives the program to someone else has to give these texts with it.
"""

import json
import subprocess
from collections import defaultdict
from pathlib import Path

NAMES = ("license", "licence", "copying", "copyright", "notice", "unlicense")


def list_libraries() -> list[dict]:
    """Finds the libraries that end up in the program, not those that build it."""
    command = ["cargo", "metadata", "--locked", "--format-version=1"]
    command += ["--filter-platform=x86_64-unknown-linux-gnu"]
    project = json.loads(subprocess.check_output(command))
    needs = {node["id"]: node["deps"] for node in project["resolve"]["nodes"]}
    found, to_visit = set(), [project["resolve"]["root"]]
    while to_visit:
        library = to_visit.pop()
        if library in found:
            continue
        found.add(library)
        for need in needs[library]:
            if any(kind["kind"] is None for kind in need["dep_kinds"]):
                to_visit.append(need["pkg"])
    found.remove(project["resolve"]["root"])
    return [library for library in project["packages"] if library["id"] in found]


def main() -> None:
    # Many libraries have the very same text, so each one is printed once.
    libraries_by_text = defaultdict(list)
    for library in list_libraries():
        name = f"{library['name']} {library['version']}"
        folder = Path(library["manifest_path"]).parent
        files = [file for file in sorted(folder.iterdir()) if file.name.lower().startswith(NAMES)]
        texts = [file.read_text().strip() for file in files if file.is_file()]
        for text in texts or [f"{library['license']}, without a text of its own"]:
            libraries_by_text[text].append(name)

    print("Mulo contains the standard library of Rust, by the Rust Project Developers, under")
    print("the MIT and Apache-2.0 licenses: https://www.rust-lang.org/policies/licenses")
    print("\nIt also contains these libraries, each with its own license.")
    for text, names in sorted(libraries_by_text.items(), key=lambda item: item[1]):
        print(f"\n{'=' * 80}\n{', '.join(names)}\n{'=' * 80}\n\n{text}")


if __name__ == "__main__":
    main()
