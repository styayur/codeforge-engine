#!/usr/bin/env python3
"""Track-1 server-side success-flow acceptance harness for CodeForge Genesis.

This script drives the built `codeforge-mcp` server over newline-delimited
JSON-RPC 2.0 on stdio and exercises the *programmatic* acceptance track: a real
authorized change chain, and every refusal/recovery path around it, checked
against the bytes on disk rather than against what the server reported about
itself.

Scenarios
---------
  1  authorized success chain -- under a host-session grant: preview -> apply
     -> plan -> run -> export, all sharing one `_meta.request_id`. The applied
     file is reconciled byte for byte against the hashes the transaction
     recorded, the history record is read back from `.codeforge/history/*.json`
     and compared with the working tree, the export correlation resolves every
     stage and names the ids this chain produced, and the exported manifest is
     re-hashed with this script's own `hashlib`.
  2  verification rejects a change that breaks syntax (`CF_VERIFY_REJECTED`),
     with the file bytes and the transaction ledger left untouched.
  3  the verification gate cannot be switched off: `require_verification`
     omitted, `["syntax"]` and `["semantic"]` each behave as the source says
     they must, and none of them turns an unverified write into a write.
  4  refusal without a trusted grant: `change_preview` (Prepare, open by
     default) succeeds while `change_apply` (Write) and `verification_run`
     (Execute) are denied, before any side effect.
  5  path escapes are refused: an escaping edit path on the writing surface and
     an absolute/`..` selector on the analysis surface.
  6  stale previews: an unknown id, and a worktree that changed after preview.
     Both are conflicts, never internal faults, and the recovery re-preview
     lands the change.
  7  plan change: a plan hash that no longer matches the workspace is refused,
     and the same call without a hash re-derives the plan and runs.
  8  concurrency: a lock held by somebody else makes apply a retryable conflict
     rather than an internal fault, the foreign lock is not consumed, and the
     retry after release lands the change.
  9  cancellation: a `notifications/cancelled` that arrives before the request
     aborts the apply through the tombstone path, leaving bytes and ledger
     untouched and the server healthy.

WHAT THIS IS NOT
----------------
This is the FIRST acceptance track only. It proves the server side of the
contract: that an authorized caller can land a real change, that the refusals
happen at the right boundary, and that failures leave no partial state.

It is NOT the second track. Conditions 1 and 2 of the G1 end-to-end acceptance
list require a REAL EXTERNAL agent -- not this repository, not a mock, not a
script that already knows the tool sequence -- to autonomously choose tools and
adapt to results. That cannot be produced here, so this harness reports the
second track as BLOCKED and never counts it as passed. A green run of this
script is not "a real agent passed".

It is also not a claim about platforms this host is not. Tree-sitter syntax
verification, the configured verification command and every lock are exercised
on the runner this script is executed on; a Linux result is not Windows
evidence and vice versa. Mid-flight cancellation (a cancel that arrives WHILE a
tool is already running) is proven by
`crates/codeforge-mcp/tests/stdio_cancellation.rs`; scenario 9 here only covers
the tombstone path, which needs no timing luck.

The transaction `integrity` hash is asserted to be present, not recomputed:
reproducing serde_json's canonical field order from Python would be a second
implementation that could agree with the server about nothing.

Offline: standard library only, no network, no third-party deps.

Usage
-----
  python scripts/verify_server_side_success_flow.py [path/to/codeforge-mcp[.exe]]

Binary resolution, exit codes and the JSON record shape follow
`scripts/verify_mcp_agent_acceptance.py`, whose client, workspace and evidence
helpers this script imports rather than reimplements.
"""

import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile

_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

from verify_mcp_agent_acceptance import (  # noqa: E402
    ClientError,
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
    write,
)

# A Rust fixture, because `crates/codeforge-engines/src/builtin.rs` already pins
# `fn main( {` as the input that yields PARSE-001. Reusing a proven fixture keeps
# scenario 2 from failing because a grammar happened to tolerate the syntax.
VALID_RUST = "fn main() {\n    let _ = 1;\n}\n"
CHANGED_RUST = "fn main() {\n    let _ = 2;\n}\n"
BROKEN_RUST = "fn main( {"
TARGET = "example.rs"

# The server keys cancellation on the JSON-RPC request id (`params.requestId`),
# so the id has to be known before the request is sent.
CANCELLED_REQUEST_ID = 4242

# `ErrorKind` carries `#[serde(rename_all = "snake_case")]`
# (`crates/codeforge-mcp/src/envelope.rs`), so the wire spelling is not the Rust
# variant name. These literals are pinned here on purpose: a harness that read
# the kind back out of a response and compared it with itself would agree with
# the server about anything, including a regression.
KIND_INVALID_INPUT = "invalid_input"
KIND_DENIED = "denied"
KIND_CONFLICT = "conflict"
KIND_CANCELLED = "cancelled"

# The evidence ledger keys correlation on `_meta.request_id`, so one chain shares
# one id. Without it every stage resolves as `no_record`, which is a correct
# answer to a question nobody asked.
CHAIN_REQUEST_ID = "serverflow-success-chain"

GRANT_KEYS = (
    "CODEFORGE_ALLOW_WRITE",
    "CODEFORGE_ALLOW_EXECUTE",
    "CODEFORGE_ALLOW_PROGRAMS",
    "CODEFORGE_GRANT_WORKSPACES",
)


def syntax_command_config():
    """The configured syntax command, matching the evidence-phase workspace.

    `verification_run` needs Execute plus a program it is allowed to run, and
    `ping`/`sh` exist on every runner this harness is expected to run on.
    """
    if os.name == "nt":
        return "ping", '["-n", "1", "127.0.0.1"]'
    return "sh", '["-c", "exit 0"]'


def make_workspace(with_config=True):
    """A fresh temp workspace holding one Rust file and the sample config."""
    root = tempfile.mkdtemp(prefix="codeforge-serverflow-")
    write(os.path.join(root, TARGET), VALID_RUST)
    program, args = syntax_command_config()
    if with_config:
        write(
            os.path.join(root, ".codeforge.toml"),
            '[commands.syntax]\nprogram = "%s"\nargs = %s\ncwd = "."\n'
            "timeout_secs = 30\n" % (program, args),
        )
    return root, program


def ungranted_env():
    """The ambient environment with every trusted-grant variable removed.

    Removing them explicitly matters: a harness that merely forgot to set them
    would still pass on a machine that happens to export them, which is exactly
    the kind of agreement-with-nothing this script is meant to avoid.
    """
    env = dict(os.environ)
    for key in GRANT_KEYS:
        env.pop(key, None)
    return env


def history_dir(root):
    return os.path.join(root, ".codeforge", "history")


def history_records(root):
    directory = history_dir(root)
    if not os.path.isdir(directory):
        return []
    found = []
    for name in sorted(os.listdir(directory)):
        if not name.endswith(".json"):
            continue
        with open(os.path.join(directory, name), "rb") as handle:
            found.append((name, json.loads(handle.read().decode("utf-8"))))
    return found


def read_bytes(path):
    with open(path, "rb") as handle:
        return handle.read()


def sha256_hex(blob):
    """Digest computed here, not by the server, so a green result means someone
    other than the producer could check the artefact."""
    return hashlib.sha256(blob).hexdigest()


class Session:
    """One server subprocess plus the call bookkeeping the record needs."""

    def __init__(self, binary, root, env, record, scenario):
        self.root = root
        self.binary = binary
        self.scenario = scenario
        # The shared record, so the emitted JSON carries the whole call sequence
        # rather than one scenario's slice of it.
        self.calls = record["calls"]
        self.proc = subprocess.Popen(
            [binary],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            bufsize=1,
            cwd=root,
            env=env,
        )
        self.client = McpClient(self.proc)
        self.client.request(
            "initialize",
            {
                "protocolVersion": EXPECTED_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "genesis-serverflow", "version": "0"},
            },
            timeout=30,
        )
        self.client.notify("notifications/initialized")

    def call(self, tool, arguments, request_id=None, rid=None):
        """Returns `(ok, data, error)`; never raises for a tool-level refusal."""
        params = {"name": tool, "arguments": arguments}
        if request_id is not None:
            params["_meta"] = {"request_id": request_id}
        if rid is not None:
            # `McpClient.request` numbers ids from `_next_id`. Parking the
            # counter is the least invasive way to reuse its reader thread and
            # queue instead of duplicating the transport here.
            self.client._next_id = rid
        try:
            result = self.client.request("tools/call", params, timeout=120)
        except ClientError as failure:
            self.calls.append(
                {
                    "scenario": self.scenario,
                    "tool": tool,
                    "ok": False,
                    "error_code": "CF_TRANSPORT",
                    "error_kind": "internal",
                    "message": str(failure),
                }
            )
            return False, None, {"code": "CF_TRANSPORT", "kind": "internal", "message": str(failure)}
        envelope = envelope_of(result)
        error = envelope.get("error")
        self.calls.append(
            {
                "scenario": self.scenario,
                "tool": tool,
                "ok": envelope.get("ok") is True,
                "error_code": (error or {}).get("code"),
                "error_kind": (error or {}).get("kind"),
            }
        )
        if envelope.get("ok") is True:
            return True, envelope.get("data", {}), None
        return False, None, error or {}

    def preview(self, replacement, path=TARGET, request_id=None):
        return self.call(
            "change_preview",
            {
                "root": self.root,
                "source": {"kind": "edits", "edits": [{"path": path, "replacement": replacement}]},
            },
            request_id=request_id,
        )

    def apply(self, preview_id, request_id=None, rid=None, **extra):
        arguments = {"root": self.root, "preview_id": preview_id}
        arguments.update(extra)
        return self.call("change_apply", arguments, request_id=request_id, rid=rid)

    def healthy(self):
        try:
            return isinstance(self.client.request("ping", {}, timeout=15), dict)
        except ClientError:
            return False

    def close(self):
        self.client.close()


class Checker:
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


def scenario_success_chain(binary, checker, record):
    """An authorized caller lands a real change and every artefact agrees."""
    prefix = "success_chain"
    root, program = make_workspace()
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, granted_env(root, program), record, prefix)
    try:
        before = workspace_hashes(root)
        before_blob = read_bytes(os.path.join(root, TARGET))

        ok, preview, error = session.preview(CHANGED_RUST, request_id=CHAIN_REQUEST_ID)
        checker.note(prefix + "_preview_is_authorized", ok, json.dumps(error))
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
        checker.observed(prefix + "_applied", applied.get("applied"))

        # --- the file on disk, not the report about it ---------------------
        after_blob = read_bytes(os.path.join(root, TARGET))
        checker.note(
            prefix + "_file_bytes_really_changed",
            after_blob.decode("utf-8") == CHANGED_RUST,
            "on disk %r" % after_blob.decode("utf-8", "replace"),
        )
        checker.note(
            prefix + "_before_hash_matches_the_old_bytes",
            sha256_hex(before_blob)
            == (applied.get("applied") or [{}])[0].get("before_hash"),
            "recomputed %s from the bytes the workspace held before the apply"
            % sha256_hex(before_blob),
        )
        checker.note(
            prefix + "_after_hash_matches_the_new_bytes",
            sha256_hex(after_blob)
            == (applied.get("applied") or [{}])[0].get("after_hash"),
            "recomputed %s from the bytes now on disk" % sha256_hex(after_blob),
        )

        # --- the transaction ledger ----------------------------------------
        records = history_records(root)
        checker.note(
            prefix + "_history_holds_exactly_one_record",
            len(records) == 1,
            "found %d" % len(records),
        )
        if records:
            name, parsed = records[0]
            checker.note(
                prefix + "_history_record_is_named_by_the_transaction",
                name == transaction_id + ".json",
                "file %r, transaction %r" % (name, transaction_id),
            )
            checker.note(
                prefix + "_history_record_carries_the_integrity_hash",
                bool(parsed.get("integrity")),
                "integrity=%r" % parsed.get("integrity"),
            )
            checker.note(
                prefix + "_history_syntax_slot_passed",
                (parsed.get("verification", {}).get("syntax", {}).get("status")) == "passed",
                "verification=%r" % parsed.get("verification"),
            )
            files = parsed.get("files", [])
            checker.note(
                prefix + "_history_after_content_equals_the_disk",
                bool(files)
                and files[0].get("after", "").encode("utf-8") == after_blob
                and os.path.basename(files[0].get("path", "")) == TARGET,
                "history file entry=%r" % (files[0] if files else None),
            )
            checker.note(
                prefix + "_history_before_content_equals_the_old_bytes",
                bool(files) and files[0].get("before", "").encode("utf-8") == before_blob,
                "history `before` does not match the bytes the workspace held",
            )

        # --- verification actually runs ------------------------------------
        plan = session.call(
            "verification_plan", {"root": root, "full": False}, request_id=CHAIN_REQUEST_ID
        )[1] or {}
        run = session.call(
            "verification_run",
            {"root": root, "full": False, "plan_hash": plan.get("plan_hash")},
            request_id=CHAIN_REQUEST_ID,
        )
        checker.note(
            prefix + "_verification_runs_and_reports_results",
            run[0] and bool((run[1] or {}).get("results")),
            json.dumps(run[2]) if not run[0] else "results=%r" % ((run[1] or {}).get("results")),
        )

        # --- export, re-hashed by somebody other than the producer ---------
        exported = session.call(
            "evidence_export",
            {"root": root, "format": "json", "destination": {"kind": "path"}},
            request_id=CHAIN_REQUEST_ID,
        )
        checker.note(prefix + "_export_is_authorized", exported[0], json.dumps(exported[2]))

        # The ledger, not the artifact index, is what ties a change to its
        # evidence: `correlation` must resolve every stage and hand back the ids
        # this chain actually produced.
        correlation = (exported[1] or {}).get("correlation", {}) if exported[0] else {}
        resolved = correlation.get("resolved", [])
        checker.note(
            prefix + "_export_correlation_resolves_every_stage",
            all(stage in resolved for stage in ("workspace", "preview", "transaction", "verification")),
            "resolved=%r missing=%r" % (resolved, correlation.get("missing")),
        )
        checker.note(
            prefix + "_export_correlation_reports_no_gaps",
            not correlation.get("missing"),
            "missing=%r" % correlation.get("missing"),
        )
        checker.note(
            prefix + "_export_correlation_names_the_real_ids",
            correlation.get("previews") == [preview_id]
            and bool(correlation.get("transactions"))
            and correlation["transactions"][0].get("transaction_id") == transaction_id,
            "previews=%r transactions=%r"
            % (correlation.get("previews"), correlation.get("transactions")),
        )

        manifests = manifest_paths(root)
        checker.note(
            prefix + "_export_wrote_a_manifest",
            bool(manifests),
            "evidence dir %s" % display_path(evidence_dir_of(root)),
        )
        for manifest in manifests:
            parsed_manifest, problems = rehash_manifest(manifest, root)
            checker.note(
                prefix + "_manifest_hashes_recompute_independently (%s)"
                % os.path.basename(manifest),
                not problems,
                "; ".join(problems),
            )

        # Reported, not asserted: the contract is the response correlation above.
        # Whether the written bundle also carries the transaction id depends on
        # the chain having been correlated, so this is recorded rather than pinned.
        evidence_dir = evidence_dir_of(root)
        bundle = ""
        if os.path.isdir(evidence_dir):
            for name in sorted(os.listdir(evidence_dir)):
                full = os.path.join(evidence_dir, name)
                if os.path.isfile(full):
                    bundle += read_bytes(full).decode("utf-8", "replace")
        checker.observed(
            prefix + "_transaction_id_embedded_in_the_bundle",
            transaction_id in bundle,
        )

        after = workspace_hashes(root)
        changed = sorted(key for key in set(before) | set(after) if before.get(key) != after.get(key))
        checker.note(
            prefix + "_only_the_previewed_file_changed",
            changed == [TARGET],
            "changed %r" % changed,
        )
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def refused_without_writing(checker, name, root, ok, error, expected_code, expected_kind):
    """Assert one refusal: right code, right kind, no byte, no ledger entry."""
    checker.note(name, (not ok) and (error or {}).get("code") == expected_code, json.dumps(error))
    if (error or {}).get("code") == expected_code:
        checker.note(
            name + "_kind",
            (error or {}).get("kind") == expected_kind,
            "kind=%r" % (error or {}).get("kind"),
        )
    checker.note(name + "_leaves_the_file_untouched", read_bytes(os.path.join(root, TARGET)) == VALID_RUST.encode("utf-8"))
    checker.note(name + "_leaves_no_transaction_behind", not history_records(root))


def scenario_verification_gate(binary, checker, record):
    """A syntax-breaking change is rejected, and the gate cannot be bypassed."""
    prefix = "verification_gate"
    root, program = make_workspace()
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, granted_env(root, program), record, prefix)
    try:
        ok, preview, error = session.preview(BROKEN_RUST)
        checker.note(prefix + "_broken_preview_is_produced", ok, json.dumps(error))
        if not ok:
            return
        preview_id = preview.get("preview_id")

        ok, _, error = session.apply(preview_id)
        refused_without_writing(
            checker, prefix + "_invalid_syntax_is_rejected", root, ok, error,
            "CF_VERIFY_REJECTED", KIND_CONFLICT,
        )
        checker.note(
            prefix + "_rejection_is_not_retryable",
            (error or {}).get("retryable") is False,
            "retryable=%r" % (error or {}).get("retryable"),
        )
        # Verification is refused before the lock is taken, so a refused apply
        # must not leave the workspace locked either.
        checker.note(
            prefix + "_rejection_takes_no_lock",
            not os.path.exists(os.path.join(root, ".codeforge", "workspace.lock")),
        )

        # `require_verification` names a slot the build already enforces. The
        # durable claim is that it can never turn an unverified write into a
        # write -- not that the parameter changes behaviour.
        ok, _, error = session.apply(preview_id, require_verification=["syntax"])
        refused_without_writing(
            checker, prefix + "_explicit_syntax_slot_is_also_enforced", root, ok, error,
            "CF_VERIFY_REJECTED", KIND_CONFLICT,
        )
        ok, _, error = session.apply(preview_id, require_verification=[])
        refused_without_writing(
            checker, prefix + "_empty_slot_list_cannot_disable_the_gate", root, ok, error,
            "CF_VERIFY_REJECTED", KIND_CONFLICT,
        )
        ok, _, error = session.apply(preview_id, require_verification=["semantic"])
        checker.note(
            prefix + "_unavailable_slot_is_reported_not_skipped",
            (not ok) and (error or {}).get("code") == "CF_VERIFY_UNAVAILABLE",
            json.dumps(error),
        )
        checker.note(
            prefix + "_unavailable_slot_leaves_the_file_untouched",
            read_bytes(os.path.join(root, TARGET)) == VALID_RUST.encode("utf-8"),
        )
        checker.observed(
            prefix + "_require_verification_effect",
            "omitted, [\"syntax\"] and [] all reach the same syntax gate; "
            "the parameter validates its value and cannot weaken the check",
        )
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def scenario_missing_grant(binary, checker, record):
    """Without a trusted grant the write and execute surfaces refuse first."""
    prefix = "missing_grant"
    root, _ = make_workspace(with_config=False)
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, ungranted_env(), record, prefix)
    try:
        ok, preview, error = session.preview(CHANGED_RUST)
        checker.note(prefix + "_prepare_is_open_by_default", ok, json.dumps(error))
        if not ok:
            return
        preview_id = preview.get("preview_id")

        ok, _, error = session.apply(preview_id)
        refused_without_writing(
            checker, prefix + "_write_is_denied_without_a_grant", root, ok, error,
            "CF_POLICY_DENIED", KIND_DENIED,
        )
        checker.note(
            prefix + "_denial_names_the_grant_that_is_missing",
            "CODEFORGE_ALLOW_WRITE" in (error or {}).get("message", ""),
            "message=%r" % (error or {}).get("message"),
        )
        ok, _, error = session.call(
            "verification_run", {"root": root, "full": False, "plan_hash": "0" * 64}
        )
        checker.note(
            prefix + "_execute_is_denied_without_a_grant",
            (not ok) and (error or {}).get("code") == "CF_POLICY_DENIED",
            json.dumps(error),
        )
        checker.note(
            prefix + "_denial_happens_before_any_side_effect",
            workspace_hashes(root) == {TARGET: sha256_hex(VALID_RUST.encode("utf-8"))},
            "workspace=%r" % workspace_hashes(root),
        )
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def scenario_path_escape(binary, checker, record):
    """Escaping paths are refused on the writing and analysis surfaces."""
    prefix = "path_escape"
    root, program = make_workspace()
    parent = os.path.dirname(root)
    outside = os.path.join(parent, "serverflow-outside.py")
    write(outside, "outside = True\n")
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, granted_env(root, program), record, prefix)
    try:
        before = workspace_hashes(root)
        outside_before = read_bytes(outside)

        ok, _, error = session.preview("outside = False\n", path="../serverflow-outside.py")
        checker.note(
            prefix + "_escaping_edit_path_is_refused",
            (not ok) and (error or {}).get("code") == "CF_PATH_ESCAPE",
            json.dumps(error),
        )
        checker.note(
            prefix + "_escaping_edit_path_is_a_denial",
            (error or {}).get("kind") == KIND_DENIED,
            "kind=%r" % (error or {}).get("kind"),
        )
        checker.note(
            prefix + "_outside_file_is_untouched",
            read_bytes(outside) == outside_before,
            "the escape target must not be written",
        )

        ok, _, error = session.call(
            "dependency_trace", {"root": root, "from": {"path": "../../etc/passwd"}}
        )
        checker.note(
            prefix + "_escaping_selector_is_refused",
            (not ok) and (error or {}).get("code") == "CF_PATH_ESCAPE",
            json.dumps(error),
        )
        checker.note(
            prefix + "_selector_refusal_leaves_the_workspace_untouched",
            workspace_hashes(root) == before,
        )
        checker.note(
            prefix + "_nothing_was_created_inside_the_workspace",
            sorted(workspace_hashes(root)) == sorted(before),
        )
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)
        if os.path.isfile(outside):
            os.remove(outside)


def scenario_stale_preview(binary, checker, record):
    """Unknown ids and a moved worktree are conflicts, and both recover."""
    prefix = "stale_preview"
    root, program = make_workspace()
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, granted_env(root, program), record, prefix)
    try:
        ok, _, error = session.apply("preview-that-does-not-exist")
        checker.note(
            prefix + "_unknown_preview_id_is_refused",
            (not ok) and (error or {}).get("code") == "CF_CHANGE_STALE_PREVIEW",
            json.dumps(error),
        )
        checker.note(
            prefix + "_unknown_preview_id_is_not_an_internal_fault",
            (error or {}).get("code") != "CF_INTERNAL"
            and (error or {}).get("kind") == KIND_INVALID_INPUT,
            "kind=%r" % (error or {}).get("kind"),
        )

        ok, preview, error = session.preview(CHANGED_RUST)
        checker.note(prefix + "_preview_is_produced", ok, json.dumps(error))
        if not ok:
            return
        preview_id = preview.get("preview_id")

        # The worktree moves under the preview: this is the race the hash check
        # exists for, and it must surface as a conflict.
        write(os.path.join(root, TARGET), "fn main() {\n    let _ = 3;\n}\n")
        ok, _, error = session.apply(preview_id)
        checker.note(
            prefix + "_worktree_change_is_a_conflict",
            (not ok) and (error or {}).get("code") == "CF_STALE_PREVIEW",
            json.dumps(error),
        )
        checker.note(
            prefix + "_race_is_not_reported_as_an_internal_fault",
            (error or {}).get("code") not in ("CF_INTERNAL", "CF_TRANSPORT"),
            "code=%r" % (error or {}).get("code"),
        )
        checker.note(
            prefix + "_the_newer_worktree_bytes_survive",
            read_bytes(os.path.join(root, TARGET)).decode("utf-8")
            == "fn main() {\n    let _ = 3;\n}\n",
        )
        checker.note(
            prefix + "_a_refused_race_leaves_no_transaction",
            not history_records(root),
            "history=%r" % [name for name, _ in history_records(root)],
        )

        # Recovery: preview from the bytes that are actually there.
        ok, preview, error = session.preview(VALID_RUST)
        checker.note(prefix + "_re_preview_is_produced", ok, json.dumps(error))
        if not ok:
            return
        ok, applied, error = session.apply(preview.get("preview_id"))
        checker.note(prefix + "_recovery_lands_the_change", ok, json.dumps(error))
        if ok:
            checker.note(
                prefix + "_recovery_writes_the_expected_bytes",
                read_bytes(os.path.join(root, TARGET)).decode("utf-8") == VALID_RUST,
            )
            checker.note(
                prefix + "_recovery_records_one_transaction",
                len(history_records(root)) == 1,
            )
            checker.observed(prefix + "_recovered_transaction", applied.get("transaction_id"))
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def scenario_plan_change(binary, checker, record):
    """A plan hash that no longer matches is refused; without one, it re-derives."""
    prefix = "plan_change"
    root, program = make_workspace()
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, granted_env(root, program), record, prefix)
    try:
        ok, plan, error = session.call("verification_plan", {"root": root, "full": False})
        checker.note(prefix + "_plan_is_produced", ok, json.dumps(error))
        if not ok:
            return
        original_hash = plan.get("plan_hash")
        checker.observed(prefix + "_original_plan_hash", original_hash)

        ok, _, error = session.call(
            "verification_run", {"root": root, "full": False, "plan_hash": "0" * 64}
        )
        checker.note(
            prefix + "_wrong_plan_hash_is_refused",
            (not ok) and (error or {}).get("code") == "CF_VERIFY_PLAN_MISMATCH",
            json.dumps(error),
        )
        checker.note(
            prefix + "_plan_mismatch_is_a_conflict",
            (error or {}).get("kind") == KIND_CONFLICT,
            "kind=%r" % (error or {}).get("kind"),
        )

        # A genuine change to the configured command must move the plan hash,
        # otherwise the mismatch above could be passing for the wrong reason.
        if os.name == "nt":
            changed_args = '["-n", "2", "127.0.0.1"]'
        else:
            changed_args = '["-c", "exit 0 # changed"]'
        write(
            os.path.join(root, ".codeforge.toml"),
            '[commands.syntax]\nprogram = "%s"\nargs = %s\ncwd = "."\n'
            "timeout_secs = 30\n" % (program, changed_args),
        )
        ok, plan_after, error = session.call("verification_plan", {"root": root, "full": False})
        checker.note(prefix + "_plan_is_re_derived", ok, json.dumps(error))
        if ok:
            checker.note(
                prefix + "_changing_the_command_changes_the_plan_hash",
                plan_after.get("plan_hash") != original_hash,
                "both %r" % plan_after.get("plan_hash"),
            )
            ok, _, error = session.call(
                "verification_run",
                {"root": root, "full": False, "plan_hash": original_hash},
            )
            checker.note(
                prefix + "_superseded_plan_hash_is_refused",
                (not ok) and (error or {}).get("code") == "CF_VERIFY_PLAN_MISMATCH",
                json.dumps(error),
            )
        ok, run, error = session.call("verification_run", {"root": root, "full": False})
        checker.note(
            prefix + "_running_without_a_hash_re_derives_and_runs",
            ok and bool((run or {}).get("results")),
            json.dumps(error) if not ok else "results=%r" % (run or {}).get("results"),
        )
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def scenario_workspace_busy(binary, checker, record):
    """A lock held by somebody else is a retryable conflict, and it recovers."""
    prefix = "workspace_busy"
    root, program = make_workspace()
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, granted_env(root, program), record, prefix)
    try:
        ok, preview, error = session.preview(CHANGED_RUST)
        checker.note(prefix + "_preview_is_produced", ok, json.dumps(error))
        if not ok:
            return
        preview_id = preview.get("preview_id")

        # Simulate a concurrent holder: the real lock is a `create_new` file, so
        # a foreign token in place is exactly what another process would leave.
        lock_dir = os.path.join(root, ".codeforge")
        os.makedirs(lock_dir, exist_ok=True)
        lock_path = os.path.join(lock_dir, "workspace.lock")
        foreign_token = "other-process-token"
        write(lock_path, foreign_token)

        before = workspace_hashes(root)
        ok, _, error = session.apply(preview_id)
        checker.note(
            prefix + "_held_lock_is_a_conflict_not_an_internal_fault",
            (not ok) and (error or {}).get("code") == "CF_WORKSPACE_BUSY",
            json.dumps(error),
        )
        checker.note(
            prefix + "_held_lock_conflict_is_retryable",
            (error or {}).get("kind") == KIND_CONFLICT and (error or {}).get("retryable") is True,
            "kind=%r retryable=%r" % ((error or {}).get("kind"), (error or {}).get("retryable")),
        )
        checker.note(
            prefix + "_busy_refusal_writes_nothing",
            workspace_hashes(root) == before,
            "workspace=%r" % workspace_hashes(root),
        )
        checker.note(
            prefix + "_busy_refusal_records_no_transaction",
            not history_records(root),
        )
        checker.note(
            prefix + "_a_foreign_lock_is_not_consumed",
            os.path.isfile(lock_path) and read_bytes(lock_path).decode("utf-8") == foreign_token,
            "the lock belongs to whoever took it; a refusal must not delete it",
        )

        os.remove(lock_path)
        ok, applied, error = session.apply(preview_id)
        checker.note(prefix + "_retry_after_release_lands", ok, json.dumps(error))
        if ok:
            checker.note(
                prefix + "_retry_writes_the_expected_bytes",
                read_bytes(os.path.join(root, TARGET)).decode("utf-8") == CHANGED_RUST,
            )
            checker.note(
                prefix + "_retry_records_one_transaction",
                len(history_records(root)) == 1,
            )
            checker.observed(prefix + "_retry_transaction", applied.get("transaction_id"))
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


def scenario_cancellation(binary, checker, record):
    """A cancel that precedes the request aborts the apply through the tombstone."""
    prefix = "cancellation"
    root, program = make_workspace()
    log("scenario %s workspace: %s" % (prefix, display_path(root)))
    session = Session(binary, root, granted_env(root, program), record, prefix)
    try:
        ok, preview, error = session.preview(CHANGED_RUST)
        checker.note(prefix + "_preview_is_produced", ok, json.dumps(error))
        if not ok:
            return
        preview_id = preview.get("preview_id")

        session.client.notify(
            "notifications/cancelled",
            {"requestId": CANCELLED_REQUEST_ID, "reason": "serverflow tombstone"},
        )
        ok, _, error = session.apply(preview_id, rid=CANCELLED_REQUEST_ID)
        checker.note(
            prefix + "_cancelled_apply_is_reported_as_cancelled",
            (not ok) and (error or {}).get("code") == "CF_CANCELLED",
            json.dumps(error),
        )
        checker.note(
            prefix + "_cancellation_is_a_cancelled_kind",
            (error or {}).get("kind") == KIND_CANCELLED,
            "kind=%r" % (error or {}).get("kind"),
        )
        checker.note(
            prefix + "_cancelled_apply_writes_nothing",
            read_bytes(os.path.join(root, TARGET)) == VALID_RUST.encode("utf-8"),
            "on disk %r" % read_bytes(os.path.join(root, TARGET)).decode("utf-8", "replace"),
        )
        checker.note(
            prefix + "_cancelled_apply_records_no_transaction",
            not history_records(root),
        )
        checker.note(
            prefix + "_cancelled_apply_takes_no_lock",
            not os.path.exists(os.path.join(root, ".codeforge", "workspace.lock")),
        )
        checker.note(prefix + "_server_still_healthy", session.healthy())
    finally:
        session.close()
        shutil.rmtree(root, ignore_errors=True)


SCENARIOS = (
    ("authorized_success_chain", scenario_success_chain),
    ("verification_gate", scenario_verification_gate),
    ("missing_trusted_grant", scenario_missing_grant),
    ("path_escape", scenario_path_escape),
    ("stale_preview_and_race", scenario_stale_preview),
    ("verification_plan_change", scenario_plan_change),
    ("workspace_busy_and_recovery", scenario_workspace_busy),
    ("cancellation_before_registration", scenario_cancellation),
)


def main(argv=None):
    argv = list(sys.argv if argv is None else argv)
    binary = resolve_binary(argv)
    log("server binary: %s" % display_path(binary))

    record = {
        "harness": display_path(os.path.join(_HERE, "verify_server_side_success_flow.py")),
        "binary": display_path(binary),
        "platform": sys.platform,
        "checks": {},
        "observations": {},
        "scenarios": [name for name, _ in SCENARIOS],
        "calls": [],
    }
    checker = Checker(record)

    for name, scenario in SCENARIOS:
        log("\n=== %s ===" % name)
        try:
            scenario(binary, checker, record)
        except Exception as failure:  # noqa: BLE001 - a crash is a failed scenario
            checker.note(name + "_completed_without_crashing", False, repr(failure))
            log("FAIL %s crashed: %r" % (name, failure))

    record["server_side_passed"] = checker.passed
    record["checks_passed"] = sorted(k for k, v in record["checks"].items() if v)
    record["checks_failed"] = sorted(k for k, v in record["checks"].items() if not v)
    record["track_2_real_external_agent"] = (
        "BLOCKED: conditions 1 and 2 need a real external MCP client to choose "
        "and adapt to tools autonomously; this harness drives a fixed sequence "
        "and must not be counted as that track"
    )
    record["unverified"] = [
        "the transaction `integrity` hash is asserted present, not recomputed",
        "mid-flight cancellation (cancel while a tool is running) is not covered "
        "here; see crates/codeforge-mcp/tests/stdio_cancellation.rs",
        "a true two-process apply race is simulated with a foreign lock file, not "
        "produced by a second server process",
        "this run is evidence for %s only; other platforms need their own run"
        % sys.platform,
    ]

    log("\n=== acceptance record (JSON) ===")
    log(json.dumps(record, indent=2, ensure_ascii=False))
    log("=== summary ===")
    log("track 1 (programmatic server side): %s" % ("PASS" if checker.passed else "FAIL"))
    log("track 2 (real external agent):      BLOCKED (by design)")
    if checker.passed:
        log("NOTE: green here is NOT a real-agent pass and NOT cross-platform evidence.")
    return 0 if checker.passed else 1


if __name__ == "__main__":
    sys.exit(main())