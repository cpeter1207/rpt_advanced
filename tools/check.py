"""Validate the published document set without a network or a running station."""
import re
import sys
from html.parser import HTMLParser
from pathlib import Path

CHAPTERS = {
    "index": "Contents",
    "install": "Standalone installation",
    "configuration": "Configuration",
    "implementation-status": "Radio operation",
    "allstarlink-status": "AllStarLink",
    "echolink": "EchoLink",
    "appliance": "Appliance recovery",
}
PAGES = (
    "rpt-advanced-cli.1", "rpt_advanced.service.json.5", "rpt-advanced.8",
    "rpt-advanced-management.8", "rpt-advanced-store.8",
)
HELP = Path(__file__).resolve().parents[1] / "tests/help"


class Page(HTMLParser):
    def __init__(self, path):
        super().__init__()
        self.name = path.name
        self.ids = set()
        self.links = []
        self.parts = []
        self.main = False
        self.feed(path.read_text(encoding="utf-8"))
        self.close()
        self.text = " ".join("".join(self.parts).split())

    def handle_starttag(self, tag, attrs):
        if tag in {"script", "iframe", "base", "object", "embed", "form"}:
            raise ValueError(f"{self.name} cannot include {tag}")
        if tag == "main":
            self.main = True
        for key, value in attrs:
            if key in ("href", "src"):
                self.links.append(value)
            if key == "id":
                if not value or value in self.ids:
                    raise ValueError(f"{self.name} duplicate or empty anchor {value}")
                self.ids.add(value)

    def handle_data(self, data):
        if self.main:
            self.parts.append(data)

    def handle_endtag(self, tag):
        if tag == "main":
            self.main = False

    def require(self, *words):
        for word in words:
            if word not in self.text:
                raise ValueError(f"{self.name} missing {word}")


def edition():
    pins = {}
    for line in (HELP / "packages.txt").read_text().splitlines():
        name, version, architecture, digest = line.split()
        if name in pins or not re.fullmatch(r"[a-z0-9][a-z0-9+.-]+", name):
            raise ValueError(f"Unexpected or repeated package: {name}")
        if architecture not in {"all", "amd64"} or not re.fullmatch("[0-9a-f]{64}", digest):
            raise ValueError(f"Invalid package record: {name}")
        pins[name] = version, architecture, digest
    return pins


def check_edition(pages):
    pins = edition()
    if not pins:
        raise ValueError("Missing reference packages")
    index = pages["index.html"]
    install = pages["install.html"]
    for name, (version, _, _) in pins.items():
        install.require(f"{name} {version}")
    for name in ("rpt-advanced", "rpt-advanced-cli", "rpt-advanced-management"):
        index.require(f"{name} {pins[name][0]}")
    controller = pins["rpt-advanced"][0]
    if controller != pins["rpt-advanced-cli"][0]:
        raise ValueError("Controller and CLI versions differ")
    install.require(
        f"apt-get -s --no-remove install rpt-advanced={controller}",
        f"sudo apt-get --no-remove install rpt-advanced={controller}",
    )
    pages["implementation-status.html"].require(controller)
    pages["configuration.html"].require(
        "rpt-advanced-lang-en-us", "/usr/share/rpt-advanced/messages/v1/en-US.ftl",
        "/etc/rpt_advanced/messages/<locale>.ftl",
    )


def options(text):
    return set(re.findall(r"--[a-z][a-z-]*", text))


def check(directory):
    pages = {}
    for name in [*CHAPTERS, *PAGES]:
        path = directory / f"{name}.html"
        if path.is_symlink() or not path.is_file():
            raise ValueError(f"Missing page {path.name}")
        pages[path.name] = Page(path)
    css = directory / "manual.css"
    if css.is_symlink() or not css.is_file() or re.search(
        r"@import|url\s*\(", css.read_text(), re.I
    ):
        raise ValueError("Missing stylesheet or external assets")
    for key, page in pages.items():
        if "content" not in page.ids or "manual.css" not in page.links or not page.text:
            raise ValueError(f"{key} missing readable content or local style")
        for link in page.links:
            if link == "manual.css":
                continue
            target, _, anchor = (link or "").partition("#")
            dest = pages.get(target or key)
            if not link or not dest or (anchor and anchor not in dest.ids):
                raise ValueError(f"{key} broken reference {link}")
        if "rpt_advanced.conf" in page.text or "app-rpt-advanced" in page.text:
            raise ValueError(f"{key} uses obsolete controller settings")
    index = pages["index.html"]
    check_edition(pages)
    missing = set(pages) - set(index.links)
    if missing:
        raise ValueError(f"Missing contents links {sorted(missing)}")
    for key in PAGES:
        page = pages[key + ".html"]
        page.require("SYNOPSIS", "DESCRIPTION", key[:-2])
    for name, section in [("rpt-advanced", "8"), ("rpt-advanced-cli", "1")]:
        expected = options((HELP / (name + ".help.txt")).read_text()) | {"--help"}
        reference = pages[f"{name}.{section}.html"].text
        # The service page also shows options for journalctl. The CLI lists
        # its subcommand options in the body following the synopsis.
        if name == "rpt-advanced":
            reference = reference.split("SYNOPSIS", 1)[1].split("DESCRIPTION", 1)[0]
        found = options(reference)
        if found != expected:
            raise ValueError(f"{name} option mismatch {sorted(expected ^ found)}")
    pages["rpt_advanced.service.json.5.html"].require(
        "/etc/rpt_advanced/rpt_advanced.service.json", "store_path", "store_uuid",
        "write_key_id", "server_chain", "server_key", "client_issuers", "clients",
    )
    store = (HELP / "rpt-advanced-store.usage.txt").read_text().strip()
    for usage in store.split("Use ", 1)[1].rstrip(".").split("; "):
        pages["rpt-advanced-store.8.html"].require("rpt-advanced-store " + usage)
    for role in ("export FILE", "import FILE", "serve", "tick", "job", "destination", "offline", "finish"):
        pages["rpt-advanced-management.8.html"].require("rpt-advanced-management " + role)


if __name__ == "__main__":
    try:
        check(Path(sys.argv[1]))
    except (ValueError, OSError) as error:
        raise SystemExit(str(error)) from error
