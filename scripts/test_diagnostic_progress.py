"""Fast offline tests for diagnostic-only historical progress."""
import io
import json
import os
import pathlib
import tempfile
import unittest
import zipfile
from unittest.mock import Mock, patch

import diagnostic_progress as d


class ProgressTests(unittest.TestCase):
    def test_resume_requires_matching_inputs_and_restores_only_needed_fixtures(self):
        def row(preset, name, case, requires=(), setup=()):
            return dict(preset=preset, name=name, command=["pwsh", "-CaseId", case], requires=list(requires),
                        setup=list(setup), cleanup=[], depends=[])

        x64, x86 = "windows-x64", "windows-x86"
        rows = [row(x64, "full.payload", "runtime-payload", setup=["RuntimePayload"]),
                row(x64, "full.keys", "english-keys", requires=["RuntimePayload"]),
                row(x64, "fast.infrastructure", "infrastructure"),
                row(x86, "release.smoke", "tsf-smoke-cold")]
        plan = dict(rows=rows, native=[
            dict(id="bootstrap", phase="Bootstrap", architecture="x64", tests=["fast.infrastructure"]),
            dict(id="x64-1", phase="Verify", architecture="x64", tests=["full.payload", "full.keys"]),
            dict(id="x86-1", phase="Verify", architecture="x86", tests=["release.smoke"])],
            core=[dict(id="core-1", tests=["learn_store_win", "engine_cap"])])
        fingerprints = {"::".join(d.key(row)): dict(environment="verified", sha256=row["name"]) for row in rows}
        fingerprints.update({"core::" + name: dict(environment="verified", sha256=name) for name in ("learn_store_win", "engine_cap")})
        progress = dict(source_run_id="12", warnings=[], passed=[
            dict(preset=preset, name=name, run_id="12", commit="a" * 40,
                 fingerprint=fingerprints[f"{preset}::{name}"], evidence={"report_sha256": "b" * 64})
            for preset, name in ((x64, "full.payload"), (x64, "fast.infrastructure"),
                                 (x86, "release.smoke"), ("core", "engine_cap"))])
        progress["passed"].append(dict(preset="core", name="learn_store_win", run_id="11", commit="c" * 40))
        with patch.object(d, "input_fingerprints", return_value=fingerprints):
            result = d.plan_resume(plan, progress, pathlib.Path.cwd())
        self.assertEqual([p["id"] for p in result["native"]], ["x64-1"])
        self.assertEqual(result["native"][0]["tests"], ["full.keys", "full.payload"])
        self.assertEqual(result["core"][0]["tests"], ["learn_store_win"])
        self.assertEqual([job["id"] for job in result["matrix"]], ["x64", "core-1"])
        self.assertEqual({d.key(row) for row in progress["passed"]},
                         {(x64, "fast.infrastructure"), (x86, "release.smoke"), ("core", "engine_cap")})

    def test_auto_resume_skips_empty_plan_runs_and_other_branches(self):
        def run(id, branch="feature", status="completed", path=".github/workflows/release.yml"):
            return {"id": id, "head_branch": branch, "status": status, "path": path}
        api = Mock()
        def request(method, path):
            if path.startswith("/actions/runs?"):
                return {"workflow_runs": [run(25), run(24, "other"), run(23, status="in_progress"),
                    run(22, path=".github/workflows/ci.yml"), run(21), run(20), run(19), run(18)]}
            artifacts = {
                "21": [],
                "20": [{"name": "release-build-x64-20-1", "size_in_bytes": 10, "expired": False}],
                "19": [{"name": "diagnostic-summary-19-1", "size_in_bytes": 10, "expired": True}],
                "18": [{"name": "diagnostic-summary-18-1", "size_in_bytes": 10, "expired": False}],
            }
            return {"artifacts": artifacts[path.split("/")[3]]}
        api.request.side_effect = request
        self.assertEqual(d.resolve_resume_run(api, "feature", "25"), "18")

    def test_explicit_run_overrides_automatic_selection(self):
        api = Mock()
        api.request.return_value = {"status": "completed", "path": ".github/workflows/release.yml"}
        self.assertEqual(d.resolve_resume_run(api, "feature", "25", " 18 "), "18")
        api.request.assert_called_once_with("GET", "/actions/runs/18")
        for invalid in ("25", "abc"):
            with self.assertRaises(ValueError):
                d.resolve_resume_run(api, "feature", "25", invalid)

    def test_auto_resume_without_reports_fails_before_building(self):
        api = Mock()
        api.request.return_value = {"workflow_runs": []}
        with self.assertRaisesRegex(ValueError, "Run diagnose first"):
            d.resolve_resume_run(api, "feature", "25")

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

    def test_empty_resume_matrix_keeps_the_summary_and_prior_evidence(self):
        commit = "a" * 40
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {
                "GITHUB_SHA": commit, "GITHUB_RUN_ID": "12", "GITHUB_RUN_ATTEMPT": "1",
                "JOB_RESULTS": '{"resume-tests":{"result":"skipped"}}', "GITHUB_STEP_SUMMARY": ""}):
            control, reports, output = [pathlib.Path(tmp) / name for name in ("control", "reports", "output")]
            d.write_json(control / "plan.json", {
                "source": {"commit": commit, "run_id": "12"}, "resume": True,
                "matrix": [], "native": [], "core": [],
            })
            prior = {"preset": "core", "name": "learn_store_win", "run_id": "11", "commit": "b" * 40,
                     "fingerprint": {"sha256": "c" * 64}, "evidence": {"report_sha256": "d" * 64}}
            d.write_json(control / "prior.json", {"passed": [prior]})
            self.assertEqual(d.summarize(control, reports, output), 0)
            summary = d.read_json(output / "diagnostic-summary.json")
            self.assertEqual(summary["status"], "diagnostic-complete")
            self.assertEqual(summary["counts"], {"prior-pass": 1})
            self.assertEqual(summary["rows"][0]["origin"], prior)
            self.assertTrue((output / "diagnostic-summary.md").is_file())
            self.assertFalse(summary["release_acceptance"])

    def test_missing_part_and_failure_keep_summary_red(self):
        commit = "a" * 40
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, {
                "GITHUB_SHA": commit, "GITHUB_RUN_ID": "12", "GITHUB_RUN_ATTEMPT": "1",
                "JOB_RESULTS": "{}", "GITHUB_STEP_SUMMARY": ""}):
            root = pathlib.Path(tmp)
            control, reports, output = [root / n for n in ("control", "reports", "output")]
            current = control / "diagnostic-control-12-1"
            d.write_json(control / "diagnostic-control-12-2/plan.json", {"source": {"commit": "future"}})
            d.write_json(current / "plan.json", {"source": {"commit": commit, "run_id": "12"},
                "native": [{"id": "x64-1", "phase": "Verify", "architecture": "x64", "tests": ["a", "b", "c"]}],
                "core": [{"id": "core-1", "phase": "Core", "tests": ["core_a"]}]})
            d.write_json(current / "prior.json", {"passed": [{"preset": "windows-x64", "name": "b",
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
