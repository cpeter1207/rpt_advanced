"""Coverage exports preserve every object and the complete measured keyset."""

import json
import os
import tempfile
import unittest
from copy import deepcopy
from pathlib import Path
from unittest.mock import patch

from export_rust_coverage import object_commands, reconcile
from managed_station_fixture.run_reviews import cargo_reviewer, coverage_reviewers
from test_rust_product_surface import coverage, get_test_only_ranges


def report(count, true_count=0, false_count=0):
    """Small LLVM-format fixture with two executable lines and one branch."""
    return {
        "type": "llvm.coverage.json.export",
        "version": "2.0.1",
        "data": [
            {
                "files": [
                    {
                        "filename": "/source.rs",
                        "segments": [
                            [1, 1, count, True, True, False],
                            [3, 1, 0, False, False, False],
                        ],
                        "branches": [[1, 1, 1, 2, true_count, false_count, 0, 0, 4]],
                    }
                ],
                "functions": [
                    {
                        "name": "fixture",
                        "filenames": ["/source.rs"],
                        "regions": [[1, 1, 3, 1, count, 0, 0, 0]],
                        "branches": [[1, 1, 1, 2, true_count, false_count, 0, 0, 4]],
                    }
                ],
            }
        ],
    }


def decision_report(*copies):
    """LLVM-shaped copies retain function starts and each repeated decision."""
    unit = report(1, 1, 1)["data"][0]
    unit["functions"] = []
    unit["files"][0]["branches"] = []
    for index, (start, end, counts) in enumerate(copies):
        branches = [[2, 1, 2, 8, *arms, 0, 0, 4] for arms in counts]
        unit["functions"].append(
            {
                "name": f"compiled_hash_{index}",
                "filenames": ["/source.rs"],
                "regions": [[*start, *end, 1, 0, 0, 0]],
                "branches": branches,
            }
        )
        unit["files"][0]["branches"].extend(deepcopy(branches))
    return {"type": "llvm.coverage.json.export", "version": "2.0.1", "data": [unit]}


class CoverageReviewerTests(unittest.TestCase):
    def test_pinned_reviewer_is_used_without_invoking_cargo_again(self):
        with tempfile.TemporaryDirectory() as temporary:
            reviewer = Path(temporary) / "reviewer"
            reviewer.touch(mode=0o700)
            with (
                patch.dict(os.environ, {"RPTADV_COVERAGE_REVIEWER": str(reviewer)}),
                patch("managed_station_fixture.run_reviews.subprocess.run") as run,
            ):
                self.assertEqual(cargo_reviewer("cargo", release=True), reviewer)
                run.assert_not_called()
                reviewer.chmod(0o600)
                with self.assertRaisesRegex(ValueError, "not an executable"):
                    cargo_reviewer("cargo", release=True)
                reviewer.unlink()
                with self.assertRaises(FileNotFoundError):
                    cargo_reviewer("cargo", release=True)
                run.assert_not_called()

    def test_reviewer_selects_the_existing_workspace_instrumented_harness(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "reviewer"
            path.touch()
            artifact = {
                "reason": "compiler-artifact",
                "target": {"name": "rptadv_product"},
                "profile": {"test": True},
                "executable": str(path),
            }
            with patch("managed_station_fixture.run_reviews.subprocess.run") as run:
                run.return_value.stdout = json.dumps(artifact)
                self.assertEqual(
                    cargo_reviewer("cargo", release=True, workspace=True),
                    path.resolve(),
                )
                command = run.call_args.args[0]
                self.assertIn("--workspace", command)
                self.assertIn("--all-targets", command)
                self.assertIn("--release", command)
                self.assertNotIn("-p", command)
                self.assertNotIn("--lib", command)
                self.assertEqual(cargo_reviewer("cargo", release=False), path.resolve())
                self.assertIn("-p", run.call_args.args[0])

    def test_coverage_discovers_all_exact_reviewers_in_one_query(self):
        names = ("rptadv_product", "rptadv_peer_support", "rpt_advanced_standalone")
        with tempfile.TemporaryDirectory() as temporary:
            paths = tuple(Path(temporary) / name for name in names)
            for path in paths:
                path.touch()
            artifacts = [
                {
                    "reason": "compiler-artifact",
                    "target": {"name": name},
                    "profile": {"test": True},
                    "executable": str(path),
                }
                for name, path in zip(names, paths, strict=True)
            ]
            with patch("managed_station_fixture.run_reviews.subprocess.run") as run:
                run.return_value.stdout = "\n".join(map(json.dumps, artifacts))
                self.assertEqual(coverage_reviewers("cargo"), paths)
                run.assert_called_once()
                run.return_value.stdout = json.dumps(artifacts[0])
                with self.assertRaises(ValueError):
                    coverage_reviewers("cargo")


class CoverageDecisionTests(unittest.TestCase):
    def validate(self, value):
        """Exercise the real production coverage gate using a serialized report."""
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "coverage.json"
            path.write_text(json.dumps(value), encoding="utf-8")
            coverage(path)

    def test_cfg_function_generic_return_keeps_the_next_production_line_measured(self):
        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary) / "mixed.rs"
            source.write_text(
                "fn before(x: bool) -> u8 { if x { 1 } else { 0 } }\n"
                "#[cfg(test)]\n"
                "pub(crate) fn helper(\n"
                "    _arg: u8,\n"
                ") -> Result<(), Error> {\n"
                "    Ok(())\n"
                "}\n"
                "fn after() -> u8 { 1 }\n"
                "struct Config {\n"
                "    #[cfg(test)]\n"
                "    trace: fn(u8, u8),\n"
                "    live: bool,\n"
                "}\n"
                "enum Mode {\n"
                "    #[cfg(test)]\n"
                "    Fixture(u8, u8),\n"
                "    Live,\n"
                "}\n",
                encoding="utf-8",
            )
            name = str(source)
            self.assertEqual(get_test_only_ranges(name), [(2, 7), (10, 11), (15, 16)])
            value = report(1, 1, 1)
            unit = value["data"][0]
            unit["functions"][0]["filenames"] = [name]
            measured = unit["files"][0]
            measured["filename"] = name
            measured["segments"].extend(
                [
                    [6, 1, 0, True, True, False],
                    [8, 1, 1, True, True, False],
                    [9, 1, 0, False, False, False],
                ]
            )
            self.validate(value)
            measured["segments"][-2][2] = 0
            with self.assertRaisesRegex(
                AssertionError, "production lines coverage below 100%"
            ):
                self.validate(value)

    def test_repeated_span_siblings_cannot_borrow_each_others_hits(self):
        value = decision_report(
            ((1, 1), (3, 1), [(1, 1), (1, 0)]),
            ((1, 1), (3, 1), [(0, 0), (0, 0)]),
        )
        with self.assertRaisesRegex(AssertionError, "branch coverage below 100%"):
            self.validate(value)
        value["data"][0]["functions"][1]["branches"][1][5] = 1
        self.validate(value)

    def test_compiled_copies_share_a_start_even_when_region_ends_differ(self):
        self.validate(
            decision_report(
                ((1, 1), (3, 1), [(1, 0)]),
                ((1, 1), (2, 9), [(0, 1)]),
            )
        )

    def test_distinct_function_starts_do_not_share_branch_hits(self):
        with self.assertRaisesRegex(AssertionError, "branch coverage below 100%"):
            self.validate(
                decision_report(
                    ((1, 1), (3, 1), [(1, 0)]),
                    ((1, 2), (3, 1), [(0, 1)]),
                )
            )

    def test_file_branches_require_function_metadata(self):
        value = report(1, 1, 1)
        del value["data"][0]["functions"]
        with self.assertRaisesRegex(ValueError, "function branch metadata"):
            self.validate(value)

    def test_partial_metadata_cannot_omit_a_reported_branch_span(self):
        value = decision_report(((1, 1), (3, 1), [(1, 1)]))
        value["data"][0]["files"][0]["branches"].append([2, 2, 2, 8, 1, 1, 0, 0, 4])
        with self.assertRaisesRegex(ValueError, "1 file-only, 0 function-only"):
            self.validate(value)

    def test_another_same_run_object_can_supply_function_metadata(self):
        value = decision_report(((1, 1), (3, 1), [(1, 1)]))
        hash_zero = deepcopy(value["data"][0])
        del hash_zero["functions"]
        value["data"].insert(0, hash_zero)
        self.validate(value)

    def test_function_metadata_can_live_in_an_empty_file_unit(self):
        value = decision_report(((1, 1), (3, 1), [(1, 1)]))
        metadata = deepcopy(value["data"][0])
        metadata["files"] = []
        del value["data"][0]["functions"]
        value["data"].append(metadata)
        self.validate(value)

    def test_dependencies_outside_report_files_do_not_expand_scope(self):
        value = decision_report(((1, 1), (3, 1), [(1, 1)]))
        dependency = deepcopy(value["data"][0]["functions"][0])
        dependency["filenames"] = ["/registry/dependency.rs"]
        dependency["branches"][0][4:6] = [0, 0]
        value["data"][0]["functions"].append(dependency)
        self.validate(value)

    def test_function_file_ids_select_the_actual_branch_source(self):
        value = decision_report(((1, 1), (3, 1), [(1, 1)]))
        function = value["data"][0]["functions"][0]
        function["filenames"].insert(0, "/registry/dependency.rs")
        function["regions"][0][5] = 1
        function["branches"][0][6] = 1
        self.validate(value)

    def test_export_rejects_lost_same_span_decision_metadata(self):
        original = decision_report(((1, 1), (3, 1), [(1, 1), (1, 1)]))
        changed = deepcopy(original)
        changed["data"][0]["functions"][0]["branches"].pop()
        with self.assertRaises(ValueError):
            reconcile(original, [changed])

    def test_export_merges_extra_compiled_copies_without_losing_decisions(self):
        original = decision_report(((1, 1), (3, 1), [(1, 1), (1, 1)]))
        zero_copy = decision_report(((1, 1), (2, 9), [(0, 0), (0, 0)]))
        combined = reconcile(original, [zero_copy, original])
        self.assertEqual(combined["data"], zero_copy["data"] + original["data"])


class CoverageExportTests(unittest.TestCase):
    def test_disk_export_preserves_every_unit_and_cross_object_metadata(self):
        aggregate = report(1, 1, 1)
        file_only = deepcopy(aggregate)
        del file_only["data"][0]["functions"]
        metadata = deepcopy(aggregate)
        metadata["data"][0]["files"] = []
        metadata["data"][0]["functions"][0]["name"] = 'quoted"\nname'
        inputs = [file_only, metadata, report(1, 0, 1)]
        expected = reconcile(aggregate, inputs)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "coverage.json"
            stored = reconcile(aggregate, iter(inputs), path)
            self.assertNotIsInstance(stored["data"], list)
            self.assertEqual(list(stored["data"]), expected["data"])
            self.assertEqual(json.loads(path.read_text(encoding="utf-8")), expected)
            coverage(path)

    def test_disk_export_rejects_truncated_units_and_denominator_changes(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "coverage.json"
            original = report(1, 1, 1)
            path.write_text(json.dumps(original), encoding="utf-8")
            previous = path.read_bytes()
            changed = deepcopy(original)
            changed["data"][0]["files"][0]["segments"][1][0] = 5
            with self.assertRaisesRegex(ValueError, "measured line/branch keyset"):
                reconcile(original, [changed], path)
            self.assertEqual(path.read_bytes(), previous)
            self.assertEqual(list(path.parent.iterdir()), [path])
            reconcile(original, [original, original], path)
            lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
            for damaged in (lines[:-1], lines + ["{}"], [*lines[:2], lines[-1]]):
                path.write_text("".join(damaged), encoding="utf-8")
                with self.assertRaises(ValueError):
                    coverage(path)

    def test_disk_export_still_requires_each_branch_arm(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "coverage.json"
            reconcile(report(0), [report(1, 1, 0), report(0)], path)
            with self.assertRaisesRegex(AssertionError, "branch coverage below 100%"):
                coverage(path)

    def test_every_object_retains_the_same_profile_and_filter(self):
        commands = object_commands(
            "Running `/tools/llvm-profdata merge profiles -o /run/one.profdata`\n"
            "Running `/tools/llvm-cov export -format=text "
            "-instr-profile=/run/one.profdata -object /run/a "
            "-object /run/b -ignore-filename-regex 'tests/|build.rs'`\n"
        )
        base = [
            "/tools/llvm-cov",
            "export",
            "-format=text",
            "-instr-profile=/run/one.profdata",
            "-ignore-filename-regex",
            "tests/|build.rs",
            "-object",
        ]
        self.assertEqual(commands, [base + ["/run/a"], base + ["/run/b"]])
        with self.assertRaises(ValueError):
            object_commands("Running `other-command export -object /run/a`")
        with self.assertRaises(ValueError):
            object_commands("Running `/tools/llvm-cov export -format=text`")

    def test_false_zero_aggregate_keeps_all_same_run_object_records(self):
        original = report(0)
        first, second = report(1, true_count=1), report(0, false_count=1)
        combined = reconcile(original, [first, second])
        self.assertEqual(combined["data"], first["data"] + second["data"])
        self.assertEqual(combined["type"], original["type"])
        self.assertEqual(original["data"][0]["files"][0]["segments"][0][2], 0)

    def test_missing_aggregate_function_branches_use_exact_object_metadata(self):
        original = report(0)
        original["data"][0]["functions"][0]["branches"] = []
        before = deepcopy(original)
        first, second = report(1, 1, 0), report(2, 0, 1)
        combined = reconcile(original, [first, second])
        self.assertEqual(combined["data"], first["data"] + second["data"])
        self.assertEqual(original, before)

    def test_aggregate_reconciliation_does_not_copy_llvm_tables(self):
        class SharedTable(list):
            def __deepcopy__(self, memo):
                raise AssertionError("unexpected copy of a read-only LLVM table")

        original = report(0)
        unit = original["data"][0]
        source = unit["files"][0]
        source["segments"] = SharedTable(source["segments"])
        function = unit["functions"][0]
        function["regions"] = SharedTable(function["regions"])
        function["branches"] = []
        measured = report(1, 1, 0)
        combined = reconcile(original, [measured])
        self.assertEqual(original["data"][0]["functions"][0]["branches"], [])
        self.assertEqual(combined["data"], measured["data"])

    def test_missing_aggregate_metadata_cannot_hide_an_integration_line(self):
        original = report(0)
        original["data"][0]["functions"][0]["branches"] = []
        integration = {
            "filename": "/workspace/rust/product/src/link/session.rs",
            "segments": [
                [892, 1, 0, True, True, False],
                [893, 1, 0, False, False, False],
            ],
            "branches": [],
        }
        original["data"][0]["files"].append(integration)
        complete = report(1, 1, 1)
        complete["data"][0]["files"].append(deepcopy(integration))
        self.assertEqual(reconcile(original, [complete])["data"], complete["data"])
        with self.assertRaisesRegex(ValueError, "measured line/branch keyset"):
            reconcile(original, [report(1, 1, 1)])

    def test_missing_aggregate_metadata_requires_unique_structural_support(self):
        original = report(0)
        original["data"][0]["functions"][0]["branches"] = []
        for mutation in [
            "missing_function",
            "missing_source",
            "different_source",
            "ambiguous",
        ]:
            with self.subTest(mutation=mutation):
                baseline = deepcopy(original)
                complete = report(1, 1, 1)
                candidates = [complete]
                if mutation == "missing_function":
                    baseline["data"][0]["functions"] = []
                elif mutation == "missing_source":
                    baseline["data"][0]["functions"][0]["regions"] = []
                elif mutation == "different_source":
                    complete["data"][0]["functions"][0]["regions"][0][1] = 2
                else:
                    sibling = deepcopy(complete)
                    sibling["data"][0]["functions"][0]["branches"].append(
                        [1, 1, 1, 2, 0, 0, 0, 0, 4]
                    )
                    candidates.append(sibling)
                with self.assertRaises(ValueError):
                    reconcile(baseline, candidates)

    def test_missing_or_added_measured_keys_are_rejected(self):
        changed = report(1)
        changed["data"][0]["files"][0]["branches"] = []
        with self.assertRaises(ValueError):
            reconcile(report(0), [changed])
        changed = report(1)
        changed["data"][0]["files"][0]["segments"][1][0] = 4
        with self.assertRaises(ValueError):
            reconcile(report(0), [changed])

    def test_other_report_versions_cannot_be_mixed(self):
        changed = report(1)
        changed["version"] = "other"
        with self.assertRaises(ValueError):
            reconcile(report(0), [changed])


if __name__ == "__main__":
    unittest.main()
