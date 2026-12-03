# Offline contract review bundles

The preparation CLI selects a fixed, reviewed input set. It does not walk the repository.

| Selection | Contents |
| --- | --- |
| `v1` | The original 32 legacy specification, compatibility, provenance, schema, canonicalizer and fixture files. Its input set and bytes are unchanged. |
| `v1.0.0` | All legacy inputs plus the approved application/cloud v1 and signed-batch v2 schemas, specifications, vectors, reference validators, this process document and runnable conformance tests. The complete set has 59 files and five schema URNs. |

Provisional application/cloud files are excluded from both selections. The repository release
version is distinct from each contained wire profile version.

Build and verify locally:

```sh
bundle_dir="$(mktemp -d)"
bundle="$bundle_dir/motif-audit-v1.0.0.tar.gz"
digest="$(python3 tools/build_release.py build --selection v1.0.0 --source-revision "$(git rev-parse HEAD)" --output "$bundle")"
python3 tools/build_release.py verify "$bundle" --sha256 "$digest"
```

Build requires the full commit ID to exist in the local Git repository. Every selected path must be a regular `100644` file in that commit and match its working-tree bytes. Untracked proposal/tooling files and unrelated changes do not block the build. A selected uncommitted change does.

Git replacement refs are disabled for provenance reads. The builder permits at most 8 MiB per selected file and 32 MiB of selected source bytes. The manifest has a separate 1 MiB allowance. Verification caps the compressed archive at 64 MiB and bounds all gzip expansion before parsing tar headers, including hidden metadata and padding. It accepts the exact normalized regular-file sequence and rejects PAX/GNU extension headers, extra members and nonzero trailing data. No archive is extracted to the filesystem.

Verification hashes and parses one bounded temporary snapshot of the compressed bytes. A source pathname replacement cannot substitute different content between the checksum and archive checks. The result describes that snapshot; it cannot prevent later changes to the caller's file.

The deterministic gzip tar contains `manifest.json` and the exact selected files. The manifest records the bundle format, input selection, source commit, registered schema IDs, and each file's SHA-256. The build command prints the archive SHA-256; `verify` checks it, the bounded archive structure, exact registered file set, provenance fields, and every content digest. Obtain the expected archive checksum from a trusted build or review record. Verification alone does not authenticate a publisher or independently resolve the recorded source commit. The output format is `motif-audit-release-bundle/v1` and artifact kind is `offline-review-preparation`.

After verification, a trusted operator can extract the `v1.0.0` bundle into an empty directory.
Install the test dependencies and run both conformance suites there:

```sh
python3 -m venv .venv
.venv/bin/python -m pip install -r requirements-test.txt
.venv/bin/python -m unittest discover -s conformance -p 'test_*.py' -v
PATH="$PWD/.venv/bin:$PATH" go test ./...
```

The archive
contains all registered-profile test dependencies and fixtures, without requiring a Git checkout
or cloud credentials. Dependency installation can require network access. The source repository's
provisional-candidate and release-tool tests are intentionally absent from the artifact.

This is local review preparation, not a published release. It creates no tag, signature or cloud
artifact. The profile design is owner-approved, but a real release still needs review of the
registered implementation and exact artifact, followed by immutable publication. Only then can
accepting readers adopt it. Deployed reader evidence gates producer enablement. See the approved
[release decisions](application-cloud-profile-release-decisions.md) and
[compatibility and adoption](compatibility.md). Concrete deployed key registries, pseudonymization
keys, retention and actor/producer authorization remain consumer-owned deployment gates.
