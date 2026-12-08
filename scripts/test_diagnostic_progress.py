"""Fast offline tests for diagnostic-only historical progress."""
import copy
import io
import json
import os
import pathlib
import subprocess
import tempfile
import unittest
import zipfile
from unittest.mock import Mock, patch

import diagnostic_progress as d
import diagnostic_inputs as inputs
from release_evidence import sha256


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
        def fingerprint(name):
            return dict(schema=inputs.CASE_SCHEMA, environment="verified", toolchain="verified",
                        product={}, harness={}, fixture={}, invocation=name)

        fingerprints = {"::".join(d.key(row)): fingerprint(row["name"]) for row in rows}
        fingerprints.update({"core::" + name: fingerprint(name) for name in ("learn_store_win", "engine_cap")})
        progress = dict(source_run_id="12", warnings=[], passed=[
            dict(preset=preset, name=name, run_id="12", commit="a" * 40,
                 fingerprint=fingerprints[f"{preset}::{name}"], evidence_verified=True,
                 evidence={"report_sha256": "b" * 64})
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
        self.assertEqual(result["diagnostic_reuse"]["reasons"]["windows-x64::full.payload"][0]["reason"],
                         "fixture-required")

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

    def test_resume_summary_reads_single_flat_and_multiple_wrapped_artifacts(self):
        commit, snapshot = "a" * 40, "b" * 32
        environment = {"environment": "runner", "toolchain": "compiler"}
        with patch.dict(os.environ, {
                "GITHUB_SHA": commit, "GITHUB_RUN_ID": "12", "GITHUB_RUN_ATTEMPT": "2",
                "JOB_RESULTS": '{"resume-tests":{"result":"success"}}', "GITHUB_STEP_SUMMARY": "",
        }), patch.object(d, "case_environment", return_value=environment):
            for wrapped in (False, True):
                with self.subTest(wrapped=wrapped), tempfile.TemporaryDirectory() as tmp:
                    control, reports, output = [pathlib.Path(tmp) / name for name in ("control", "reports", "output")]
                    cases = [("bootstrap", "x64", "fast.infrastructure")]
                    if wrapped:
                        cases.append(("x86-1", "x86", "release.tsf-smoke.standard.x86"))
                    plan = dict(source=dict(commit=commit, run_id="12", snapshot_id=snapshot), resume=True,
                                native=[], core=[], matrix=[], rows=[], diagnostic_fingerprints={})
                    for part, arch, name in cases:
                        preset = f"windows-{arch}"
                        artifact = f"diagnostic-part-12-1-{arch}"
                        folder = reports / artifact if wrapped else reports
                        partition = folder / f"diagnostic-{snapshot}/verify-{part}"
                        plan["native"].append(dict(id=part, architecture=arch, phase="Verify", tests=[name]))
                        plan["matrix"].append(dict(id=arch))
                        plan["rows"].append(dict(preset=preset, name=name))
                        plan["diagnostic_fingerprints"][f"{preset}::{name}"] = environment
                        d.write_json(partition / "report.json", dict(
                            schema="diagnostic-1", commit=commit, run_attempt=1, status="passed",
                            worktree_dirty=False, subcases=[],
                            release=dict(candidate_id=snapshot, snapshot_sha256="c" * 64),
                            results=[dict(preset=preset, name=name, status="passed", attempts=[
                                dict(status="passed", junit="junit.xml")])]))
                        (partition / "junit.xml").write_text(
                            f'<testsuite><testcase name="{name}" status="run"/></testsuite>', encoding="utf-8")
                    d.write_json(control / "plan.json", plan)
                    d.write_json(control / "prior.json", {"passed": []})
                    self.assertEqual(d.summarize(control, reports, output), 0)
                    summary = d.read_json(output / "diagnostic-summary.json")
                    self.assertEqual(summary["counts"], {"passed": len(cases)})
                    rows = {row["name"]: row for row in summary["rows"]}
                    for part, arch, name in cases:
                        evidence = rows[name]["evidence"]
                        self.assertEqual(evidence["artifact"], f"diagnostic-part-12-1-{arch}")
                        self.assertEqual(evidence["run_attempt"], 1)
                        self.assertEqual(evidence["report"], f"diagnostic-{snapshot}/verify-{part}/report.json")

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


class FingerprintTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = pathlib.Path(__file__).resolve().parents[1]
        cls.git = inputs.GitInputs(cls.root)

    def setUp(self):
        env = {name: name for name in (*inputs.ENVIRONMENT, *inputs.TOOLCHAIN)}
        env["logical_processors"] = 4

        def row(name, case, arch="x64", harness=None, setup=(), requires=(), **fields):
            command = ["pwsh.exe", "-File", "D:/repo/scripts/ctest-case.ps1", "-CaseId", case, "-Architecture", arch]
            if harness:
                command += ["-HarnessPath", f"D:/repo/build/{harness}.exe"]
            return dict(preset=f"windows-{arch}", name=name, command=command, setup=list(setup),
                        requires=list(requires), cleanup=[], depends=[], timeout=90, **fields)

        self.plan = dict(validation_environment=env, rows=[
            row("fast.infrastructure", "infrastructure"),
            row("fast.prepare-core", "prepare-core", setup=["CoreOverlay"]),
            row("mixed.compile", "mixed-regression", setup=["MixedRegressionBinary"], requires=["CoreOverlay"]),
            row("mixed.case", "mixed-regression", requires=["MixedRegressionBinary"]),
            row("full.payload", "runtime-payload", setup=["RuntimePayload"]),
            row("full.english", "english-keys", harness="shanjie_english_keys", requires=["RuntimePayload"]),
            row("full.add-word", "add-word", harness="shanjie_add_word_popup", requires=["RuntimePayload"]),
            row("full.submission", "submission", harness="shanjie_submission", requires=["RuntimePayload"]),
            row("release.payload.x86", "runtime-payload", arch="x86", setup=["RuntimePayload"]),
            row("release.smoke.x86", "tsf-smoke-cold", arch="x86", harness="shanjie_tsf_smoke", requires=["RuntimePayload"]),
        ])
        self.plan["native"] = [
            dict(id=arch, architecture=arch, tests=[row["name"] for row in self.plan["rows"]
                                                     if row["preset"] == f"windows-{arch}"])
            for arch in ("x64", "x86")]
        self.plan["core"] = [dict(id="core-1", tests=["learn_store_win", "engine_cap"])]
        self.baseline = self.fingerprints()

    def fingerprints(self, edits=None, plan=None, source=None):
        original = source or self.git
        git = copy.copy(original)
        git.entries = {**original.entries, **(edits or {})}
        with patch.object(git, "text", side_effect=original.text):
            catalog, _, native, core, rows = inputs.fingerprint_catalog(git, plan or self.plan)
            return catalog, inputs.bind_cases(git, plan or self.plan, native, core, rows)

    def test_ci_and_report_changes_only_affect_infrastructure(self):
        for path in (".github/workflows/release-resume.yml", "scripts/diagnostic_progress.py"):
            with self.subTest(path=path):
                catalog, cases = self.fingerprints({path: "100644 blob " + "a" * 40})
                changed = {name for name, binding in self.baseline[1].items() if binding != cases[name]}
                self.assertEqual(changed, {"windows-x64::fast.infrastructure"})
                if path.endswith("diagnostic_progress.py"):
                    self.assertNotEqual(catalog, self.baseline[0])

    def test_product_and_core_changes_affect_their_actual_build_consumers(self):
        _, cases = self.fingerprints({"windows/src/lib.rs": "100644 blob " + "a" * 40})
        self.assertIn("product-input-changed", {d["reason"] for d in d.fingerprint_differences(
            cases["windows-x86::release.smoke.x86"], self.baseline[1]["windows-x86::release.smoke.x86"])})
        self.assertEqual(cases["core::learn_store_win"], self.baseline[1]["core::learn_store_win"])
        _, cases = self.fingerprints({"upstream/shanjie/core/src/lib.rs": "100644 blob " + "b" * 40})
        self.assertNotEqual(cases["core::learn_store_win"]["product"], self.baseline[1]["core::learn_store_win"]["product"])

    def test_private_and_shared_harnesses_invalidate_only_their_consumers(self):
        base = self.baseline[1]
        for path, expected in (
            ("tests/english_keys.cpp", {"windows-x64::full.english"}),
            ("tests/tsf_smoke.cpp", {"windows-x64::full.english", "windows-x64::full.add-word",
                                    "windows-x86::release.smoke.x86"}),
        ):
            with self.subTest(path=path):
                _, cases = self.fingerprints({path: "100644 blob " + "a" * 40})
                self.assertEqual({name for name in base if base[name] != cases[name]}, expected)

    def test_transitive_fixture_uses_the_provider_inputs(self):
        _, cases = self.fingerprints({"scripts/prepare-core.ps1": "100644 blob " + "a" * 40})
        name = "windows-x64::mixed.case"
        self.assertIn("fast.prepare-core", cases[name]["fixture"])
        self.assertIn("mixed.compile", cases[name]["fixture"])
        self.assertNotEqual(cases[name]["fixture"], self.baseline[1][name]["fixture"])

    def test_invocation_and_fixture_properties_participate_in_the_binding(self):
        for field, value in (("command", ["-Scenario", "new"]), ("setup", ["AnotherFixture"]),
                             ("cleanup", ["RuntimePayload"]), ("depends", ["full.payload"]),
                             ("requires", [])):
            with self.subTest(field=field):
                plan = copy.deepcopy(self.plan)
                row = next(r for r in plan["rows"] if r["name"] == "full.english")
                if field == "command":
                    row[field].extend(value)
                else:
                    row[field] = value
                _, cases = self.fingerprints(plan=plan)
                name = "windows-x64::full.english"
                self.assertNotEqual(cases[name]["invocation"], self.baseline[1][name]["invocation"])
                self.assertEqual(cases["core::learn_store_win"], self.baseline[1]["core::learn_store_win"])

    def test_environment_and_toolchain_have_distinct_reasons(self):
        name = "core::learn_store_win"
        for field, reason in (("rustc", "toolchain-changed"), ("ImageVersion", "environment-changed")):
            with self.subTest(field=field):
                plan = copy.deepcopy(self.plan)
                plan["validation_environment"][field] = "changed"
                _, cases = self.fingerprints(plan=plan)
                self.assertEqual([d["reason"] for d in d.fingerprint_differences(
                    cases[name], self.baseline[1][name])], [reason])

    def test_unknown_harness_and_fixture_cannot_be_reused(self):
        for field, value in (("command", ["-UnclassifiedDependency", "external.fixture"]), ("requires", ["Unknown"])):
            with self.subTest(field=field):
                plan = copy.deepcopy(self.plan)
                row = next(r for r in plan["rows"] if r["name"] == "full.english")
                if field == "command":
                    row[field].extend(value)
                else:
                    row[field] = value
                _, cases = self.fingerprints(plan=plan)
                self.assertIn("unknown_dependency", cases["windows-x64::full.english"])

    def test_history_rechecks_report_case_receipt_and_attempt(self):
        name, preset = "full.english", "windows-x64"
        commit, snapshot = "a" * 40, "b" * 32
        snapshot_hash = "c" * 64
        recipe = next(row for row in self.plan["rows"] if row["name"] == name)
        binding = self.baseline[1][f"{preset}::{name}"]
        path = f"diagnostic-{snapshot}/verify-x64-1/report.json"
        log_path = str(pathlib.PurePosixPath(path).with_name("junit.xml"))
        report = dict(schema="diagnostic-1", commit=commit, run_id="12", run_attempt=1, worktree_dirty=False,
                      release=dict(candidate_id=snapshot, snapshot_sha256=snapshot_hash), subcases=[],
                      results=[dict(name=name, preset=preset, status="passed", attempts=[
                          dict(status="passed", junit="D:/reports/junit.xml")])],
                      diagnostic_binaries=dict(runtime={"payload/x64/Featherkey.dll": "d" * 64},
                                               harnesses={name: "e" * 64}))
        data = {path: json.dumps(report).encode(),
                log_path: f'<testsuite><testcase name="{name}" status="run"/></testsuite>'.encode(),
                str(pathlib.PurePosixPath(path).with_name("ci-environment.json")):
                    json.dumps(self.plan["validation_environment"]).encode()}
        receipt = d.case_receipt(report, name, preset, recipe, path, data.__getitem__)
        origin = dict(preset=preset, name=name, run_id="12", commit=commit, fingerprint=binding,
                      evidence=dict(artifact="diagnostic-part-12-1-x64", report=path,
                                    report_sha256=sha256(data[path]), run_attempt=1, snapshot_id=snapshot, **receipt))
        archive = d.HistoricalReports(Mock(), self.root)
        with patch.object(archive, "run", return_value=dict(head_sha=commit, run_attempt=1)), \
             patch.object(archive, "plan", return_value={
                 "rows": [recipe], "diagnostic_fingerprints": {f"{preset}::{name}": binding}}), \
             patch.object(archive, "member", side_effect=lambda _, __, member: data[member]):
            self.assertTrue(archive.verify(origin)["evidence_verified"])
            for field, value, error in (("case_receipt_sha256", "f" * 64, "receipt or binary"),
                                        ("report_sha256", "f" * 64, "report hash"),
                                        ("run_attempt", 2, "attempt differs")):
                with self.subTest(field=field), self.assertRaisesRegex(ValueError, error):
                    archive.verify(dict(origin, evidence=dict(origin["evidence"], **{field: value})))
            data[log_path] = f'<testsuite><testcase name="{name}" status="notrun"/></testsuite>'.encode()
            with self.assertRaisesRegex(ValueError, "JUnit"):
                archive.verify(origin)

    def test_ci_only_delta_28e6e767_to_57499b47(self):
        # Exact paths and Git blobs from this pair, kept for shallow CI checkouts.
        delta = {
            ".github/workflows/release-resume.yml": ("b2d89e22d778c35f638a24c7c58f8a46fea14714", "f9bcd89522f3d4d9673d4232a3fcdda45cef41fc"),
            ".github/workflows/release-windows.yml": ("7c0b76b7f968b43fa1feaea12f5758fb11792dc8", "8f6a9f4dc55211b325c57201cf2597b3f0a9ed5d"),
            "docs/diagnostic-release.md": ("a4677be48502f9b99c96e9cc99c91992b4f5b304", "e6e2170b8ecb1abc9961207259264cb2970090d4"),
            "scripts/diagnostic_progress.py": ("2f0fa93149aa0223195ce1e0b1ec4ade89e3f99e", "215a08f7e905f4f9a33fecace14c1d9acb5eb0b8"),
            "scripts/test_diagnostic_progress.py": ("d81e2d469886ea36a7f9efa362742dabd0c41d9d", "2984637a8e9e77bdd260b4277c38e234d8dc6288"),
            "scripts/test_release.py": ("14318ba0da20e865c7a83776fcaac53407032c7a", "3b94b1a3814b606df06c2f5f937cc956a91c2426"),
        }
        old, new = "28e6e76771e8212ebc77edac45777353e29c99ac", "57499b475372867c7998104dbe9f7d3f08216e8c"
        try:
            trees = inputs.GitInputs(self.root, old), inputs.GitInputs(self.root, new)
        except subprocess.CalledProcessError:
            trees = self.git, self.git
        else:
            observed = subprocess.check_output(["git", "diff", "--name-only", old, new], text=True).splitlines()
            self.assertEqual(set(observed), set(delta))
        older, newer = [self.fingerprints({path: f"100644 blob {blobs[index]}" for path, blobs in delta.items()},
                                         source=trees[index])[1] for index in range(2)]
        changed = {case for case in older if older[case] != newer[case]}
        self.assertEqual(changed, {"windows-x64::fast.infrastructure"})
        history = dict(source_run_id="12", warnings=[], passed=[
            dict(preset=case.split("::", 1)[0], name=case.split("::", 1)[1], commit=old,
                 evidence_verified=True, fingerprint=binding, evidence={"report_sha256": "b" * 64})
            for case, binding in older.items()
        ])
        with patch.object(d, "input_fingerprints", return_value=newer):
            planned = d.plan_resume(copy.deepcopy(self.plan), history, self.root)
        self.assertEqual([job["id"] for job in planned["matrix"]], ["x64"])
        self.assertFalse(planned["matrix"][0]["product"])
        self.assertEqual(planned["native"][0]["tests"], ["fast.infrastructure"])
        self.assertIn("learn_store_win", {row["name"] for row in history["passed"]})


if __name__ == "__main__":
    unittest.main()
