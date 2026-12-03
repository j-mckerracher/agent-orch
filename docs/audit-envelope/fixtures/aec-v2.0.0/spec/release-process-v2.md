# Offline contract review bundles: v2.0.0

This document defines the `v2.0.0` selection. Its shared rules (bounds, verification, reproduction and conformance commands) are those of [release-process.md](release-process.md). That document describes the frozen `v1.0.0` process, and its rules apply unchanged to `v2.0.0`.

The preparation CLI selects a fixed, reviewed input set. It does not walk the repository.

| Selection | Contents |
| --- | --- |
| `v2.0.0` | All `v1.0.0` inputs plus the approved siem event v2 and application/cloud v2 schemas, specifications (the siem v1 `prev_hash` chain rules are ratified in the siem event v2 specification), vectors, reference validators, this process document and runnable conformance tests. The complete set has 88 files and seven schema URNs. |

Provisional application/cloud files are excluded from every selection. The repository release
version is distinct from each contained wire profile version.

Build and verify locally:

```sh
bundle_dir="$(mktemp -d)"
bundle="$bundle_dir/motif-audit-v2.0.0.tar.gz"
digest="$(python3 tools/build_release.py build --selection v2.0.0 --source-revision "$(git rev-parse HEAD)" --output "$bundle")"
python3 tools/build_release.py verify "$bundle" --sha256 "$digest"
```

To reproduce a published `v2.0.0` archive, check out its release commit in a separate clone and build with `--source-revision "$(git rev-parse 'v2.0.0^{commit}')"`. Building at a later `HEAD` can produce a different archive and checksum.

Three `v1.0.0` inputs differ from release commit `9f93a59cccde8ec2165e785a0b64a5f03de26713` because DPES-739 changed them on `main`: `schemas/batch/v2/batch.schema.json`, `conformance/reference/strict_v2.go`, and `conformance/test_signed_batch_v2.py`. `v2.0.0` carries their current bytes. The published `v1.0.0` archive reproduces from `9f93a59`; a `v1.0.0` build from a later `HEAD` does not match its digest.
