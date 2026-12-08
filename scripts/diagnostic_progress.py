"""Read-only historical progress and failure summaries, never release evidence."""
from __future__ import annotations

import argparse
import collections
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

MAX_ARTIFACT = 64 * 1024 * 1024
MAX_REPORT = 16 * 1024 * 1024
REPORT = re.compile(r"(?:^|/)verify-(bootstrap|x(?:64|86)-[1-3])/report\.json$")
CORE = re.compile(r"(?:^|/)core/(core-[1-6])/receipt\.json$")
HARNESS = {
    "tsf-smoke-standard": "tsf_smoke.cpp", "tsf-smoke-cold": "tsf_smoke.cpp",
    "add-word": "add_word_popup.cpp", "english-keys": "english_keys.cpp",
    "submission": "submission.cpp", "private-tsf": "tsf_compat.cpp",
    "private-popup": "popup_lifecycle.cpp", "mode-smoke": "mode_button_smoke.cpp",
    "interaction": "windows_interaction.cpp", "candidate-host": "candidate_host_smoke.cpp",
}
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


def input_fingerprints(root, plan, compiler_environments=None):
    from release_ci import declared_invocation, digest

    entries = subprocess.check_output(["git", "-C", str(root), "ls-tree", "-r", "-z", "HEAD"]).decode().split("\0")
    tree = {path: identity for identity, path in (entry.split("\t", 1) for entry in entries if entry)}
    product_dirs = ("windows/", "shared/", "ui/", "tests/")
    common = {path: blob for path, blob in tree.items() if not path.startswith(product_dirs + ("docs/",))
              and path not in ("README.md", "Changelog.md", "UPSTREAM-CHANGES.md")}
    product = {**common, **{path: blob for path, blob in tree.items()
                           if path.startswith(product_dirs[:3])}}
    external_harnesses = {f"tests/{name}" for name in HARNESS.values()}
    infrastructure = {"tests/test_infrastructure.ps1", "tests/release_guard.ps1", "tests/release_parallel.ps1"}
    test_inputs = {path: blob for path, blob in tree.items() if path.startswith("tests/")
                   and path not in external_harnesses | infrastructure}
    environment = diagnostic_environment(plan["validation_environment"])
    compatible_builds = {arch for arch, env in (compiler_environments or {}).items()
                         if diagnostic_environment(env or {}) == environment}

    fingerprints = {}
    for row in plan["rows"]:
        case = declared_invocation(row)["CaseId"]
        if case in ("upstream-data", "prepare-core"):
            sources = common
        elif case == "infrastructure":
            sources = tree
        else:
            sources = {**product, **test_inputs}
            if case in HARNESS:
                path = f"tests/{HARNESS[case]}"
                sources[path] = tree[path]
            elif case not in SOURCE_ONLY | DATA_ONLY | {
                "runtime-payload", "core-recovery", "ui-verify", "ui-setup", "ui-startup",
                "ui-disabled", "ui-models",
            }:
                sources.update({path: tree[path] for path in external_harnesses})
            if case and case.startswith("ui-"):
                sources.update({path: blob for path, blob in tree.items() if path.startswith("docs/")})
        inputs = digest(sources)
        invocation = digest({k: v for k, v in row.items() if k not in ("cost", "classification")})
        builders = {"x64", row["preset"].removeprefix("windows-")} if case not in SOURCE_ONLY else set()
        case_env = environment if compiler_environments is None or builders <= compatible_builds else None
        fingerprints["::".join(key(row))] = dict(inputs=inputs, invocation=invocation, environment=case_env)
    core_inputs = digest({**common, "test_tree": tree["upstream/shanjie"]})
    for part in plan["core"]:
        for name in part["tests"]:
            fingerprints[f"core::{name}"] = dict(inputs=core_inputs, environment=(
                environment if compiler_environments is None or "core" in compatible_builds else None),
                invocation=digest({"name": name, "target": "lib" if name == "core" else "test",
                                   "profile": "release", "arch": "x64"}))
    return {case: {**binding, "sha256": digest(binding)} for case, binding in fingerprints.items()}


def plan_resume(plan, progress, root, compiler_environments=None):
    from release_ci import core_partitions, declared_invocation, fixture_closure

    fingerprints = input_fingerprints(root, plan, compiler_environments)
    resume = bool(progress.get("source_run_id"))
    plan["diagnostic_fingerprints"] = fingerprints
    if not resume:
        return plan
    prior = {key(row): row for row in progress["passed"]
             if row.get("fingerprint", {}).get("environment") and row.get("evidence")
             and row["fingerprint"] == fingerprints.get("::".join(key(row)))}
    rejected = len(progress["passed"]) - len(prior)
    if rejected:
        progress["warnings"].append(f"{rejected} historical passes had missing or different input fingerprints.")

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


def prior(run_id):
    progress = {"schema": "diagnostic-prior-1", "source_run_id": run_id, "passed": [], "warnings": []}
    if not run_id:
        return progress
    from release import GitHub
    if not re.fullmatch(r"[1-9][0-9]*", run_id) or run_id == os.environ.get("GITHUB_RUN_ID"):
        raise ValueError("Resume needs a different, completed numeric run ID")
    api = GitHub(os.environ["GITHUB_REPOSITORY"], os.environ["GH_TOKEN"])
    run = api.request("GET", f"/actions/runs/{run_id}")
    if not release_run(run):
        raise ValueError("Resume source must be a completed release workflow in this repository")
    commit = run["head_sha"]
    progress["source_commit"] = commit
    documents = []
    for page in range(1, 101):
        payload = api.request("GET", f"/actions/runs/{run_id}/artifacts?per_page=100&page={page}")
        artifacts = (payload or {}).get("artifacts", [])
        for item in artifacts:
            name = item["name"]
            if not (name.startswith(("release-ci-", "diagnostic-part-", "diagnostic-summary-"))
                    or re.match(r"failed-(?:release-prerequisites|x(?:64|86)-[1-3]|core-[1-6])-", name)):
                continue
            if item.get("expired") or item.get("size_in_bytes", MAX_ARTIFACT + 1) > MAX_ARTIFACT:
                progress["warnings"].append(f"Skipped unavailable or oversized artifact {name}; missing rows will run.")
                continue
            try:
                data = api.download_artifact(item["id"], max_bytes=MAX_ARTIFACT)
                if data is None:
                    raise ValueError("Artifact unavailable")
                from release_evidence import sha256
                if item.get("digest") and item["digest"] != "sha256:" + sha256(data):
                    raise ValueError("Artifact digest differs from GitHub metadata")
                documents.extend(artifact_reports(data))
            except (ValueError, OSError, zipfile.BadZipFile, tarfile.TarError) as exc:
                progress["warnings"].append(f"Unreadable artifact {name}: {exc}; missing rows will run.")
        if len(artifacts) < 100:
            break
    progress["passed"] = extract_passes(documents, run_id, commit)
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
        for part, assignment in parts.items():
            preset = "core" if assignment["phase"] == "Core" else "windows-" + assignment["architecture"]
            owner = assignment["architecture"] if plan.get("resume") and preset != "core" else part
            number, folder = latest.get(owner, (0, reports / "__missing__"))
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
                    record_path = candidates[0]
                    env_path = record_path.with_name("ci-environment.json")
                    env = report.get("environment", {}) if preset == "core" else (
                        read_json(env_path) if env_path.is_file() else {})
                    environment = diagnostic_environment(env)
                    proof = dict(artifact=folder.name, report=record_path.relative_to(folder).as_posix(),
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
                if status == "passed" and binding and environment and binding["environment"] == environment:
                    out.update(fingerprint=binding, evidence=proof)
                rows.append(out)
    resume = plan_path.is_file() and plan.get("resume")
    required = ({"resume-plan", "resume-tests"} if build else {"resume-plan"}) if resume else {
        "build-x64", "build-x86", "prepare-core", "seal", "CTest"}
    job_failures = {name: job.get("result") for name, job in jobs.items()
                    if job.get("result") != "success" and (name in required or job.get("result") != "skipped")}
    counts = dict(collections.Counter(row["status"] for row in rows))
    failed = bool(errors or job_failures or counts.get("failed") or counts.get("not-run") or subcases)
    summary = {"schema": "diagnostic-summary-1", "commit": commit, "run_id": run_id, "run_attempt": attempt,
               "release_acceptance": False, "status": "failed" if failed else "diagnostic-complete",
               "counts": counts, "rows": rows, "subcases": subcases, "errors": errors,
               "job_failures": job_failures, "warnings": warnings, "build": build}
    write_json(output / "diagnostic-summary.json", summary)
    lines = ["# RELEASE diagnostic report", "", f"Commit: {commit}",
             "", "**Diagnostic only. Historical passes are not current acceptance. Packaging and publication are disabled.**", "",
             "| Current pass | Historical pass (skipped) | Failed | Not run / blocked |",
             "| ---: | ---: | ---: | ---: |",
             f"| {counts.get('passed', 0)} | {counts.get('prior-pass', 0)} | {counts.get('failed', 0)} | {counts.get('not-run', 0)} |",
             "", "## Failed or blocked cases", ""]
    def clean(value):
        return str(value or "").replace("|", r"\|").replace("\r", " ").replace("\n", " ")[:300]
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
