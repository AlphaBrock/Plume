#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Extract bilingual (Chinese + English) GitHub Release notes from CHANGELOG files."""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Optional

SEMVER_RE = re.compile(r"^v?(\d+\.\d+\.\d+)$")
HEADING_RE = re.compile(
    r"^\s*##\s+\[?v?(\d+\.\d+\.\d+(?:[-+][^\s\]]+)?)\]?(?:\s*[-–—]\s*(.*))?$"
)


@dataclass(frozen=True)
class ReleaseSection:
    version: str
    date: Optional[str]
    body: str
    is_latest: bool


def normalize_version(raw: str) -> str:
    match = SEMVER_RE.match(raw.strip())
    if not match:
        raise SystemExit(
            f"Invalid version '{raw}': expected strict semantic version vX.Y.Z or X.Y.Z"
        )
    return match.group(1)


def parse_changelog_sections(path: Path) -> list[ReleaseSection]:
    if not path.is_file():
        raise SystemExit(f"Changelog file not found: {path}")

    lines = path.read_text(encoding="utf-8-sig").splitlines()
    sections: list[ReleaseSection] = []
    current_version: Optional[str] = None
    current_date: Optional[str] = None
    current_lines: list[str] = []

    def flush() -> None:
        if current_version is None:
            return
        body = "\n".join(current_lines).strip()
        sections.append(
            ReleaseSection(
                version=current_version,
                date=current_date,
                body=body,
                is_latest=(len(sections) == 0),
            )
        )

    for line in lines:
        match = HEADING_RE.match(line)
        if match:
            flush()
            current_version = match.group(1).strip()
            raw_date = (match.group(2) or "").strip()
            current_date = raw_date or None
            current_lines = []
        elif current_version is not None:
            current_lines.append(line.rstrip())

    flush()

    if not sections:
        raise SystemExit(
            f"No release entries found in {path} (expected '## [X.Y.Z] - YYYY-MM-DD')"
        )
    return sections


def find_release_section(
    path: Path, target_version: str, require_latest: bool
) -> ReleaseSection:
    sections = parse_changelog_sections(path)
    latest = sections[0]
    if require_latest and latest.version != target_version:
        raise SystemExit(
            f"{path}: latest changelog version is '{latest.version}', "
            f"which does not match target tag version '{target_version}'"
        )

    for section in sections:
        if section.version == target_version:
            if not section.body:
                raise SystemExit(
                    f"{path}: release entry for '{target_version}' has empty content"
                )
            return section

    available = ", ".join(s.version for s in sections[:5])
    raise SystemExit(
        f"{path}: could not find release entry for '{target_version}' "
        f"(available: {available})"
    )


def render_release_notes(
    version: str,
    changelog_zh: Path,
    changelog_en: Path,
    require_latest: bool = False,
) -> str:
    zh = find_release_section(changelog_zh, version, require_latest=require_latest)
    en = find_release_section(changelog_en, version, require_latest=require_latest)

    if zh.date and en.date and zh.date != en.date:
        print(
            f"Warning: release date mismatch between {changelog_zh} ({zh.date}) "
            f"and {changelog_en} ({en.date}); using {zh.date}",
            file=sys.stderr,
        )
    release_date = zh.date or en.date

    lines = [f"# Plume v{version}", ""]
    if release_date:
        lines.extend([f"发布日期 / Release Date: {release_date}", ""])

    lines.extend(
        [
            "---",
            "",
            "## 中文",
            "",
            zh.body,
            "",
            "---",
            "",
            "## English",
            "",
            en.body,
            "",
        ]
    )
    return "\n".join(lines)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Render bilingual GitHub Release notes from CHANGELOG.zh-CN.md and CHANGELOG.md."
    )
    parser.add_argument(
        "--version",
        required=True,
        help="Target release version, e.g. v0.4.1 or 0.4.1",
    )
    parser.add_argument(
        "--changelog-zh",
        default="CHANGELOG.zh-CN.md",
        help="Path to Chinese changelog markdown file (default: CHANGELOG.zh-CN.md)",
    )
    parser.add_argument(
        "--changelog-en",
        default="CHANGELOG.md",
        help="Path to English changelog markdown file (default: CHANGELOG.md)",
    )
    parser.add_argument(
        "--require-latest",
        action="store_true",
        help="Fail if the target version is not the topmost entry in both changelogs",
    )
    parser.add_argument(
        "--output",
        required=True,
        help="Output Markdown path",
    )
    args = parser.parse_args()

    version = normalize_version(args.version)
    notes = render_release_notes(
        version=version,
        changelog_zh=Path(args.changelog_zh),
        changelog_en=Path(args.changelog_en),
        require_latest=args.require_latest,
    )

    output_path = Path(args.output)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(notes, encoding="utf-8", newline="\n")


if __name__ == "__main__":
    main()
