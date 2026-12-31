"""Exercise the offline manual as an installed reader would."""
import gzip
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DOC = Path("usr/share/doc/rpt-advanced-doc")
BOOK = (
    "index", "install", "configuration", "implementation-status",
    "allstarlink-status", "echolink", "appliance",
)
PAGES = (
    "rpt-advanced-cli.1", "rpt_advanced.service.json.5", "rpt-advanced.8",
    "rpt-advanced-management.8", "rpt-advanced-store.8",
)


class PackageTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.scratch = Path(temp.name)
        cls.stage = cls.scratch / "stage"
        cls.manual = cls.stage / DOC
        subprocess.run(["bash", "build-package.sh", "1.0.0-1", cls.scratch],
                       cwd=ROOT, check=True)
        package, = cls.scratch.glob("*.deb")
        if package.name != "rpt-advanced-doc_1.0.0-1_all.deb":
            raise AssertionError(package.name)
        subprocess.run(["dpkg-deb", "-R", package, cls.stage], check=True)

    def test_paths_and_metadata(self):
        files = {DOC / (name + ".html") for name in BOOK + PAGES}
        files |= {DOC / "copyright", DOC / "manual.css"}
        files |= {Path("usr/share/man/man" + page[-1]) / (page + ".gz") for page in PAGES}
        actual = {p.relative_to(self.stage) for p in self.stage.rglob("*")
                  if not p.is_dir() and "DEBIAN" not in p.parts}
        self.assertEqual(actual, files)
        self.assertFalse(any(p.is_symlink() for p in self.stage.rglob("*")))
        control = self.stage / "DEBIAN/control"
        self.assertEqual(list(control.parent.iterdir()), [control])
        for field in ("Section: doc", "Architecture: all", "Package: rpt-advanced-doc",
                      "Version: 1.0.0-1"):
            self.assertIn(field, control.read_text().splitlines())
        self.assertNotIn("Depends:", control.read_text())
        self.assertEqual((self.manual / "copyright").read_bytes(), (ROOT / "copyright").read_bytes())

    def test_man_pages(self):
        for page in PAGES:
            with self.subTest(page=page):
                path = self.stage / ("usr/share/man/man" + page[-1]) / (page + ".gz")
                data = gzip.decompress(path.read_bytes())
                self.assertIn(b".SH NAME", data)
                subprocess.run(["mandoc", "-Tlint"], input=data, check=True)
                cmd = ["groff", "-Tutf8", "-man", "-ww"]
                result = subprocess.run(cmd, input=data, check=True, capture_output=True)
                self.assertFalse(result.stderr, result.stderr)
                self.assertIn(b"SYNOPSIS", subprocess.check_output(["col", "-b"], input=result.stdout))

    def test_missing_allstarlink_chapter(self):
        with tempfile.TemporaryDirectory() as tmp:
            copy = Path(tmp) / "manual"
            shutil.copytree(self.manual, copy)
            (copy / "allstarlink-status.html").unlink()
            self.reject(copy, "allstarlink-status")

    def reject(self, directory, problem):
        result = subprocess.run(["python3", "-B", ROOT / "tools/check.py", directory],
                                text=True, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(problem, result.stderr)

    def test_broken_local_references(self):
        for target in ("install.html#not-present", "../other", "https://invalid.example/",
                       "missing.png"):
            with self.subTest(target=target), tempfile.TemporaryDirectory() as tmp:
                copy = Path(tmp) / "manual"
                shutil.copytree(self.manual, copy)
                with (copy / "index.html").open("a") as out:
                    out.write(f'<a href="{target}">broken</a>')
                self.reject(copy, target)

    def test_incorrect_version_and_option(self):
        cases = (
            ("index.html", "rpt-advanced 0.1.0~alpha39-1", "rpt-advanced 0.1.0~alpha37-1"),
            ("index.html", "rpt-advanced-cli 0.1.0~alpha39-1", "rpt-advanced-cli 0.1.0~alpha38-1"),
            ("index.html", "rpt-advanced-management 0.1.0~alpha5-1", "rpt-advanced-management 0.1.0~alpha4-1"),
            ("install.html", "rpt-advanced-media 0.1.3", "rpt-advanced-media 0.1.2"),
            ("install.html", "rpt-advanced=0.1.0~alpha39-1", "rpt-advanced=0.1.0~alpha36-1"),
            ("configuration.html", "messages/v1/en-US.ftl", "messages/en-US.ftl"),
            ("rpt-advanced.8.html", "--check-config", "--new-config"),
        )
        for name, original, replacement in cases:
            with self.subTest(original=original), tempfile.TemporaryDirectory() as tmp:
                copy = Path(tmp) / "manual"
                shutil.copytree(self.manual, copy)
                page = copy / name
                self.assertIn(original, page.read_text())
                page.write_text(page.read_text().replace(original, replacement))
                self.reject(copy, original)


if __name__ == "__main__":
    unittest.main()
