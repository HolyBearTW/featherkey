# Manual RELEASE diagnostics

Open the existing **release** workflow and select your working branch.

The **Plan** job runs on Windows for resume and on Ubuntu for the other modes. It resolves the source run, validates the CTest and Core catalogs, and uploads the control artifact before any resume test jobs start. **Windows Resume** uses that plan to run the selected matrix and summarize the results. An empty matrix goes straight to the diagnostic summary. **Windows Release** handles verify, diagnose, and publish.

- **verify**: unchanged normal RELEASE acceptance, fail-fast.
- **diagnose**: build a fresh snapshot, run all eligible native CTest rows and Core binaries, retain failures. Packaging and publishing are disabled.
- **resume**: leave `resume_from_run_id` blank to use the latest completed release run on this branch with available reports, or specify a completed run in the same repository. Run diagnose first if no source is available. The Windows plan validates the checkout and CTest catalog, then decides which tests to run. A historical pass becomes **prior-pass** only when its test and build inputs, invocation, fixtures, and runner fingerprints match. Cases with missing or different fingerprints execute.
- **publish**: unchanged formal release process.

See the Diagnostic Summary job and `diagnostic-summary-*` artifact (JSON and Markdown). Raw JUnit, test results and logs are in `diagnostic-part-*` artifacts. Any test failure, blocked required row or infrastructure failure keeps the run red. A diagnostic run does not create a packaging permit, release evidence or release attestation. Run ordinary verify/publish to obtain current-source acceptance.

Resume starts runners for the remaining work. Each runner builds and verifies its inputs from the current checkout and seals them in a diagnostic snapshot. Native jobs build the selected CTest harnesses and the runtime they consume. The x86 smoke fixture also needs the x64 broker and shared data. Core jobs compile only their assigned binaries. Cargo checks the fingerprints of compilation units restored from a compatible cache.

FAST and the mixed-input bootstrap use the same per-case selection. Fixtures and explicit dependencies needed by this run execute before their consumers. Summary JSON records the original commit, run, report digest and matching input fingerprint for each prior pass. The report lists the scheduled builds. PowerShell timing logs and CTest reports record time spent in executed phases.

Resume records the catalog and build inputs separately from each case fingerprint. Case fingerprints bind their product inputs, harness, transitive fixtures, invocation, toolchain and runner environment. CI and diagnostic source changes affect the infrastructure cases that exercise them. The summary gives a reason and dependency list for each case scheduled again. Legacy passes can be compared with the current schema when their original catalog, source tree, run and case evidence can be verified.

Diagnostics operate at the registered CTest row and Core binary boundaries. English and submission groups additionally collect independent subcase failures after cleanup. A failed prerequisite or unsafe cleanup may block dependent tests. Cancelled or timed-out runners may leave incomplete reports.
