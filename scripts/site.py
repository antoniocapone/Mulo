"""Puts the pages of the site together. Then mdBook can build it:

    python3 scripts/site.py
    mdbook build target/site

The pages are the documents of this repository, as they are. Only the links to
what is not on the site, such as the source code, have to change: there they lead
to GitHub. If a link leads nowhere, this says so and stops.
"""

import re
import shutil
import sys
from pathlib import Path

PROJECT = Path(__file__).resolve().parent.parent
SITE = PROJECT / "target/site"
ON_GITHUB = "https://github.com/antoniocapone/Mulo"
# What is between the round brackets of [a link](like this), except the addresses
# of other sites.
LINK = re.compile(r"(?<=\]\()(?!https?:)[^)\s]+")


def sections_of(page: Path) -> list[str]:
    """Returns how links call the sections of a page, such as `lend-an-nvidia-gpu`."""
    titles = re.findall(r"^#+ (.+)$", page.read_text(), re.MULTILINE)
    return [re.sub(r"[^\w -]", "", title).lower().replace(" ", "-") for title in titles]


def is_right(target: Path, section: str) -> bool:
    return target.exists() and (not section or section in sections_of(target))


def add_page(page: Path, pages: list[Path]) -> list[str]:
    """Copies a page to the site, and returns those of its links that lead nowhere."""
    wrong = []

    def link_on_site(link: re.Match) -> str:
        path, _, section = link[0].partition("#")
        target = (page.parent / path).resolve() if path else page
        if not is_right(target, section):
            wrong.append(f"{page.relative_to(PROJECT)}: {link[0]}")
        if target in pages:
            return as_called_by_mdbook(link[0])
        if target.suffix in (".png", ".svg"):
            shutil.copy(target, copy_of(target))
            return link[0]
        kind = "tree" if target.is_dir() else "blob"
        return f"{ON_GITHUB}/{kind}/main/{target.relative_to(PROJECT)}"

    copy_of(page).write_text(LINK.sub(link_on_site, page.read_text()))
    return wrong


def as_called_by_mdbook(page: str) -> str:
    """The first page of a folder is its README for GitHub, and its index for mdBook."""
    return page.replace("README.md", "index.md")


def copy_of(file: Path) -> Path:
    """Says where a file goes. All keep their places, so links between them still work."""
    copy = SITE / "src" / as_called_by_mdbook(str(file.relative_to(PROJECT)))
    copy.parent.mkdir(parents=True, exist_ok=True)
    return copy


def main() -> None:
    shutil.rmtree(SITE, ignore_errors=True)
    shutil.copytree(PROJECT / "site", SITE)
    (SITE / "theme").mkdir()
    shutil.copy(PROJECT / "page/icon.svg", SITE / "theme/favicon.svg")

    summary = (PROJECT / "site/SUMMARY.md").read_text()
    pages = [PROJECT / page for page in LINK.findall(summary)]
    wrong = [link for page in pages for link in add_page(page, pages)]
    if wrong:
        sys.exit("these links lead nowhere:\n  " + "\n  ".join(wrong))
    (SITE / "src/SUMMARY.md").write_text(as_called_by_mdbook(summary))
    print(f"{len(pages)} pages are ready: now run mdbook build {SITE.relative_to(PROJECT)}")


if __name__ == "__main__":
    main()
