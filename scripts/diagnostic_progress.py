"""Read-only historical progress and failure summaries, never release evidence."""
from __future__ import annotations

import argparse
import collections
import functools
import io
import json
import os
import pathlib
import re
import subprocess
import sys
import tarfile
import urllib.parse
import zipfile
from xml.etree import ElementTree

from diagnostic_inputs import (CASE_SCHEMA, GitInputs, bind_cases, case_environment,
                               core_invocation, fingerprint_catalog)

MAX_ARTIFACT = 64 * 1024 * 1024
MAX_REPORT = 16 * 1024 * 1024
REPORT = re.compile(r"(?:^|/)verify-(bootstrap|x(?:64|86)-[1-3])/report\.json$")
CORE = re.compile(r"(?:^|/)core/(core-[1-6])/receipt\.json$")
SOURCE_ONLY = frozenset(("infrastructure", "upstream-data", "prepare-core", "shared-unit", "windows-unit"))
DATA_ONLY = frozenset(("dist-data", "mixed-regression"))
ENVIRONMENT = (
    "ImageOS", "ImageVersion", "os", "machine", "workspace", "native_toolchain", "rustc", "cargo",
    "cmake", "pwsh", "python_sha256", "pwsh_sha256", "git_sha256", "logical_processors", "system_dlls",
)
ENVIRONMENT_OPTIONS = ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUST_TEST_THREADS", "TZ", "LANG",
                       "test_environment", "dotnet_sdk")


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def key(row):
    return row["preset"], row["name"]

def diagnostic_environment(env):
    from release_ci import digest

    if any(not env.get(field) for field in ENVIRONMENT):
        return None
    return digest({field: env.get(field) for field in ENVIRONMENT + ENVIRONMENT_OPTIONS})


def input_fingerprints(root, plan, compiler_environments=None, *, revision="HEAD"):
    inputs = GitInputs(root, revision)
    catalog, builds, native, core, rows = fingerprint_catalog(inputs, plan)
    plan["diagnostic_catalog"] = catalog
    plan["diagnostic_builds"] = builds
    return bind_cases(inputs, plan, native, core, rows, compiler_environments)


def fingerprint_differences(current, historic):
    if current.get("unknown_dependency") or historic.get("unknown_dependency"):
        return [dict(reason="unknown-dependency", inputs=[
            current.get("unknown_dependency") or historic.get("unknown_dependency")])]
    changes = []
    for field, reason in (("product", "product-input-changed"), ("harness", "harness-changed"),
                          ("fixture", "fixture-changed"), ("invocation", "invocation-changed"),
                          ("environment", "environment-changed"), ("toolchain", "toolchain-changed")):
        old, new = historic.get(field), current.get(field)
        if old is None or new is None or old != new:
            changed = sorted(k for k in old.keys() | new.keys() if old.get(k) != new.get(k)) if (
                isinstance(old, dict) and isinstance(new, dict)) else [field]
            changes.append(dict(reason=reason, inputs=changed))
    return changes


def plan_resume(plan, progress, root, compiler_environments=None, *, revision="HEAD"):
    from release_ci import core_partitions, declared_invocation, fixture_closure

    fingerprints = input_fingerprints(root, plan, compiler_environments, revision=revision)
    resume = bool(progress.get("source_run_id"))
    plan["diagnostic_fingerprints"] = fingerprints
    if not resume:
        return plan
    history = {key(row): row for row in progress["passed"]}
    prior = {}
    reasons = {}
    counts = dict(historical_passes=len(history), fingerprint_matches=0, fingerprint_mismatches=0,
                  missing_evidence=0, incompatible_environment=0, unknown_dependency=0)
    for case, current in fingerprints.items():
        identity = tuple(case.split("::", 1))
        historic = history.get(identity, {})
        recorded = historic.get("fingerprint", {})
        if current.get("unknown_dependency"):
            differences = fingerprint_differences(current, current)
            counts["unknown_dependency"] += 1
        elif not historic.get("evidence_verified") or recorded.get("schema") != CASE_SCHEMA:
            differences = [dict(reason="missing-evidence", inputs=[historic.get("evidence_error", "No verified historical pass")])]
            counts["missing_evidence"] += 1
        else:
            differences = fingerprint_differences(current, recorded)
            counts["fingerprint_matches" if not differences else "fingerprint_mismatches"] += 1
            counts["incompatible_environment"] += any(d["reason"] in ("environment-changed", "toolchain-changed")
                                                      for d in differences)
        if differences:
            reasons[case] = differences
        else:
            prior[identity] = historic

    active = []
    executed = set()
    rows = {key(row): row for row in plan["rows"]}
    for part in plan["native"]:
        preset = "windows-" + part["architecture"]
        pending = {name for name in part["tests"] if (preset, name) not in prior}
        if not pending:
            continue
        # Restore transitive explicit dependencies as well as CTest fixtures.
        while True:
            expanded = set(pending)
            fixtures = {f for name in pending for f in rows[preset, name]["requires"]}
            expanded.update(name for name in pending for name in rows[preset, name]["depends"])
            expanded.update(name for p, name in rows if p == preset and fixtures.intersection(
                rows[p, name]["setup"] + rows[p, name]["cleanup"]))
            if expanded == pending:
                break
            pending = expanded
        selected = dict(part, tests=sorted(pending))
        executed.update((preset, name) for name in fixture_closure(plan, selected))
        active.append(selected)
    core = core_partitions([name for part in plan["core"] for name in part["tests"] if ("core", name) not in prior])
    executed.update(("core", name) for part in core for name in part["tests"])
    plan["native"] = active
    plan["core"] = core
    plan["resume"] = True
    build = []
    for arch in ("x64", "x86"):
        preset = "windows-" + arch
        selected = [rows[p, name] for p, name in sorted(executed) if p == preset]
        if not selected:
            continue
        cases = {declared_invocation(row)["CaseId"] for row in selected}
        build.append(dict(id=arch, name=f"CTest {arch}", role="resume-native", phase="Verify", architecture=arch,
                          product=bool(cases - SOURCE_ONLY - DATA_ONLY),
                          ui=any(row["name"].startswith("release.ui.") for row in selected),
                          data=bool(cases - SOURCE_ONLY)))
    build.extend(dict(part, architecture="x64") for part in core)
    plan["matrix"] = build
    progress["passed"] = [row for identity, row in prior.items() if identity not in executed]
    for identity in executed & prior.keys():
        reasons["::".join(identity)] = [dict(reason="fixture-required", inputs=[identity[1]])]
    plan["diagnostic_reuse"] = dict(counts, needs_execution=len(executed),
                                    prior_pass=len(progress["passed"]), runners=len(build), reasons=reasons)
    return plan


def native_rows(report):
    bad_parents = {row.get("parent") for row in report.get("subcases", [])
                   if row.get("selected") and row.get("status") != "passed"}
    for row in report.get("results", []):
        if not row.get("name") or not row.get("preset"):
            continue
        status = row.get("status", "not-run")
        if status == "passed" and (row.get("name") in bad_parents
                                   or row.get("evidence_mode") == "reused"
                                   or row.get("core_result_reused")
                                   or row.get("core_reused_binaries")):
            status = "not-run"
        yield {**row, "status": status}
    for row in report.get("diagnostic_skipped", []):
        if row.get("name") and row.get("preset"):
            yield {**row, "status": "prior-pass"}


def core_rows(report):
    for row in report.get("results", []):
        if not row.get("name"):
            continue
        status = row.get("status", "not-run")
        if status == "passed" and (row.get("executed") is not True or row.get("reused")):
            status = "not-run"
        yield {**row, "preset": "core", "status": status}


def artifact_reports(data):
    """Read JSON members only, never extract old archives or execute old inputs."""
    def decode(name, content):
        name = name.replace("\\", "/")
        if REPORT.search(name) or CORE.search(name) or name.endswith("diagnostic-summary.json"):
            if len(content) > MAX_REPORT:
                raise ValueError("Oversized report")
            yield name, json.loads(content.decode("utf-8-sig"))

    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        for member in archive.infolist():
            if member.is_dir():
                continue
            name = member.filename.replace("\\", "/")
            if name.endswith(".tar"):
                if member.file_size > MAX_ARTIFACT:
                    raise ValueError("Oversized diagnostic archive")
                with tarfile.open(fileobj=io.BytesIO(archive.read(member)), mode="r:") as tar:
                    for item in tar:
                        if item.isfile() and (REPORT.search(item.name) or CORE.search(item.name)):
                            if item.size > MAX_REPORT:
                                raise ValueError("Oversized report")
                            with tar.extractfile(item) as stream:
                                yield from decode(item.name, stream.read())
            elif REPORT.search(name) or CORE.search(name) or name.endswith("diagnostic-summary.json"):
                if member.file_size > MAX_REPORT:
                    raise ValueError("Oversized report")
                yield from decode(name, archive.read(member))


def extract_passes(documents, run_id, commit):
    observations = collections.defaultdict(list)
    summaries = [(name, doc) for name, doc in documents
                 if name.endswith("diagnostic-summary.json")
                 and doc.get("schema") == "diagnostic-summary-1"
                 and str(doc.get("run_id")) == str(run_id) and doc.get("commit") == commit]
    if summaries:
        # Most recent complete diagnostic summary is authoritative for progress only.
        _, summary = max(summaries, key=lambda item: int(item[1].get("run_attempt", 0)))
        for row in summary.get("rows", []):
            if row.get("preset") and row.get("name"):
                observations[key(row)].append(row)
    else:
        for name, doc in documents:
            if doc.get("commit") != commit or doc.get("schema") not in (6, "diagnostic-1"):
                continue
            if REPORT.search(name):
                rows = native_rows(doc)
            elif CORE.search(name) and str(doc.get("run_id")) == str(run_id):
                rows = core_rows(doc)
            else:
                continue
            for row in rows:
                # Unresolved skips without the diagnostic summary do not carry forward.
                if row["status"] == "prior-pass":
                    row["status"] = "not-run"
                observations[key(row)].append(row)

    passed = []
    for (preset, name), rows in sorted(observations.items()):
        if any(row.get("status") not in ("passed", "prior-pass") for row in rows):
            continue
        origins = []
        for row in rows:
            if row["status"] == "passed":
                origin = {"run_id": str(run_id), "commit": commit}
                if row.get("fingerprint"):
                    origin.update(fingerprint=row["fingerprint"], evidence=row.get("evidence"))
                origins.append(origin)
            else:
                origin = row.get("origin", {})
                if re.fullmatch(r"[1-9][0-9]*", str(origin.get("run_id", ""))) and re.fullmatch(r"[0-9a-f]{40}", str(origin.get("commit", ""))):
                    carried = {"run_id": str(origin["run_id"]), "commit": origin["commit"]}
                    if origin.get("fingerprint"):
                        carried.update(fingerprint=origin["fingerprint"], evidence=origin.get("evidence"))
                    origins.append(carried)
        if len(origins) == len(rows):
            passed.append({"preset": preset, "name": name, **max(origins, key=lambda x: int(x["run_id"]))})
    return passed


def progress_artifact(item):
    name = item.get("name", "")
    return (not item.get("expired")
            and 0 < item.get("size_in_bytes", 0) <= MAX_ARTIFACT
            and (name.startswith(("release-ci-", "diagnostic-part-", "diagnostic-summary-"))
                 or re.match(r"failed-(?:release-prerequisites|x(?:64|86)-[1-3]|core-[1-6])-", name)))


def release_run(run):
    return (run and run.get("status") == "completed"
            and run.get("path", "").split("@")[0] == ".github/workflows/release.yml")


def run_artifacts(api, run_id):
    for page in range(1, 101):
        payload = api.request("GET", f"/actions/runs/{run_id}/artifacts?per_page=100&page={page}")
        artifacts = (payload or {}).get("artifacts", [])
        yield from artifacts
        if len(artifacts) < 100:
            break


def case_receipt(report, name, preset, row_spec, report_path, read):
    from release_ci import digest, validate_subcases
    from release_evidence import sha256

    directory = pathlib.PurePosixPath(report_path).parent
    if preset == "core":
        rows = [row for row in core_rows(report) if row["name"] == name]
    else:
        if report.get("plan_only") or report.get("worktree_dirty") is not False:
            raise ValueError("Native report was planned or did not use a clean checkout")
        rows = [row for row in native_rows(report) if key(row) == (preset, name)]
    if len(rows) != 1 or rows[0]["status"] != "passed":
        raise ValueError("No unique completed passing case receipt")
    row = rows[0]
    if preset == "core":
        if row.get("exit_code") != 0 or row.get("evidence_mode") != "executed":
            raise ValueError("Core test did not execute successfully")
        for stream in ("stdout", "stderr"):
            log_name = row[stream]
            if pathlib.PurePosixPath(log_name).name != log_name or sha256(read(str(directory / log_name))) != row[f"{stream}_sha256"]:
                raise ValueError("Core output hash differs from the receipt")
        binary = row.get("executable_sha256", "")
        bundle = report.get("bundle_sha256", "")
        if not all(re.fullmatch(r"[0-9a-f]{64}", value) for value in (binary, bundle, report["snapshot_sha256"])):
            raise ValueError("Missing sealed Core binary evidence")
        return dict(case_receipt_sha256=digest(row), executable_sha256=binary,
                    bundle_sha256=bundle, snapshot_sha256=report["snapshot_sha256"])

    validate_subcases(row_spec, report["subcases"], "executed")
    run = row["attempts"][-1]
    if run["status"] != "passed":
        raise ValueError("Native case did not execute successfully")
    junit_name = pathlib.PureWindowsPath(run["junit"]).name
    junit = read(str(directory / junit_name))
    tests = [test for test in ElementTree.fromstring(junit).iter("testcase") if test.get("name") == name]
    if (len(tests) != 1 or tests[0].get("status") not in ("run", "passed")
            or any(tests[0].find(tag) is not None for tag in ("failure", "error", "skipped"))):
        raise ValueError("JUnit does not record a completed passing case")
    snapshot = report["release"]["snapshot_sha256"]
    if not re.fullmatch(r"[0-9a-f]{64}", snapshot):
        raise ValueError("Missing sealed native snapshot evidence")
    artifacts = report.get("diagnostic_binaries", {})
    proof = dict(case_receipt_sha256=digest(row), junit_sha256=sha256(junit), snapshot_sha256=snapshot)
    if artifacts:
        from release_ci import declared_invocation
        harness = artifacts.get("harnesses", {}).get(name)
        if declared_invocation(row_spec)["HarnessPath"] and not re.fullmatch(r"[0-9a-f]{64}", harness or ""):
            raise ValueError("Missing native harness executable hash")
        proof["runtime_binary_hashes"] = artifacts.get("runtime", {})
        if harness:
            proof["executable_sha256"] = harness
    return proof


class HistoricalReports:
    """Read only authenticated diagnostic reports from the originals of prior passes."""
    def __init__(self, api, root):
        self.api = api
        self.root = root

    @functools.cache
    def run(self, run_id):
        data = self.api.request("GET", f"/actions/runs/{run_id}")
        if not release_run(data) or str(data.get("id")) != str(run_id):
            raise ValueError("Origin is not a completed release run")
        return data

    @functools.cache
    def artifacts(self, run_id):
        return {item["name"]: item for item in run_artifacts(self.api, run_id)}

    @functools.cache
    def archive_bytes(self, run_id, name):
        from release_evidence import sha256

        item = self.artifacts(run_id)[name]
        if item.get("expired") or not 0 < item.get("size_in_bytes", 0) <= MAX_ARTIFACT:
            raise ValueError(f"Unavailable artifact {name}")
        data = self.api.download_artifact(item["id"], max_bytes=MAX_ARTIFACT)
        if not data or item.get("digest") != "sha256:" + sha256(data):
            raise ValueError(f"Missing or invalid artifact digest for {name}")
        return data

    @functools.cache
    def archive(self, run_id, name):
        return zipfile.ZipFile(io.BytesIO(self.archive_bytes(run_id, name)))

    @functools.cache
    def member(self, run_id, name, path):
        archive = self.archive(run_id, name)
        if archive.getinfo(path).file_size > MAX_REPORT:
            raise ValueError("Oversized diagnostic report")
        return archive.read(path)

    @functools.cache
    def plan(self, run_id, attempt, snapshot, commit):
        for number in range(attempt, 0, -1):
            name = f"diagnostic-control-{run_id}-{number}"
            if name not in self.artifacts(run_id):
                continue
            plan = json.loads(self.member(run_id, name, "plan.json"))
            source = plan["source"]
            if (source["commit"] == commit and str(source["run_id"]) == run_id
                    and str(source["run_attempt"]) == str(number) and source["snapshot_id"] == snapshot):
                return plan
        raise ValueError("Missing original control plan for this snapshot")

    @functools.cache
    def legacy_bindings(self, run_id, attempt, snapshot, commit):
        check = subprocess.run(["git", "-C", str(self.root), "cat-file", "-e", f"{commit}^{{commit}}"],
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if check.returncode:
            subprocess.run(["git", "-C", str(self.root), "fetch", "--no-tags", "--no-recurse-submodules",
                            "--no-write-fetch-head", "--depth=1", "origin", commit],
                           env={**os.environ, "GIT_TERMINAL_PROMPT": "0"}, check=True)
        plan = self.plan(run_id, attempt, snapshot, commit).copy()
        return input_fingerprints(self.root, plan, revision=commit)

    def verify(self, candidate):
        from release_ci import digest
        from release_evidence import sha256

        run_id, commit = candidate["run_id"], candidate["commit"]
        evidence = candidate["evidence"]
        attempt = int(evidence["run_attempt"])
        artifact, path, snapshot = evidence["artifact"], evidence["report"], evidence["snapshot_id"]
        run = self.run(run_id)
        if (run["head_sha"] != commit or not re.fullmatch(r"[0-9a-f]{40}", commit)
                or not 0 < attempt <= int(run["run_attempt"])
                or not artifact.startswith(f"diagnostic-part-{run_id}-{attempt}-")):
            raise ValueError("Origin commit, run or attempt differs")
        data = self.member(run_id, artifact, path)
        if sha256(data) != evidence["report_sha256"]:
            raise ValueError("Origin report hash differs")
        report = json.loads(data)
        if report.get("commit") != commit or report.get("schema") != "diagnostic-1":
            raise ValueError("Origin report source or schema differs")
        preset, name = key(candidate)
        if preset == "core":
            if not CORE.search(path) or (str(report["run_id"]), int(report["run_attempt"]), report["snapshot_id"]) != (
                    run_id, attempt, snapshot):
                raise ValueError("Core receipt run, attempt or snapshot differs")
            env, spec = report["environment"], None
        else:
            if not REPORT.search(path) or report["release"]["candidate_id"] != snapshot:
                raise ValueError("Native case snapshot differs")
            if report.get("run_id") and (str(report["run_id"]), int(report["run_attempt"])) != (run_id, attempt):
                raise ValueError("Native case run or attempt differs")
            env = json.loads(self.member(run_id, artifact, str(pathlib.PurePosixPath(path).with_name("ci-environment.json"))))
            spec = None
        plan = self.plan(run_id, attempt, snapshot, commit)
        case = f"{preset}::{name}"
        recorded = plan["diagnostic_fingerprints"][case]
        if recorded["sha256"] != digest({k: v for k, v in recorded.items() if k != "sha256"}):
            raise ValueError("Original plan fingerprint hash differs")
        if preset == "core":
            if not any(name in part["tests"] for part in plan["core"] if part["id"] == report["shard"]):
                raise ValueError("Core case did not belong to the recorded assignment")
        else:
            spec = next(row for row in plan["rows"] if key(row) == (preset, name))
        receipt = case_receipt(report, name, preset, spec, path,
                               functools.partial(self.member, run_id, artifact))
        if preset == "core":
            actual = next(row for row in report["results"] if row["name"] == name)
            if actual["arguments"] != core_invocation(name, env)["arguments"]:
                raise ValueError("Core execution arguments differ from the recorded suite")
        if recorded.get("schema") == CASE_SCHEMA or "case_receipt_sha256" in evidence:
            if any(evidence.get(field) != value for field, value in receipt.items()):
                raise ValueError("Per-test receipt or binary evidence differs")
        if recorded.get("schema") == CASE_SCHEMA:
            binding = recorded
            if preset != "core" and (str(report.get("run_id")), str(report.get("run_attempt"))) != (run_id, str(attempt)):
                raise ValueError("Missing native report run or attempt")
        else:
            if not recorded.get("environment") or recorded["environment"] != diagnostic_environment(env):
                raise ValueError("Legacy execution environment could not be verified")
            binding = self.legacy_bindings(run_id, int(plan["source"]["run_attempt"]), snapshot, commit)[case]
        if candidate["fingerprint"] not in (recorded, binding):
            raise ValueError("Carried fingerprint differs from the original plan")
        if any(not binding.get(field) or binding[field] != value for field, value in case_environment(env).items()):
            raise ValueError("Origin toolchain or environment differs from its plan")
        return dict(candidate, fingerprint=binding, evidence={**evidence, **receipt}, evidence_verified=True)


def resolve_resume_run(api, branch, current_run_id, requested=""):
    """Choose an explicit run or the latest completed same-branch run with reports.

    Metadata only here: prior() still validates and reads the actual historical
    results. Never use a build/snapshot artifact or an empty Plan failure as progress.
    """
    requested = requested.strip()
    if requested:
        if not re.fullmatch(r"[1-9][0-9]*", requested) or requested == str(current_run_id):
            raise ValueError("Resume requires a different, numeric previous run ID")
        if not release_run(api.request("GET", f"/actions/runs/{requested}")):
            raise ValueError("Resume source must be a completed release workflow in this repository")
        return requested
    if not branch:
        raise ValueError("Automatic resume requires the current branch")
    for page in range(1, 4):
        query = urllib.parse.urlencode({"branch": branch, "status": "completed", "per_page": 100, "page": page})
        payload = api.request("GET", f"/actions/runs?{query}")
        runs = (payload or {}).get("workflow_runs", [])
        for run in runs:
            run_id = str(run.get("id", ""))
            if (not re.fullmatch(r"[1-9][0-9]*", run_id)
                    or run_id == str(current_run_id) or run.get("head_branch") != branch
                    or not release_run(run)):
                continue
            if any(progress_artifact(item) for item in run_artifacts(api, run_id)):
                return run_id
        if len(runs) < 100:
            break
    raise ValueError("No recent completed release run with available reports on this branch. Run diagnose first or supply an explicit run ID.")


def prior(run_id, root=None):
    progress = {"schema": "diagnostic-prior-1", "source_run_id": run_id, "passed": [], "warnings": []}
    if not run_id:
        return progress
    from release import GitHub
    if not re.fullmatch(r"[1-9][0-9]*", run_id) or run_id == os.environ.get("GITHUB_RUN_ID"):
        raise ValueError("Resume needs a different, completed numeric run ID")
    api = GitHub(os.environ["GITHUB_REPOSITORY"], os.environ["GH_TOKEN"])
    history = HistoricalReports(api, root or pathlib.Path.cwd())
    run = history.run(run_id)
    commit = run["head_sha"]
    progress["source_commit"] = commit
    documents = []
    summary_name = f"diagnostic-summary-{run_id}-{run['run_attempt']}"
    if summary_name in history.artifacts(run_id):
        try:
            summary = json.loads(history.member(run_id, summary_name, "diagnostic-summary.json"))
            if str(summary.get("run_attempt")) != str(run["run_attempt"]):
                raise ValueError("Summary attempt differs from the selected run")
            documents.append(("diagnostic-summary.json", summary))
        except (ValueError, OSError, KeyError, zipfile.BadZipFile) as exc:
            progress["warnings"].append(f"Unreadable artifact {summary_name}: {exc}")
    if not documents:
        # Raw reports still describe progress if the summary was never created.
        # Only a candidate with original per-case evidence can qualify for reuse.
        for name, item in history.artifacts(run_id).items():
            if name == summary_name or not progress_artifact(item):
                continue
            try:
                documents.extend((path, report) for path, report in
                                 artifact_reports(history.archive_bytes(run_id, name))
                                 if not path.endswith("diagnostic-summary.json"))
            except (ValueError, OSError, KeyError, zipfile.BadZipFile, tarfile.TarError) as exc:
                progress["warnings"].append(f"Unreadable artifact {name}: {exc}")
    for candidate in extract_passes(documents, run_id, commit):
        try:
            progress["passed"].append(history.verify(candidate))
        except (ValueError, OSError, KeyError, TypeError, IndexError, StopIteration,
                subprocess.CalledProcessError, zipfile.BadZipFile, ElementTree.ParseError) as exc:
            progress["passed"].append(dict(candidate, evidence_verified=False, evidence_error=str(exc)))
    if not progress["passed"]:
        progress["warnings"].append("No usable historical passes; all planned cases will run.")
    return progress


def summarize(control, reports, output, job_details=False):
    from release_evidence import sha256

    commit = os.environ["GITHUB_SHA"]
    run_id = os.environ["GITHUB_RUN_ID"]
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    jobs = json.loads(os.environ.get("JOB_RESULTS", "{}"))
    errors = []
    rows = []
    subcases = []
    warnings = []
    build = []
    reuse = None
    catalog = None
    build_inputs = None
    if job_details:
        from release import GitHub
        api = GitHub(os.environ["GITHUB_REPOSITORY"], os.environ["GH_TOKEN"])
        try:
            response = api.request("GET", f"/actions/runs/{run_id}/jobs?filter=latest&per_page=100") or {}
            jobs.update({job["name"]: {"result": job["conclusion"]} for job in response.get("jobs", [])
                         if job["name"].startswith(("Windows Release / ", "Windows Resume / "))
                         and job["conclusion"] not in (None, "skipped")
                         and job["name"].rsplit(" / ", 1)[-1] not in ("Diagnostic Summary", "CTest Merge", "Package")})
        except OSError as error:
            warnings.append(f"Could not read detailed GitHub job results: {error}")
    if not (control / "plan.json").is_file():
        prefix = f"diagnostic-control-{run_id}-"
        candidates = [
            (int(path.name.removeprefix(prefix)), path)
            for path in control.glob(prefix + "*")
            if path.name.removeprefix(prefix).isdigit() and (path / "plan.json").is_file()
        ]
        control = max((item for item in candidates if item[0] <= int(attempt)), default=(0, control))[1]
    plan_path = control / "plan.json"
    if not plan_path.is_file():
        errors.append("No sealed diagnostic plan: build, setup or snapshot creation did not complete.")
    else:
        plan = read_json(plan_path)
        if plan["source"]["commit"] != commit or str(plan["source"]["run_id"]) != run_id:
            raise ValueError("Diagnostic plan does not match this run")
        progress = read_json(control / "prior.json")
        warnings.extend(progress.get("warnings", []))
        historical = {key(row): row for row in progress.get("passed", [])}
        fingerprints = plan.get("diagnostic_fingerprints", {})
        reuse = plan.get("diagnostic_reuse")
        catalog = plan.get("diagnostic_catalog")
        build_inputs = plan.get("diagnostic_builds")
        catalog_rows = {key(row): row for row in plan.get("rows", [])}
        if plan.get("resume"):
            build = plan["matrix"]
            for (preset, name), origin in sorted(historical.items()):
                rows.append(dict(preset=preset, name=name, partition=None, status="prior-pass",
                                 reason="Historical pass with matching diagnostic inputs", origin=origin))
        parts = {p["id"]: p for p in plan["native"] + plan["core"]}
        latest = {}
        for directory in reports.glob(f"diagnostic-part-{run_id}-*"):
            match = re.fullmatch(r"diagnostic-part-" + re.escape(run_id) + r"-(\d+)-(.+)", directory.name)
            if match:
                number, part = int(match[1]), match[2]
                if part not in latest or number > latest[part][0]:
                    latest[part] = number, directory
        # The download action extracts a single artifact directly into reports.
        fallback = reports / "__missing__" if latest else reports
        for part, assignment in parts.items():
            preset = "core" if assignment["phase"] == "Core" else "windows-" + assignment["architecture"]
            owner = assignment["architecture"] if plan.get("resume") and preset != "core" else part
            number, folder = latest.get(owner, (0, fallback))
            pattern = f"**/core/{part}/receipt.json" if preset == "core" else f"**/verify-{part}/report.json"
            candidates = list(folder.glob(pattern))
            observed = {}
            environment = None
            proof = None
            if len(candidates) != 1:
                errors.append(f"{part}: expected one report, found {len(candidates)}")
            else:
                report = read_json(candidates[0])
                if report.get("commit") != commit or report.get("schema") != "diagnostic-1":
                    errors.append(f"{part}: report is not a current diagnostic result")
                else:
                    artifact = folder.name
                    if folder == reports:
                        number = int(report.get("run_attempt") or attempt)
                        artifact = f"diagnostic-part-{run_id}-{number}-{owner}"
                    record_path = candidates[0]
                    env_path = record_path.with_name("ci-environment.json")
                    env = report.get("environment", {}) if preset == "core" else (
                        read_json(env_path) if env_path.is_file() else {})
                    environment = case_environment(env)
                    proof = dict(artifact=artifact, report=record_path.relative_to(folder).as_posix(),
                                 report_sha256=sha256(record_path.read_bytes()), run_attempt=number,
                                 snapshot_id=plan["source"].get("snapshot_id"))
                    for row in (core_rows(report) if preset == "core" else native_rows(report)):
                        if row["preset"] == preset:
                            observed[row["name"]] = row
                    if report.get("status") != "passed":
                        errors.append(f"{part}: {report.get('failure') or report.get('status', 'failed')}")
                    for row in report.get("subcases", []):
                        if row.get("selected") and row.get("status") != "passed":
                            subcases.append({"partition": part, **row})
            for name in sorted(set(assignment["tests"]) | set(observed)):
                item = observed.get(name, {})
                status = item.get("status", "not-run")
                out = {"partition": part, "preset": preset, "name": name, "status": status,
                       "duration_seconds": item.get("duration_seconds"), "failure": item.get("failure"),
                       "reason": item.get("reason")}
                if status == "prior-pass":
                    origin = historical.get((preset, name))
                    if origin:
                        out["origin"] = {k: v for k, v in origin.items() if k not in ("preset", "name")}
                    else:
                        out["status"] = "not-run"
                        out["reason"] = "Missing prior-pass provenance"
                elif status not in ("passed", "failed", "not-run"):
                    out["status"] = "not-run"
                binding = fingerprints.get(f"{preset}::{name}")
                if (status == "passed" and binding and proof and environment
                        and all(value and binding.get(field) == value for field, value in environment.items())):
                    try:
                        receipt = case_receipt(report, name, preset, catalog_rows.get((preset, name)),
                                               proof["report"], lambda path: (folder / path).read_bytes())
                        out.update(fingerprint=binding, evidence={**proof, **receipt})
                    except (ValueError, OSError, KeyError, IndexError, ElementTree.ParseError) as error:
                        warnings.append(f"{preset}/{name} cannot be reused: {error}")
                rows.append(out)
    resume = plan_path.is_file() and plan.get("resume")
    required = ({"resume-tests"} if build else set()) if resume else {
        "build-x64", "build-x86", "prepare-core", "seal", "CTest"}
    job_failures = {name: job.get("result") for name, job in jobs.items()
                    if job.get("result") != "success" and (name in required or job.get("result") != "skipped")}
    counts = dict(collections.Counter(row["status"] for row in rows))
    failed = bool(errors or job_failures or counts.get("failed") or counts.get("not-run") or subcases)
    summary = {"schema": "diagnostic-summary-1", "commit": commit, "run_id": run_id, "run_attempt": attempt,
               "release_acceptance": False, "status": "failed" if failed else "diagnostic-complete",
               "counts": counts, "rows": rows, "subcases": subcases, "errors": errors,
               "job_failures": job_failures, "warnings": warnings, "build": build}
    if reuse is not None:
        summary["reuse"] = reuse
    if catalog is not None:
        summary["catalog_fingerprint"] = catalog
        summary["build_fingerprints"] = build_inputs
    write_json(output / "diagnostic-summary.json", summary)
    lines = ["# RELEASE diagnostic report", "", f"Commit: {commit}",
             "", "**Diagnostic only. Historical passes are not current acceptance. Packaging and publication are disabled.**", "",
             "| Current pass | Historical pass (skipped) | Failed | Not run / blocked |",
             "| ---: | ---: | ---: | ---: |",
             f"| {counts.get('passed', 0)} | {counts.get('prior-pass', 0)} | {counts.get('failed', 0)} | {counts.get('not-run', 0)} |",
             "", "## Failed or blocked cases", ""]
    def clean(value):
        return str(value or "").replace("|", r"\|").replace("\r", " ").replace("\n", " ")[:300]
    if reuse is not None:
        lines += ["", "## Resume input comparison", "",
                  f"- Historical passes {reuse['historical_passes']}",
                  f"- Matching fingerprints {reuse['fingerprint_matches']}, differing fingerprints {reuse['fingerprint_mismatches']}",
                  f"- Missing evidence {reuse['missing_evidence']}, incompatible environments or toolchains {reuse['incompatible_environment']}",
                  f"- Unknown dependencies {reuse['unknown_dependency']}",
                  f"- Execute {reuse['needs_execution']}, prior-pass {reuse['prior_pass']}, matrix runners {reuse['runners']}", "",
                  "Per-case reasons and changed dependencies are in the summary JSON.", ""]
    for row in rows:
        if row["status"] not in ("passed", "prior-pass"):
            lines.append(f"- {clean(row['partition'])}: {clean(row['name'])} ({row['status']}) — {clean(row.get('failure') or row.get('reason'))}")
    lines += ["", "## Failed or incomplete subcases", ""]
    for row in subcases:
        lines.append(f"- {clean(row['partition'])}: {clean(row.get('parent'))} {clean(row.get('parameters'))} ({clean(row.get('status'))})")
    lines += ["", "## Job / infrastructure errors and resume warnings", ""]
    for name, status in job_failures.items():
        lines.append(f"- {clean(name)}: {clean(status)}")
    for message in errors + warnings:
        lines.append("- " + clean(message))
    lines += ["", "Full JSON, JUnit and individual logs are in diagnostic artifacts. Run ordinary verify before release.", ""]
    markdown = "\n".join(lines)
    (output / "diagnostic-summary.md").write_text(markdown, encoding="utf-8")
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as stream:
            stream.write(markdown)
    return 1 if failed else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    resolve = sub.add_parser("resolve")
    resolve.add_argument("--branch", required=True)
    resolve.add_argument("--run-id", default="")
    load = sub.add_parser("prior")
    load.add_argument("--run-id")
    load.add_argument("--output", type=pathlib.Path, required=True)
    bind = sub.add_parser("bind")
    bind.add_argument("--catalog", type=pathlib.Path, required=True)
    bind.add_argument("--control", type=pathlib.Path, required=True)
    bind.add_argument("--run-id")
    report = sub.add_parser("summarize")
    report.add_argument("--control", type=pathlib.Path, required=True)
    report.add_argument("--reports", type=pathlib.Path, required=True)
    report.add_argument("--output", type=pathlib.Path, required=True)
    report.add_argument("--job-details", action="store_true")
    args = parser.parse_args()
    if args.command == "resolve":
        from release import GitHub
        api = GitHub(os.environ["GITHUB_REPOSITORY"], os.environ["GH_TOKEN"])
        try:
            print(resolve_resume_run(api, args.branch, os.environ["GITHUB_RUN_ID"], args.run_id))
        except ValueError as exc:
            print(str(exc), file=sys.stderr)
            return 1
        return 0
    if args.command == "prior":
        write_json(args.output, prior(args.run_id))
        return 0
    if args.command == "bind":
        progress = prior(args.run_id)
        builder_path = args.control / "build-environments.json"
        builders = read_json(builder_path) if builder_path.is_file() else None
        plan = plan_resume(read_json(args.catalog), progress, pathlib.Path.cwd(), builders)
        write_json(args.control / "plan.json", plan)
        write_json(args.control / "prior.json", progress)
        return 0
    return summarize(args.control, args.reports, args.output, args.job_details)


if __name__ == "__main__":
    sys.exit(main())
