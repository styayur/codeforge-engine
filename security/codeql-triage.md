# CodeQL alert triage record

> Recorded 2026-12-14 while working the `genesis/g1-implementation` branch.
> Alert data pulled read-only from `GET /repos/styayur/codeforge-engine/code-scanning/alerts`
> and `/instances`. **No remote disposition was changed by this record.**

This file exists because `docs/genesis/RISKS.md` R-12 claimed the seven alerts had
`dismissal_reason=null` and "no disposition trail". That claim is wrong — every alert
carries a reason, a dismisser, a timestamp and a comment. What is actually missing is a
*durable, reviewable* record of whether each dismissal is technically sound, and that is
what this file provides.

## 1. Summary

| Fact | Value |
|---|---|
| Alerts | 7 total, **0 open**, all 7 `dismissed` |
| Rules | 6 × `rust/access-invalid-pointer` (severity `error`), 1 × `rust/cleartext-logging` (`warning`) |
| Locations | all inside `vendor/glib/` — no first-party file is flagged |
| Dismisser / date | `styayur`, 2026-12-03T04:10:31Z–04:10:34Z |
| Reason recorded | `false positive` for all 7 |
| Analyzer | CodeQL 2.27.6, language `rust`, runner `ubuntu-latest`, **`build-mode: none`** |
| Analyzed commit | `9c04c556fea242d70f41719d7bcf816c181525c9` (the G0 audit baseline) |
| `vendor/glib` since that commit | **unchanged** (`git diff --stat 9c04c55 HEAD -- vendor/glib` is empty) |
| Analyses after that commit | many, all on `refs/pull/89/head`, latest 2026-12-14T14:15:31Z, still 0 open |

## 2. The decisive fact: reachability

`cargo tree --offline -i glib` on the host target (Windows) prints **"nothing to print"** —
glib has **no** edge in the default workspace graph. With
`--target x86_64-unknown-linux-gnu` the only path is:

```text
glib 0.18.5 (vendor/glib)
└── atk 0.18.2 → gtk 0.18.2 → { muda, tao, webkit2gtk, tauri-runtime-wry, … }
    └── tauri 2.12.7 → codeforge-desktop (apps/desktop/src-tauri)
```

So glib is compiled **only on Linux, and only for the desktop app**. No CLI, core,
MCP, transform, verification, workspace, evidence or fleet binary contains it — on any
platform. The six `error`-level alerts therefore cannot affect a shipped CLI or MCP
artifact, and the desktop artifacts that could contain them are Linux GTK3 builds.

This is consistent with `security/glib-backport.md`: the vendored crate is the exact
crates.io 0.18.5 archive (checksum in `glib-provenance.json`) plus one upstream
gtk-rs-core commit, and `verify_glib_backport.py` verifies **all vendored bytes**.
Editing `vendor/glib/` to silence a scanner would break that provenance check, so
"fix it in place" is not an available remedy without abandoning the backport story.

## 3. Per-alert record

Line numbers are at the analyzed commit `9c04c55`, which is byte-identical to today's tree.

| # | Rule | Location | What is actually there | Sound? |
|---|---|---|---|---|
| 1 | `access-invalid-pointer` | `vendor/glib/src/object.rs:470` | `debug_assert_ne!((*ptr).ref_count, 0);` inside `FromGlibPtrNone<*mut GObject> for ObjectRef::from_glib_none`, immediately preceded by `debug_assert!(!ptr.is_null());` (line 469) | **Yes, but for a different reason than recorded** |
| 2 | `access-invalid-pointer` | `vendor/glib/src/object.rs:493` | Same pair inside `FromGlibPtrFull<*mut GObject> for ObjectRef::from_glib_full` (null assert at line 492) | **Yes, same reason** |
| 3 | `access-invalid-pointer` | `vendor/glib/src/subclass/boxed.rs:76` | `#[derive(…, glib::Boxed)]` on `struct MyBoxed(String)` — inside `#[cfg(test)] mod test` (opens at line 67) | **Yes**: test-only code that never ships |
| 4 | `access-invalid-pointer` | `vendor/glib/src/value.rs:462` | `g_value_init(dest, (*src).g_type);` in the private helper `copy_into_value` | **Plausible**: `src`/`dest` are caller-owned GValue slots; helper is `unsafe fn` with no public entry |
| 5 | `access-invalid-pointer` | `vendor/glib/src/value.rs:470` | `if (*value).g_type != G_TYPE_INVALID { … }` in the private helper `clear_value` | **Plausible**, same reasoning |
| 6 | `access-invalid-pointer` | `vendor/glib/src/collections/ptr_slice.rs:900` | `ptr::write(p, Ptr::from(null_mut()))` after `ptr::drop_in_place` in a `while self.len > len` loop that decrements first | **Yes**, and the recorded comment matches this code exactly |
| 7 | `cleartext-logging` | `vendor/glib/src/log.rs:85` | `panic!("Unknown log level: {value}")` where `value` is a `u32` GLogFlags bitmask | **Yes**, and the recorded comment matches exactly |

Each alert has exactly **one** instance (`/instances` length = 1), so the recorded
`location` is authoritative — the long repeated message text is a SARIF aggregation
artifact, not evidence of many merged paths.

## 4. Finding: the recorded reason for alerts 1–5 names the wrong types

Alerts 1, 2, 3, 4 and 5 all carry the **same** dismissal comment:

> SARIF conflates generic from_glib implementations. These calls convert C
> charset/hostname strings or checked non-null GError out-parameters into
> GString/Option/Error, **never GObject/GValue/MyBoxed**. The reported source-to-sink
> paths are infeasible.

That sentence rules out exactly the three types the flagged code is written in:

- alerts 1 and 2 are `ObjectRef` ⇄ `*mut GObject` conversions — **GObject**;
- alert 3 is the `glib::Boxed` derive for `MyBoxed` — **MyBoxed**;
- alerts 4 and 5 dereference `*mut GValue` / `*const GValue` — **GValue**.

No flagged line touches a charset conversion, a hostname, or a `GError` out-parameter.
The comment reads as if it were written for a different set of findings and then applied
to all five. Alerts 6 and 7, by contrast, have specific comments that match their code.

**Consequence:** the dismissals have a trail but alerts 1–5's recorded *rationale* is not
reliable, so a future reviewer cannot re-derive the decision from it. The defensible
rationales are the ones in column 4 of §3 — chiefly that the dereference sits inside
`debug_assert_ne!` (compiled out of release builds, and null-asserted one line earlier in
debug builds), and that alert 3 is `#[cfg(test)]`-only.

This was **not** corrected on GitHub. Rewriting a security disposition is an external
state change and is outside the standing authorization; it is listed as a decision item
in §6 instead.

## 5. Finding: the CodeQL configuration is not in this repository

No workflow file references CodeQL — `grep -rln codeql .github/` returns nothing, and the
only workflow mentioning SARIF upload is `examples/github-actions/codeforge.yml`, which
is a sample for *consumers* of CodeForge output. Yet analyses run on every PR head.

So the analysis is configured **outside version control** (GitHub default setup). Two
consequences worth stating plainly:

1. The query set, build mode and any path filter are **not reviewable** in a diff and
   can change without appearing in any PR.
2. `build-mode: none` means CodeQL analysed Rust **without building it**. Pointer
   provenance across the `glib`/`glib-sys` FFI boundary is exactly what a build-less
   analysis resolves worst, which is consistent with all six pointer alerts landing in
   vendored FFI wrappers and none in first-party code.

The remedy is a configuration change, not an ignore list. Options, in order of
preference:

- Add a version-controlled CodeQL workflow that builds the Rust workspace for real
  (`build-mode: default`) and records, in the workflow file, an explicit decision about
  whether `vendor/**` is in scope.
- If `vendor/**` is excluded, the exclusion must be justified **in the workflow** by the
  reachability fact in §2 plus the existing `glib-security.yml` provenance checks — not
  by a bare path filter added to make the run green.
- Do **not** add CodeQL ignores, and do not re-open or re-dismiss the seven alerts to
  change a status colour.

## 6. Decision items (need the repository owner)

1. Whether to re-document alerts 1–5 on GitHub with the rationale from §3 column 4, or
   to accept the existing comments as-is and rely on this file. Changing a dismissal is a
   remote security-state change; it was deliberately not done here.
2. Whether to bring CodeQL configuration into version control (§5), and if so whether
   `vendor/**` is in scope.
3. Whether the Linux desktop build should be added to the CodeQL matrix. Today the only
   target that compiles glib is not the target the analysis runs on, so the six
   `error` alerts are, strictly, reported for code the analyzer never built.

## 7. Not verified

- The dismissal comments were assessed against the recorded `location` only. If GitHub's
  SARIF ingest dropped trace paths, the original comment may have been written against a
  wider path set that is no longer retrievable through the API.
- Alerts 4 and 5 are marked "plausible" rather than "sound": confirming them would need
  the call sites of `copy_into_value`/`clear_value` traced through the `GValue` wrapper,
  which was not done.
- Whether `build-mode: none` is the configured default or a consequence of the missing
  workflow cannot be determined from the API alone; only the per-instance `environment`
  field is observable.
- No local CodeQL run was performed; every statement above comes from the GitHub API,
  `cargo tree` and reading the vendored source.