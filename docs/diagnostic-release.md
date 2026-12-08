# Manual RELEASE diagnostics

Open the existing **release** workflow and select your working branch.

- **verify**: unchanged normal RELEASE acceptance, fail-fast.
- **diagnose**: build a fresh snapshot, run all eligible native CTest rows and Core binaries, retain failures. Packaging and publishing are disabled.
- **resume**: same diagnostic execution. Leave `resume_from_run_id` blank to automatically select the latest completed release run with non-expired report artifacts on this branch (skipping empty Plan failures). Optionally enter an explicit previous completed release run ID. If no automatic source exists, run diagnose first; no build starts. The source can be a different commit; historical passes are explicitly marked **prior-pass**, not current passes. Missing, failed, unexecuted and expired results run again. FAST/bootstrap and required CTest fixtures/dependencies run again. Product build and snapshot creation still use current source.
- **publish**: unchanged formal release process.

See the Diagnostic Summary job and `diagnostic-summary-*` artifact (JSON and Markdown). Raw JUnit, test results and logs are in `diagnostic-part-*` artifacts. Any test failure, blocked required row or infrastructure failure keeps the run red. A diagnostic run does not create a packaging permit, release evidence or release attestation. Run ordinary verify/publish to obtain current-source acceptance.

Diagnostics operate at the registered CTest row and Core binary boundaries; English and submission groups additionally collect independent subcase failures after cleanup. A failed prerequisite or unsafe cleanup may block dependent tests. A cancelled or timed-out runner cannot guarantee preservation of in-flight results. Resume is a development convenience, not proof that earlier passes remain valid on the new commit.
