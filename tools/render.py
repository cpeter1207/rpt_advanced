"""Render the same reference Markdown to HTML5 and to compressed Unix man pages."""
import datetime
import gzip
import html
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

from check import CHAPTERS, PAGES


def pandoc(source, *options):
    return subprocess.check_output([
        "pandoc", "--from=markdown-smart-raw_html-raw_tex",
        "--fail-if-warnings", *options, source,
    ])


def local_link(match):
    path = match[1].removeprefix("../man/")
    if path in CHAPTERS or path in PAGES:
        return f'href="{path}.html{match[2] or ""}"'
    raise ValueError(f"Unknown Markdown target {path}")


def navigation(current):
    def item(key, label):
        active = ' aria-current="page"' if key == current else ""
        return f'<a href="{key}.html"{active}>{html.escape(label)}</a>'

    chapters = "".join(item(key, label) for key, label in CHAPTERS.items())
    pages = "".join(item(key, f"{key[:-2]}({key[-1]})") for key in PAGES)
    return f'<nav aria-label="Manual"><h2>Operator guide</h2>{chapters}<h2>Reference</h2>{pages}</nav>'


def render(stage, version):
    date = datetime.datetime.fromtimestamp(int(os.environ["SOURCE_DATE_EPOCH"]), datetime.UTC).date()
    doc = stage / "usr/share/doc/rpt-advanced-doc"
    doc.mkdir(parents=True)
    shutil.copyfile("manual/manual.css", doc / "manual.css")
    for key in [*CHAPTERS, *PAGES]:
        source = Path("man" if key in PAGES else "manual") / f"{key}.md"
        if source.is_symlink() or not source.is_file():
            raise ValueError(f"Missing regular source {source}")
        title = CHAPTERS.get(key, f"{key[:-2]}({key[-1]})")
        body = pandoc(source, "--to=html5", "--no-highlight", "--wrap=none").decode()
        if key in PAGES:
            intro = f"% {title.upper()}"
            if not source.read_text().startswith(intro + "\n"):
                raise ValueError(f"Expected {intro} in {source}")
            page = pandoc(
                source, "--to=man", "--standalone", "--wrap=auto", "--columns=68",
                f"--metadata=date:{date:%B %-d, %Y}", "--metadata=section:" + key[-1],
            )
            target = stage / "usr/share/man" / f"man{key[-1]}"
            target.mkdir(parents=True, exist_ok=True)
            (target / f"{key}.gz").write_bytes(gzip.compress(page, mtime=0))
            body = f"<h1>{html.escape(title)}</h1>\n" + body
        body = re.sub(r'href="([^"#]+)\.md(#[^"]*)?"', local_link, body)
        output = f"""<!doctype html>
<html lang="en-US">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(title)} · RPT Advanced</title>
<link rel="stylesheet" href="manual.css">
</head>
<body>
<a class="skip" href="#content">Skip to content</a>
<header><a href="index.html">RPT Advanced</a><span>Operator manual · {html.escape(version)}</span></header>
<div class="book">
{navigation(key)}
<main id="content">
{body}
<footer><a href="#content">Back to top</a> · <a href="index.html">Contents</a></footer>
</main>
</div>
</body>
</html>
"""
        (doc / f"{key}.html").write_text(output, encoding="utf-8")


if __name__ == "__main__":
    render(Path(sys.argv[1]), sys.argv[2])
