#!/usr/bin/env python3
"""Real-toolchain success-flow acceptance for CodeForge Genesis.

The server-side harness (`verify_server_side_success_flow.py`) exercises the
success chain with a *configured* command, but that command is a deliberate
placeholder (`ping`/`sh -c exit 0`). This harness replaces the placeholder with
a real, buildable, testable project: a small Rust crate whose `.codeforge.toml`
names `cargo` as the build and test toolchain.

What it proves, on the runner it is executed on:

  1. a real compile and a real test run DO fail on wrong input -- the failing
     change below is tree-sitter-syntactically valid, so only `cargo` can catch
     it, and the tool reports `build: failed` / `tests: failed`;
  2. the grant comes from the trusted host session, is scoped to this temp
     workspace, and admits only `cargo`, never an off-allow-list program;
  3. `change_preview` does not write;
  4. `change_apply` lands the expected bytes;
  5. `verification_run` really executes `cargo check` / `cargo test`;
  6. the exported evidence correlates the real request, transaction, plan and
     verification result, and the plan/run records name the cargo toolchain;
  7. every conclusion is re-checked against the bytes on disk and against an
     independent `cargo` subprocess started by THIS script (not by the server);
  8. a required check that failed, is unavailable or is denlisted is never
     counted as satisfied.

Bounded claims: "the complete suite" here means the two checks this project
declares (build and test). Fuzz, benchmark, differential and equivalence are not
configured and are therefore legitimately `not_run`, never `passed`. A green run
is evidence for one platform only and proves the programmatic server side; real
autonomous agent tracks stay with `verify_mcp_agent_acceptance.py`'s BLOCKED
scope.

Offline: standard library only; `cargo` is invoked with `--offline` so a std-only
crate needs no network.

Usage
-----
  python scripts/verify_real_toolchain_success_flow.py [path/to/codeforge-mcp[.exe]]
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import zipfile

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

from verify_mcp_agent_acceptance import (  # noqa: E402
    EXPECTED_PROTOCOL_VERSION,
    McpClient,
    display_path,
    envelope_of,
    evidence_dir_of,
    granted_env,
    log,
    manifest_paths,
    rehash_manifest,
    resolve_binary,
    workspace_hashes,
)
from verify_server_side_success_flow import (  # noqa: E402
    Session,
    read_bytes,
    sha256_hex,
)

TOOLCHAIN = "cargo"
CHAIN_REQUEST_ID = "toolchain-success-chain"

CARGO_TOML = (
    "[package]\n"
    'name = "toolchain-fixture"\n'
    'version = "0.1.0"\n'
    'edition = "2021"\n'
    "\n"
    "[lib]\n"
    'name = "toolchain_fixture"\n'
    'path = "src/lib.rs"\n'
)

GOOD_SRC = (
    "pub fn add2(x: i32) -> i32 {\n"
    "    x + 2\n"
    "}\n"
    "\n"
    "#[cfg(test)]\n"
    "mod tests {\n"
    "    use super::add2;\n"
    "\n"
    "    #[test]\n"
    "    fn add2_adds_two() {\n"
    "        assert_eq!(add2(2), 4);\n"
    "    }\n"
    "}\n"
)

# The good change also changes the test so the pair stays consistent: the crate
# must compile AND its test must pass, by real cargo, not by assertion alone.
GOOD_AFTER_SRC = (
    "pub fn add2(x: i32) -> i32 {\n"
    "    x + 3\n"
    "}\n"
    "\n"
    "#[cfg(test)]\n"
    "mod tests {\n"
    "    use super::add2;\n"
    "\n"
    "    #[test]\n"
    "    fn add2_adds_three() {\n"
    "        assert_eq!(add2(3), 6);\n"
    "    }\n"
    "}\n"
)

# Syntactically valid Rust (tree-sitter accepts it) that no Rust compiler can
# resolve: `undefined_adder` does not exist. Only `cargo check`/`cargo test` fail
# here, which is exactly what a syntax-only gate must NOT be allowed to declare
# satisfied.
BAD_SRC = (
    "pub fn add2(x: i32) -> i32 {\n"
    "    undefined_adder(x)\n"
    "}\n"
    "\n"
    "#[cfg(test)]\n"
    "mod tests {\n"
    "    use super::add2;\n"
    "\n"
    "    #[test]\n"
    "    fn add2_adds_two() {\n"
    "        assert_eq!(add2(2), 4);\n"
    "    }\n"
    "}\n"
)

CONFIG = (
    '[commands.build]\n'
    'program = "cargo"\n'
    'args = ["check", "--all-targets", "--offline"]\n'
    'cwd = "."\n'
    "timeout_secs = 120\n"
    "\n"
    '[commands.test]\n'
    'program = "cargo"\n'
    'args = ["test", "--offline"]\n'
    'cwd = "."\n'
    "timeout_secs = 300\n"
)

SRC_PATH = "src/lib.rs"


def write(path, text):
    with open(path, "w", encoding="utf-8", newline="\n") as handle:
        handle.write(text)


def make_cargo_workspace(src=GOOD_SRC):
    """A fresh temp workspace holding one real Rust crate and its config."""
    root = tempfile.mkdtemp(prefix="codeforge-toolchain-")
    src_dir = os.path.join(root, "src")
    os.makedirs(src_dir)
    write(os.path.join(root, "Cargo.toml"), CARGO_TOML)
    write(os.path.join(src_dir, "lib.rs"), src)
    write(os.path.join(root, ".codeforge.toml"), CONFIG)
    return root


def copy_sources(root):
    """A second tree with only the crate sources, so an independent cargo run
    cannot reuse the server's incremental build state (or its target dir)."""
    copy = tempfile.mkdtemp(prefix="codeforge-toolchain-corroborate-")
    os.makedirs(os.path.join(copy, "src"))
    write(os.path.join(copy, "Cargo.toml"), read_bytes(os.path.join(root, "Cargo.toml")).decode("utf-8"))
    write(os.path.join(copy, SRC_PATH), read_bytes(os.path.join(root, SRC_PATH)).decode("utf-8"))
    return copy


def run_cargo(root, args, timeout=300):
    """Run cargo with this script as the parent, not through the server."""
    return subprocess.run(
        [TOOLCHAIN] + args,
        cwd=root,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        timeout=timeout,
    )


def plan_check(plan, slot):
    for check in plan.get("checks", []):
        if check.get("id") == slot:
            return check
    return None


def result_check(run, slot):
    for check in run.get("results", []):
        if check.get("id") == slot:
            return check
    return None


def session_for(binary, root, program, record, scenario):
    session = Session(binary, root, granted_env(root, program), record, scenario)
    return session


class ScopedChecker:
    def __init__(self, record):
        self.record = record
        self.passed = True

    def note(self, name, ok, detail=""):
        self.record["checks"][name] = bool(ok)
        if not ok:
            self.passed = False
            log("FAIL %s%s" % (name, (": " + detail) if detail else ""))

    def observed(self, name, value):
        self.record["observations"][name] = value


def scenario_success(binary, checker, record):
    """The full real-toolchain chain lands and every artifact cross-checks."""
    prefix = "toolchain_success"
    root = make_cargo_workspace(GOOD_SRC)
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = session_for(binary, root, TOOLCHAIN, record, prefix)
    try:
        before = workspace_hashes(root)
        before_blob = read_bytes(os.path.join(root, SRC_PATH))

        ok, preview, error = session.preview(GOOD_AFTER_SRC, path=SRC_PATH, request_id=CHAIN_REQUEST_ID)
        checker.note(prefix + "_preview_is_authorized", ok, json.dumps(error))
        checker.note(
            prefix + "_preview_writes_nothing",
            workspace_hashes(root) == before,
            "workspace changed before apply",
        )
        if not ok:
            return
        preview_id = preview.get("preview_id")
        checker.observed(prefix + "_preview_id", preview_id)

        ok, applied, error = session.apply(preview_id, request_id=CHAIN_REQUEST_ID)
        checker.note(prefix + "_apply_is_authorized", ok, json.dumps(error))
        if not ok:
            return
        transaction_id = applied.get("transaction_id")
        checker.observed(prefix + "_transaction_id", transaction_id)

        after_blob = read_bytes(os.path.join(root, SRC_PATH))
        checker.note(
            prefix + "_file_bytes_really_changed",
            after_blob.decode("utf-8") == GOOD_AFTER_SRC,
            "on disk %r" % after_blob.decode("utf-8", "replace"),
        )
        applied_files = (applied.get("applied") or [{}])
        checker.note(
            prefix + "_before_hash_matches_the_old_bytes",
            sha256_hex(before_blob) == applied_files[0].get("before_hash"),
            "recomputed %s" % sha256_hex(before_blob),
        )
        checker.note(
            prefix + "_after_hash_matches_the_new_bytes",
            sha256_hex(after_blob) == applied_files[0].get("after_hash"),
            "recomputed %s" % sha256_hex(after_blob),
        )

        ok, plan, error = session.call(
            "verification_plan", {"root": root, "full": False}, request_id=CHAIN_REQUEST_ID
        )
        checker.note(prefix + "_plan_is_produced", ok, json.dumps(error))
        build_check = plan_check(plan or {}, "build")
        test_check = plan_check(plan or {}, "tests")
        checker.note(
            prefix + "_plan_names_the_real_toolchain",
            bool(build_check)
            and bool(test_check)
            and build_check.get("command", {}).get("program") == TOOLCHAIN
            and test_check.get("command", {}).get("program") == TOOLCHAIN,
            "build=%r test=%r" % (build_check, test_check),
        )
        checker.note(
            prefix + "_plan_reports_the_toolchain_available",
            build_check.get("available") is True and test_check.get("available") is True,
            "build.available=%r test.available=%r"
            % (build_check.get("available"), test_check.get("available")),
        )
        plan_hash = (plan or {}).get("plan_hash")
        checker.observed(prefix + "_plan_hash", plan_hash)

        ok, run, error = session.call(
            "verification_run",
            {"root": root, "full": False, "plan_hash": plan_hash},
            request_id=CHAIN_REQUEST_ID,
        )
        checker.note(prefix + "_verification_runs", ok, json.dumps(error))
        build_result = result_check(run or {}, "build")
        test_result = result_check(run or {}, "tests")
        checker.note(
            prefix + "_build_really_compiled",
            build_result.get("status") == "passed" or False,
            "build=%r" % build_result,
        )
        checker.note(
            prefix + "_test_really_ran_and_passed",
            test_result.get("status") == "passed" or False,
            "test=%r" % test_result,
        )
        checker.note(
            prefix + "_run_records_the_cargo_command_lines",
            (build_result.get("command") or [None])[0] == TOOLCHAIN
            and (test_result.get("command") or [None])[0] == TOOLCHAIN,
            "build.command=%r test.command=%r"
            % (build_result.get("command"), test_result.get("command")),
        )
        checker.note(
            prefix + "_summary_counts_no_failure_or_unavailable",
            (run or {}).get("summary", {}).get("failed", -1) == 0
            and (run or {}).get("summary", {}).get("unavailable", -1) == 0,
            "summary=%r" % (run or {}).get("summary"),
        )

        # Independent corroboration: rebuild the crate outside the server and
        # compare against what the server reported.
        corroboration_root = copy_sources(root)
        try:
            independent = run_cargo(corroboration_root, ["test", "--offline"])
            checker.note(
                prefix + "_independent_cargo_test_agrees_with_the_report",
                independent.returncode == 0
                and test_result.get("status") == "passed",
                "independent cargo test exited %d; server reported %r"
                % (independent.returncode, test_result.get("status")),
            )
            checker.observed(
                prefix + "_independent_cargo_test",
                {
                    "exit_code": independent.returncode,
                    "stdout_tail": independent.stdout[-800:],
                    "stderr_tail": independent.stderr[-800:],
                },
            )
        finally:
            shutil.rmtree(corroboration_root, ignore_errors=True)

        exported = session.call(
            "evidence_export",
            {"root": root, "format": "json", "destination": {"kind": "path"}},
            request_id=CHAIN_REQUEST_ID,
        )
        checker.note(prefix + "_export_is_authorized", exported[0], json.dumps(exported[2]))
        correlation = (exported[1] or {}).get("correlation", {})
        resolved = correlation.get("resolved", [])
        checker.note(
            prefix + "_export_correlation_resolves_every_stage",
            all(stage in resolved for stage in ("workspace", "preview", "transaction", "verification"))
            and correlation.get("request_id") == CHAIN_REQUEST_ID,
            "resolved=%r request_id=%r" % (resolved, correlation.get("request_id")),
        )
        checker.note(
            prefix + "_export_correlation_binds_request_transaction_plan",
            correlation.get("previews") == [preview_id]
            and (correlation.get("transactions") or [{}])[0].get("transaction_id") == transaction_id
            and (correlation.get("verification") or {}).get("plan_hash") == plan_hash,
            "previews=%r transactions=%r verification=%r"
            % (
                correlation.get("previews"),
                correlation.get("transactions"),
                correlation.get("verification"),
            ),
        )

        categories = (exported[1] or {}).get("categories", [])
        by_slot = {
            entry.get("slot"): entry
            for entry in categories
            if isinstance(entry.get("slot"), str)
        }
        checker.note(
            prefix + "_export_marks_build_compiler_verified",
            by_slot.get("build", {}).get("category") == "compiler_verified"
            and by_slot.get("build", {}).get("status") == "passed",
            "build=%r" % by_slot.get("build"),
        )
        checker.note(
            prefix + "_export_marks_tests_test_verified",
            by_slot.get("tests", {}).get("category") == "test_verified"
            and by_slot.get("tests", {}).get("status") == "passed",
            "tests=%r" % by_slot.get("tests"),
        )

        manifests = manifest_paths(root)
        checker.note(prefix + "_export_wrote_a_manifest", bool(manifests))
        for manifest in manifests:
            _, problems = rehash_manifest(manifest, root)
            checker.note(
                prefix + "_manifest_rehashes_independently (%s)" % os.path.basename(manifest),
                not problems,
                "; ".join(problems),
            )

        bundle_output = record.get("bundle_output")
        if bundle_output:
            inventory = {}
            with zipfile.ZipFile(bundle_output, "x", compression=zipfile.ZIP_DEFLATED) as archive:
                for manifest in manifests:
                    value, problems = rehash_manifest(manifest, root)
                    if problems:
                        raise ValueError("cannot retain an invalid evidence bundle: %r" % problems)
                    paths = [manifest] + [os.path.join(evidence_dir_of(root), item["name"]) for item in value["artifacts"]]
                    for path in paths:
                        name = os.path.relpath(path, root).replace(os.sep, "/")
                        if name in inventory:
                            continue
                        blob = read_bytes(path)
                        archive.writestr(name, blob)
                        inventory[name] = {"sha256": sha256_hex(blob), "bytes": len(blob)}
                archive.writestr("inventory.json", json.dumps(inventory, sort_keys=True))
            checker.note(prefix + "_retained_bundle_contains_manifest", bool(manifests))
            checker.observed(prefix + "_retained_bundle_sha256", sha256_hex(read_bytes(bundle_output)))

        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def scenario_failure(binary, checker, record):
    """A syntax-valid but broken change: cargo fails, never counted satisfied."""
    prefix = "toolchain_failure"
    root = make_cargo_workspace(GOOD_SRC)
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = session_for(binary, root, TOOLCHAIN, record, prefix)
    try:
        before = workspace_hashes(root)

        ok, preview, error = session.preview(BAD_SRC, path=SRC_PATH, request_id=CHAIN_REQUEST_ID)
        checker.note(prefix + "_preview_is_produced", ok, json.dumps(error))
        checker.note(
            prefix + "_preview_writes_nothing",
            workspace_hashes(root) == before,
            "workspace changed before apply",
        )
        if not ok:
            return
        preview_id = preview.get("preview_id")

        ok, applied, error = session.apply(preview_id, request_id=CHAIN_REQUEST_ID)
        checker.note(
            prefix + "_apply_still_lands_because_syntax_is_valid",
            ok,
            json.dumps(error),
        )
        if not ok:
            return
        checker.note(
            prefix + "_broken_bytes_are_on_disk",
            read_bytes(os.path.join(root, SRC_PATH)).decode("utf-8") == BAD_SRC,
        )

        ok, plan, error = session.call(
            "verification_plan", {"root": root, "full": False}, request_id=CHAIN_REQUEST_ID
        )
        checker.note(prefix + "_plan_is_produced", ok, json.dumps(error))
        plan_hash = (plan or {}).get("plan_hash")

        ok, run, error = session.call(
            "verification_run",
            {"root": root, "full": False, "plan_hash": plan_hash},
            request_id=CHAIN_REQUEST_ID,
        )
        checker.note(prefix + "_verification_runs_despite_broken_input", ok, json.dumps(error))
        build_result = result_check(run or {}, "build")
        test_result = result_check(run or {}, "tests")
        checker.note(
            prefix + "_build_failure_is_reported_as_failed",
            build_result.get("status") == "failed",
            "build=%r" % build_result,
        )
        checker.note(
            prefix + "_test_failure_is_reported_as_failed",
            test_result.get("status") == "failed",
            "test=%r" % test_result,
        )
        checker.note(
            prefix + "_failed_checks_are_never_counted_as_passed",
            (run or {}).get("summary", {}).get("failed", 0) >= 2
            and build_result.get("status") != "passed"
            and test_result.get("status") != "passed",
            "summary=%r" % (run or {}).get("summary"),
        )

        corroboration_root = copy_sources(root)
        try:
            independent = run_cargo(corroboration_root, ["check", "--all-targets", "--offline"])
            checker.note(
                prefix + "_independent_cargo_check_agrees_with_the_report",
                independent.returncode != 0 and build_result.get("status") == "failed",
                "independent cargo check exited %d; server reported %r"
                % (independent.returncode, build_result.get("status")),
            )
            checker.note(
                prefix + "_the_failure_is_a_real_compile_error",
                "E0425" in independent.stderr or "cannot find" in independent.stderr,
                "stderr_tail=%r" % independent.stderr[-800:],
            )
            checker.observed(
                prefix + "_independent_cargo_check",
                {"exit_code": independent.returncode, "stderr_tail": independent.stderr[-800:]},
            )
        finally:
            shutil.rmtree(corroboration_root, ignore_errors=True)

        exported = session.call(
            "evidence_export",
            {"root": root, "format": "json", "destination": {"kind": "path"}},
            request_id=CHAIN_REQUEST_ID,
        )
        correlation = (exported[1] or {}).get("correlation", {})
        checker.note(
            prefix + "_export_still_correlates_the_failed_run",
            exported[0]
            and all(
                stage in correlation.get("resolved", [])
                for stage in ("workspace", "preview", "transaction", "verification")
            ),
            json.dumps(exported[2]),
        )
        by_slot = {
            entry.get("slot"): entry
            for entry in (exported[1] or {}).get("categories", [])
            if isinstance(entry.get("slot"), str)
        }
        checker.note(
            prefix + "_export_never_marks_failed_checks_as_verified",
            by_slot.get("build", {}).get("status") == "failed"
            and by_slot.get("tests", {}).get("status") == "failed",
            "build=%r tests=%r" % (by_slot.get("build"), by_slot.get("tests")),
        )
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def scenario_grant_scope(binary, checker, record):
    """A denlisted or unavailable required check is reported, never satisfied."""
    prefix = "toolchain_grant_scope"
    root = make_cargo_workspace(GOOD_SRC)
    # Inside the granted tree, because the allow-list check only runs once the
    # level gate has admitted the workspace, and the grant covers subpaths.
    off_list = os.path.join(root, "off_list")
    os.makedirs(off_list)
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = session_for(binary, root, TOOLCHAIN, record, prefix)
    try:
        # 1. The trusted grant admits exactly `cargo`: a workspace whose config
        #    names another real binary must be refused at the allow-list, so the
        #    required test slot cannot run, and that must read "unavailable",
        #    not "passed".
        write(os.path.join(off_list, "probe.txt"), "x\n")
        off_list_config = (
            '[commands.test]\n'
            'program = "rustc"\n'
            'args = ["--version"]\n'
            'cwd = "."\n'
            "timeout_secs = 30\n"
        )
        write(os.path.join(off_list, ".codeforge.toml"), off_list_config)
        ok, plan, error = session.call(
            "verification_plan", {"root": off_list, "full": False}, request_id=CHAIN_REQUEST_ID
        )
        checker.note(prefix + "_offlist_plan_is_produced", ok, json.dumps(error))
        ok, run, error = session.call(
            "verification_run", {"root": off_list, "full": False}, request_id=CHAIN_REQUEST_ID
        )
        off_test = result_check(run or {}, "tests")
        checker.note(
            prefix + "_denlisted_program_is_reported_unavailable",
            ok and off_test.get("status") == "unavailable" and off_test.get("reason") == "denied",
            "test=%r" % off_test,
        )
        checker.note(
            prefix + "_denlisted_program_is_not_counted_as_passed",
            off_test.get("status") != "passed",
            "test=%r" % off_test,
        )

        # 2. The grant is scoped to the granted workspace: the same grant set
        #    must refuse Execute anywhere else, before any plan is built.
        ungranted = tempfile.mkdtemp(prefix="codeforge-toolchain-ungranted-")
        try:
            write(os.path.join(ungranted, "probe.txt"), "x\n")
            write(os.path.join(ungranted, ".codeforge.toml"), off_list_config)
            ok, _, error = session.call(
                "verification_run", {"root": ungranted, "full": False}
            )
            checker.note(
                prefix + "_execute_outside_the_granted_workspace_is_denied",
                (not ok) and (error or {}).get("code") == "CF_POLICY_DENIED",
                json.dumps(error),
            )
        finally:
            shutil.rmtree(ungranted, ignore_errors=True)
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


SCENARIOS = (
    ("real_toolchain_success", scenario_success),
    ("real_toolchain_failure", scenario_failure),
    ("real_toolchain_grant_scope", scenario_grant_scope),
)


def main(argv=None):
    argv = list(sys.argv if argv is None else argv)
    parser = argparse.ArgumentParser(description="Real Cargo success-flow acceptance")
    parser.add_argument("binary", nargs="?")
    parser.add_argument("--bundle-output", help="Retain the generated evidence bytes as a new ZIP")
    args = parser.parse_args(argv[1:])
    binary = resolve_binary([argv[0]] + ([args.binary] if args.binary else []))
    log("server binary: %s" % display_path(binary))

    record = {
        "harness": display_path(os.path.join(_HERE, "verify_real_toolchain_success_flow.py")),
        "binary": display_path(binary),
        "toolchain": TOOLCHAIN,
        "bundle_output": os.path.abspath(args.bundle_output) if args.bundle_output else None,
        "platform": sys.platform,
        "checks": {},
        "observations": {},
        "scenarios": [name for name, _ in SCENARIOS],
        "calls": [],
    }
    checker = ScopedChecker(record)

    for name, scenario in SCENARIOS:
        log("\n=== %s ===" % name)
        try:
            scenario(binary, checker, record)
        except Exception as failure:  # noqa: BLE001 - a crash is a failed scenario
            checker.note(name + "_completed_without_crashing", False, repr(failure))
            log("FAIL %s crashed: %r" % (name, failure))

    record["passed"] = checker.passed
    record["checks_passed"] = sorted(k for k, v in record["checks"].items() if v)
    record["checks_failed"] = sorted(k for k, v in record["checks"].items() if not v)
    record["unverified"] = [
        "real-toolchain evidence is for %s only; other platforms need their own run"
        % sys.platform,
        "real autonomous agent tracks are not covered here; see "
        "verify_mcp_agent_acceptance.py for the BLOCKED external-client scope",
    ]

    log("\n=== acceptance record (JSON) ===")
    log(json.dumps(record, indent=2, ensure_ascii=False))
    log("=== summary ===")
    log("real toolchain success flow: %s" % ("PASS" if checker.passed else "FAIL"))
    return 0 if checker.passed else 1


if __name__ == "__main__":
    sys.exit(main())