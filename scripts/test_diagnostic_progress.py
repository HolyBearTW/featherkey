"""Fast offline tests for diagnostic-only historical progress."""
import io
import json
import os
import pathlib
import tempfile
import unittest
import zipfile
from unittest.mock import patch

import diagnostic_progress as d


class ProgressTests(unittest.TestCase):
    def test_partial_release_results(self):
        commit = "a" * 40
        report = {"schema": 6, "commit": commit, "results": [
            {"preset": "windows-x64", "name": "a", "status": "passed"},
            {"preset": "windows-x64", "name": "b", "status": "failed"},
            {"preset": "windows-x64", "name": "c", "status": "not-run"},
            {"preset": "windows-x64", "name": "d", "status": "passed", "evidence_mode": "reused"},
            {"preset": "windows-x64", "name": "e", "status": "passed"}],
            "subcases": [{"parent": "e", "selected": True, "status": "failed"}]}
        core = {"schema": 6, "commit": commit, "run_id": "12", "results": [
            {"name": "core_a", "status": "passed", "executed": True},
            {"name": "core_b", "status": "failed", "executed": True}]}
        documents = [("verify-x64-1/report.json", report), ("core/core-1/receipt.json", core)]
        self.assertEqual({r["name"] for r in d.extract_passes(documents, "12", commit)}, {"a", "core_a"})
        self.assertEqual(d.extract_passes(documents, "12", "b" * 40), [])

    def test_conflicting_duplicate_is_not_skipped(self):
        commit = "a" * 40
        docs = [("verify-x64-1/report.json", {"schema": 6, "commit": commit, "results": [
            {"preset": "windows-x64", "name": "a", "status": status}]})
            for status in ("passed", "failed")]
        self.assertEqual(d.extract_passes(docs, "12", commit), [])

    def test_summary_preserves_origin_and_ignores_failed(self):
        commit = "b" * 40
        rows = [{"preset": "core", "name": "a", "status": "prior-pass", "origin": {"run_id": "12", "commit": "a" * 40}},
                {"preset": "core", "name": "b", "status": "passed"},
                {"preset": "core", "name": "c", "status": "failed"}]
        summary = {"schema": "diagnostic-summary-1", "run_id": "13", "run_attempt": "1", "commit": commit, "rows": rows}
        out = d.extract_passes([("diagnostic-summary.json", summary)], "13", commit)
        self.assertEqual([(r["name"], r["run_id"]) for r in out], [("a", "12"), ("b", "13")])

    def test_archive_does_not_extract_files(self):
        data = io.BytesIO()
        with zipfile.ZipFile(data, "w") as archive:
            archive.writestr("../executable.exe", "ignored")
            archive.writestr("verify-x64-1/report.json", '{"schema":6}')
        self.assertEqual(list(d.artifact_reports(data.getvalue())), [("verify-x64-1/report.json", {"schema": 6})])

    def test_missing_part_and_failure_keep_summary_red(self):
        commit = "a" * 40
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {
                "GITHUB_SHA": commit, "GITHUB_RUN_ID": "12", "GITHUB_RUN_ATTEMPT": "1",
                "JOB_RESULTS": "{}", "GITHUB_STEP_SUMMARY": ""}):
            root = pathlib.Path(tmp)
            control, reports, output = [root / n for n in ("control", "reports", "output")]
            d.write_json(control / "plan.json", {"source": {"commit": commit, "run_id": "12"},
                "native": [{"id": "x64-1", "phase": "Verify", "architecture": "x64", "tests": ["a", "b", "c"]}],
                "core": [{"id": "core-1", "phase": "Core", "tests": ["core_a"]}]})
            d.write_json(control / "prior.json", {"passed": [{"preset": "windows-x64", "name": "b",
                "run_id": "10", "commit": "b" * 40}]})
            d.write_json(reports / "diagnostic-part-12-1-x64-1/verify-x64-1/report.json", {
                "schema": "diagnostic-1", "commit": commit, "status": "failed",
                "results": [{"preset": "windows-x64", "name": "a", "status": "failed"},
                            {"preset": "windows-x64", "name": "c", "status": "passed"}],
                "diagnostic_skipped": [{"preset": "windows-x64", "name": "b", "status": "prior-pass"}]})
            self.assertEqual(d.summarize(control, reports, output), 1)
            summary = d.read_json(output / "diagnostic-summary.json")
            self.assertFalse(summary["release_acceptance"])
            self.assertEqual(summary["counts"], {"failed": 1, "prior-pass": 1, "passed": 1, "not-run": 1})


if __name__ == "__main__":
    unittest.main()
