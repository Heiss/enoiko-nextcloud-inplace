#!/usr/bin/env python3
"""Print the history of the layer as one OKF log (§9), newest date first.

Each entry is a file of its own, ``docs/log/YYYY-MM-DD-<slug>.md``, so that
two branches never add to the same place. ``docs/log.md`` holds the entries
from before that. Why: docs/decisions/okf-for-decisions-and-progress.md.

    python3 log.py            # print the log
    python3 log.py --check    # exit 1 if an entry does not have the form (CI)
"""

from __future__ import annotations

import re
import sys
from datetime import date
from pathlib import Path

DOCS = Path(__file__).resolve().parents[1] / "docs"
NAME = re.compile(r"(\d{4}-\d{2}-\d{2})-[a-z0-9]+(?:-[a-z0-9]+)*\.md")
ENTRY = re.compile(r"---\n(.*?)\n---\n+(\* .+)", re.DOTALL)
LINK = re.compile(r"\]\(([^)#\s]+)")


def read(path: Path) -> tuple[str, str]:
    """The date and the text of one entry; ValueError names what is wrong."""
    name = NAME.fullmatch(path.name)
    if not name:
        raise ValueError("the name is not YYYY-MM-DD-<slug>.md")
    date.fromisoformat(name[1])
    entry = ENTRY.fullmatch(path.read_text())
    if not entry:
        raise ValueError("not frontmatter followed by a line '* **Update**: …'")
    front, text = entry[1].splitlines(), entry[2].rstrip()
    if "type: Log Entry" not in front:
        raise ValueError("the type is not 'Log Entry'")
    if not any(re.match(r"title: \S", line) for line in front):
        raise ValueError("no title")
    for target in LINK.findall(text):
        if "://" not in target and not (path.parent / target).exists():
            raise ValueError(f"the link {target} leads nowhere")
    return name[1], text


def main() -> int:
    days: dict[str, list[str]] = {}
    wrong = []
    for path in sorted((DOCS / "log").iterdir()):
        try:
            day, text = read(path)
        except ValueError as error:
            wrong.append(f"{path.relative_to(DOCS)}: {error}")
            continue
        # The printed log stands where log.md does, one level up.
        days.setdefault(day, []).append(text.replace("](../", "]("))
    if wrong:
        print("\n".join(wrong), file=sys.stderr)
        return 1
    if "--check" in sys.argv[1:]:
        return 0

    title, *old = re.split(r"^## ", (DOCS / "log.md").read_text(), flags=re.MULTILINE)
    for section in old:
        day, text = section.split("\n", 1)
        days.setdefault(day.strip(), []).append(text.strip())
    print(title.strip())
    for day in sorted(days, reverse=True):
        print(f"\n## {day}", *days[day], sep="\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
