#!/usr/bin/env python3
"""Allowlisted exact-source diagnostics executed by the hosted CI lane."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
if os.environ.get("GITHUB_ACTIONS") != "true":
    raise SystemExit("Project Graph suites require GitHub Actions")
root = Path(__file__).resolve().parents[2]
os.chdir(root)
selection = json.loads(Path("scripts/project-graph/lane.json").read_text())
if set(selection) != {"suite"} or selection["suite"] not in {"contracts", "store", "lockfile", "fuzz-lock", "full"}:
    raise SystemExit("unknown Project Graph suite")
if len(sys.argv) != 2:
    raise SystemExit("expected one bounded suite selector")
requested = sys.argv[1]
if requested in {"native-master", "replay-fence", "replay-workflow"} and os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch":
    suite = requested
elif requested in {"auto", selection["suite"]}:
    suite = selection["suite"]
else:
    raise SystemExit("suite request does not match committed selector")
out = root / "verification/project-graph"
out.mkdir(parents=True, exist_ok=True)
sha = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
if sha != (os.environ.get("EXPECTED_SHA") or os.environ["GITHUB_SHA"]):
    raise SystemExit("checkout does not match expected source SHA")
start = time.monotonic()
report = {"schema_version": 1, "role": "project-graph", "source_sha": sha, "workflow_sha": os.environ["GITHUB_SHA"], "contract_sha": "26602e4b25929be869d69ef28fef4dd9713180d7", "workflow": os.environ.get("GITHUB_WORKFLOW"), "run_id": os.environ.get("GITHUB_RUN_ID"), "attempt": os.environ.get("GITHUB_RUN_ATTEMPT"), "job": os.environ.get("GITHUB_JOB"), "event": os.environ.get("GITHUB_EVENT_NAME"), "suite": suite, "scope": "lock-resolution-only" if suite == "lockfile" else "portable-model-not-native", "native": False, "outcome": "UNKNOWN", "requested_tests": 0, "executed_tests": 0, "ignored_tests": 0, "job_id": None, "runtime_versions": {}, "steps": []}
def run(name, command, print_output=True, check=True):
    report["active_step"] = name
    result = subprocess.run(command, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    (out / (name + ".log")).write_text(result.stdout)
    if print_output:
        print(result.stdout, flush=True)
    report["steps"].append({"name": name, "command": command, "exit_code": result.returncode})
    if result.returncode and check:
        raise RuntimeError(name + " failed")
    return result.stdout
try:
    report["runtime_versions"]["rustc"] = subprocess.check_output(["rustc", "--version"], text=True).strip()
    report["lock_sha256_before"] = hashlib.sha256(Path("Cargo.lock").read_bytes()).hexdigest()
    if suite == "fuzz-lock":
        run("fuzz-lock", [sys.executable, "scripts/project-graph/fuzz-lane.py", "resolve"])
        report["outcome"] = "LOCKFILE_RESOLVED_NOT_TESTED"
    elif suite == "replay-workflow":
        report["scope"] = "broker-workflow-continuity-fixture-only"
        tests = [
            "learned_workflow_infers_input_verifies_replays_promotes_and_executes",
            "repeated_workflows_surface_suggestions_compile_and_resurface_after_new_evidence",
        ]
        report["requested_tests"] = len(tests)
        for index, test in enumerate(tests):
            output = run(f"workflow-continuity-{index}", ["cargo", "test", "--locked", "-p", "semwright-core",
                         "--test", "broker_contract", test, "--", "--exact"])
            summaries = re.findall(r"^test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;", output, re.MULTILINE)
            if summaries != [("1", "0", "0")]:
                raise RuntimeError("workflow continuity test did not execute exactly once")
            report["executed_tests"] += 1
        report["outcome"] = "PASS"
    elif suite == "replay-fence":
        report["scope"] = "broker-lifetime-replay-fence-fixture-only"
        command = ["cargo", "test", "--locked", "-p", "semwright-core", "--test", "provider_runtime"]
        inventory = run("provider-runtime-inventory", [*command, "--", "--list"])
        names = set(re.findall(r"^([^\r\n]+): test$", inventory, re.MULTILINE))
        required = {
            "replay_fence_refuses_completed_same_session_request_without_reexecuting",
            "replay_fence_reserves_request_id_before_first_future_poll",
            "replay_fence_dropped_unpolled_future_is_never_replayed_blindly",
            "replay_fence_blocks_replay_while_original_provider_is_running",
            "replay_fence_keeps_distinct_sessions_independent",
            "replay_fence_keeps_uncertainty_after_broker_shutdown",
            "revoking_session_cancels_unpolled_direct_call_before_dispatch",
            "revoking_session_cancels_dispatched_direct_call_with_uncertain_outcome",
            "revoking_session_cancels_dispatched_session_executor_call",
            "revoking_unrelated_session_preserves_running_direct_call",
            "revoking_retained_session_executor_refuses_followup_execution_and_describe",
            "revoking_unrelated_session_preserves_another_executor_lease",
            "executor_lease_capacity_fails_closed_and_releases_on_drop",
            "shutdown_cancels_unpolled_direct_call_without_dispatch",
            "shutdown_revokes_executor_leases_and_refuses_new_direct_requests",
        }
        if not required.issubset(names):
            raise RuntimeError("replay and revocation test inventory is incomplete")
        bound_tests = [
            "provider_mounts::tests::bound_request_replay_never_dispatches_a_second_provider_effect",
            "provider_mounts::tests::owner_operation_issuer::bound_native_dispatch_receives_real_core_authority_and_retains_its_gate",
            "provider_mounts::tests::owner_operation_issuer::owner_change_after_dispatch_but_before_acquire_prevents_guarded_action",
            "operation_permits::tests::session_revocation_closes_only_its_admitted_scopes",
        ]
        report["requested_tests"] = len(names) + len(bound_tests)
        output = run("provider-runtime", [*command, "--", "--nocapture"], check=False)
        provider_exit = report["steps"][-1]["exit_code"]
        summaries = re.findall(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", output, re.MULTILINE)
        if len(summaries) != 1:
            raise RuntimeError("provider-runtime test summary missing or ambiguous")
        passed, failed, ignored = map(int, summaries[0])
        bound_passed = bound_failed = bound_ignored = 0
        bound_exit = False
        for index, test in enumerate(bound_tests):
            bound = run(f"bound-authority-{index}", ["cargo", "test", "--locked", "-p", "semwright-core",
                        "--lib", test, "--", "--exact"], check=False)
            bound_exit |= bool(report["steps"][-1]["exit_code"])
            bound_summaries = re.findall(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;", bound, re.MULTILINE)
            if len(bound_summaries) != 1:
                raise RuntimeError("bound authority test summary missing or ambiguous")
            one_passed, one_failed, one_ignored = map(int, bound_summaries[0])
            bound_passed += one_passed
            bound_failed += one_failed
            bound_ignored += one_ignored
        report.update(executed_tests=passed + failed + bound_passed + bound_failed,
                      ignored_tests=ignored + bound_ignored, failed_tests=failed + bound_failed)
        if (provider_exit or bound_exit or passed != len(names) or failed or ignored
                or bound_passed != len(bound_tests) or bound_failed or bound_ignored):
            raise RuntimeError("replay and revocation fixture tests did not all pass")
        report["outcome"] = "PASS"
    elif suite == "native-master":
        report["scope"] = "native-provenance-and-voice-admission-contracts-no-media-execution"
        run("native-master-format", ["cargo", "fmt", "-p", "semwright-core", "-p", "semwright-driver-host",
                                     "-p", "semwright-project-graph", "--", "--check"])
        roster = [
            ("host-mux-identity", "semwright-driver-host",
             "native_mux::tests::only_the_original_successful_typed_mux_child_can_corroborate_a_result"),
            ("host-voice-launch-authority", "semwright-driver-host",
             "voice_alignment::tests::alignment_launcher_requires_the_original_typed_work"),
            ("host-voice-owner-operation", "semwright-driver-host",
             "voice_alignment::tests::one_execute_cannot_collect_or_cancel_another_executes_alignment_job"),
            ("host-voice-script-roster", "semwright-driver-host",
             "voice_profile_scripts::tests::host_voice_scripts_stage_only_the_exact_roster"),
            ("host-voice-script-tamper", "semwright-driver-host",
             "voice_profile_scripts::tests::host_voice_scripts_reject_changed_bytes_without_leaving_a_mount"),
            ("host-voice-script-scope", "semwright-driver-host",
             "voice_profile_scripts::tests::missing_host_voice_scripts_only_block_the_selected_launcher"),
            ("host-voice-script-capsule", "semwright-driver-host",
             "profile_observation::tests::capture_digest_binds_instance_identity_and_observed_originals"),
            ("host-voice-checkpoint", "semwright-driver-host",
             "voice_profile_scripts::tests::host_voice_checkpoint_retains_only_the_exact_verified_bytes"),
            ("host-voice-checkpoint-tamper", "semwright-driver-host",
             "voice_profile_scripts::tests::host_voice_checkpoint_discards_partial_or_unpinned_copies"),
            ("linux-confined-copy", "semwright-platform-linux-sys",
             "filesystem::tests::confined_exact_copy_checks_source_scope_and_length"),
            ("linux-confined-copy-path-replacement", "semwright-platform-linux-sys",
             "filesystem::tests::confined_exact_copy_rejects_path_replacement_during_copy"),
            ("host-voice-result", "semwright-driver-host",
             "voice_alignment::tests::matches_only_the_host_child_and_its_original_stdout"),
            ("host-voice-launch-inputs", "semwright-driver-host",
             "voice_alignment::tests::rejects_swapped_args_stdin_timeout_and_duplicate_launcher"),
            ("host-voice-terminal", "semwright-driver-host",
             "voice_alignment::tests::failure_and_a_terminal_without_the_original_job_cannot_be_substituted"),
            ("broker-voice-admission", "semwright-core",
             "provider_mounts::tests::ready_voice_mount_refuses_unobserved_or_foreign_provider_before_allocation"),
            ("broker-mux-audit", "semwright-core",
             "audit::tests::completed_mlts_bind_arguments_and_result_across_audit_reopen"),
            ("broker-source-mount", "semwright-core",
             "project_graph::native_source::tests::observation_cannot_substitute_a_project_version_or_locator"),
            ("broker-master-source", "semwright-core",
             "project_graph::native_source::tests::master_observation_is_closed_and_keeps_the_original_revision"),
            ("broker-source-reopen", "semwright-core",
             "project_graph::native_source::tests::reconciliation_is_monotone_and_retains_one_native_locator_after_reopen"),
            ("broker-master-reopen", "semwright-core",
             "project_graph::native_source::native_master::tests::records_the_two_consumed_media_revisions_once_and_reopens_the_master"),
            ("broker-master-private-dir", "semwright-core",
             "project_graph::native_source::native_master::tests::master_store_refuses_a_non_private_directory_before_creating_a_database"),
            ("graph-cause-path", "semwright-project-graph",
             "stale_provenance_follows_the_exact_visible_pins_to_the_changed_revision"),
            ("broker-owner-provenance", "semwright-core",
             "project_provenance_reopens_only_owner_mapped_native_resources", "--test", "project_graph"),
        ]
        report["requested_tests"] = len(roster)
        for label, package, test, *target in roster:
            if not target:
                target = ["--test", "graph"] if package == "semwright-project-graph" else ["--lib"]
            output = run(label, ["cargo", "test", "--locked", "-p", package, *target, test, "--", "--exact"])
            matched = re.findall(r"^test result: ok\. (\d+) passed; (\d+) failed; (\d+) ignored;", output, re.MULTILINE)
            if matched != [("1", "0", "0")]:
                raise RuntimeError(label + " did not execute exactly one passing test")
            report["executed_tests"] += 1
        report["outcome"] = "PASS"
    elif suite == "lockfile":
        run("resolve-lock", ["cargo", "metadata", "--format-version", "1"], False)
        (out / "Cargo.lock").write_bytes(Path("Cargo.lock").read_bytes())
        report["outcome"] = "LOCKFILE_RESOLVED_NOT_TESTED"
        # Cargo metadata includes runner paths, not useful final evidence.
        (out / "resolve-lock.log").unlink()
    else:
        features = ["--features", "store"] if suite in {"store", "full"} else []
        package = ["--locked", "-p", "semwright-project-graph"]
        run("format", ["cargo", "fmt", "-p", "semwright-project-graph", "--", "--check"])
        inventory = run("inventory", ["cargo", "test", *package, *features, "--all-targets", "--", "--list"])
        expected_tests = len(re.findall(r"^.+: test$", inventory, re.MULTILINE))
        report["requested_tests"] = expected_tests
        if expected_tests < (36 if suite in {"store", "full"} else 29):
            raise RuntimeError("missing graph test inventory")
        tests = run("tests", ["cargo", "test", *package, *features, "--all-targets"], check=False)
        summaries = re.findall(r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out;", tests, re.MULTILINE)
        passed = sum(int(x[0]) for x in summaries)
        failed = sum(int(x[1]) for x in summaries)
        ignored = sum(int(x[2]) for x in summaries)
        report.update(executed_tests=passed + failed, ignored_tests=ignored, failed_tests=failed)
        if report["steps"][-1]["exit_code"] or failed or ignored or passed != expected_tests:
            raise RuntimeError("executed passing inventory does not match request")
        run("clippy", ["cargo", "clippy", *package, *features, "--all-targets", "--", "-D", "warnings"])
        schemas = run("schemas", ["cargo", "run", "--quiet", *package, *features, "--example", "schemas"], False)
        json.loads(schemas)
        (out / "schemas.json").write_text(schemas)
        run("rustdoc", ["cargo", "doc", *package, *features, "--no-deps"])
        if suite == "full":
            run(
                "integration-format",
                [
                    "cargo", "fmt",
                    "-p", "semwright-core",
                    "-p", "semwright-registry",
                    "-p", "semwright-platform-services",
                    "-p", "semwright-daemon",
                    "--", "--check",
                ],
            )
            broker_inventory = run(
                "broker-inventory",
                ["cargo", "test", "--locked", "-p", "semwright-core", "--test", "project_graph", "--", "--list"],
            )
            broker_expected = len(re.findall(r"^.+: test$", broker_inventory, re.MULTILINE))
            report["broker_requested_tests"] = broker_expected
            if broker_expected < 10:
                raise RuntimeError("missing Broker Project Graph test inventory")
            broker_tests = run(
                "broker-tests",
                ["cargo", "test", "--locked", "-p", "semwright-core", "--test", "project_graph"],
                check=False,
            )
            broker_summaries = re.findall(
                r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;",
                broker_tests,
                re.MULTILINE,
            )
            broker_passed = sum(int(row[0]) for row in broker_summaries)
            broker_failed = sum(int(row[1]) for row in broker_summaries)
            broker_ignored = sum(int(row[2]) for row in broker_summaries)
            report["broker_executed_tests"] = broker_passed + broker_failed
            if (
                report["steps"][-1]["exit_code"]
                or broker_failed
                or broker_ignored
                or broker_passed != broker_expected
            ):
                raise RuntimeError("Broker Project Graph tests failed or were skipped")
            registry_rebuild = run(
                "registry-rebuild-test",
                [
                    "cargo", "test", "--locked",
                    "-p", "semwright-registry",
                    "tests::preparation_relationship_is_host_owned_pinned_and_provider_bound",
                    "--", "--exact",
                ],
                check=False,
            )
            registry_summaries = re.findall(
                r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;",
                registry_rebuild,
                re.MULTILINE,
            )
            registry_passed = sum(int(row[0]) for row in registry_summaries)
            registry_failed = sum(int(row[1]) for row in registry_summaries)
            registry_ignored = sum(int(row[2]) for row in registry_summaries)
            if (
                report["steps"][-1]["exit_code"]
                or registry_failed
                or registry_ignored
                or registry_passed != 1
            ):
                raise RuntimeError("trusted rebuild Registry regression did not pass exactly once")
            report["registry_rebuild_tests"] = registry_passed
            rebuild_broker = run(
                "rebuild-broker-test",
                [
                    "cargo", "test", "--locked",
                    "-p", "semwright-core",
                    "--test", "provider_runtime",
                    "rebuild_preparation_relation_reenters_broker_and_invalidates_on_refresh",
                    "--", "--exact",
                ],
                check=False,
            )
            rebuild_summaries = re.findall(
                r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;",
                rebuild_broker,
                re.MULTILINE,
            )
            rebuild_passed = sum(int(row[0]) for row in rebuild_summaries)
            rebuild_failed = sum(int(row[1]) for row in rebuild_summaries)
            rebuild_ignored = sum(int(row[2]) for row in rebuild_summaries)
            if (
                report["steps"][-1]["exit_code"]
                or rebuild_failed
                or rebuild_ignored
                or rebuild_passed != 1
            ):
                raise RuntimeError("typed rebuild Broker regression did not pass exactly once")
            report["rebuild_broker_tests"] = rebuild_passed
            run(
                "integration-clippy-registry",
                ["cargo", "clippy", "--locked", "-p", "semwright-registry", "--lib", "--", "-D", "warnings"],
            )
            run(
                "integration-clippy-core-rebuild",
                [
                    "cargo", "clippy", "--locked",
                    "-p", "semwright-core",
                    "--test", "provider_runtime",
                    "--", "-D", "warnings",
                ],
            )
            principal_tests = run(
                "principal-tests",
                [
                    "cargo", "test", "--locked",
                    "-p", "semwright-platform-services",
                    "durable_user_principal_excludes_broker_or_logon_session_identity",
                ],
                check=False,
            )
            principal_summaries = re.findall(
                r"^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;",
                principal_tests,
                re.MULTILINE,
            )
            principal_passed = sum(int(row[0]) for row in principal_summaries)
            principal_failed = sum(int(row[1]) for row in principal_summaries)
            if report["steps"][-1]["exit_code"] or principal_failed or principal_passed != 1:
                raise RuntimeError("durable OS principal regression did not execute exactly once")
            report["principal_tests"] = principal_passed
            run("daemon-wiring", ["cargo", "check", "--locked", "-p", "semwright-daemon"])
            run("bounded-fuzz", [sys.executable, "scripts/project-graph/fuzz-lane.py", "run"])
        report["outcome"] = "PASS"
except Exception as error:
    report.update(outcome="FAIL", error=str(error))
    raise
finally:
    report["lock_sha256"] = hashlib.sha256(Path("Cargo.lock").read_bytes()).hexdigest()
    report["duration_seconds"] = round(time.monotonic() - start, 3)
    report["artifacts"] = {p.name: hashlib.sha256(p.read_bytes()).hexdigest() for p in out.iterdir() if p.is_file() and p.name != "evidence.json"}
    (out / "evidence.json").write_text(json.dumps(report, indent=2) + "\n")
