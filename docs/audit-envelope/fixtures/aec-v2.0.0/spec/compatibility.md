# Compatibility and adoption

## Inspected baseline

Evidence is pinned to data API `641589204da8f1b89ef099febe132cfac6169650` and Firstmate
`1b3b333621ff51fc605910b15823cb27ea271b90`. This is source inspection, not a deployment probe.

| Component | Evidence at inspected revision | Consequence |
| --- | --- | --- |
| Data API validator | `internal/ingest/event.go` lists four data API types | Rejects `audit.activity` as `event_type` |
| Firstmate mapper | Python mapper and Rust mapped fixture exist | Mapping does not establish successful ingest |
| Data API entry point | `cmd/awopt-api/main.go` omits `WithAuditIngest` | Default source wiring leaves ingest unavailable |
| Data API adapters | Inspected package has fake seams and no production Cloud Logging writer | Extraction does not complete deployment |

The schemas describe producer output. The current receiver checks allowlists and selected rules
more permissively than OpenAPI producer types. A schema pass does not prove receiver support; a
receiver pass does not prove conformance, redaction, authorization, or production delivery.

The source activity schema double-escapes regexes for dotted events, timestamps, and PR URLs.
The new SIEM schema follows the prose and existing mapper fixture instead. This changes the new
schema artifact, not the wire ID or canonicalizer. Provenance records the adaptation.

## Ownership and versions

This repository owns SIEM wire semantics and conformance artifacts. Applications retain source
envelopes, chain serialization, sanitizers, identity/authorization, keys, writers, shippers, ingest
adapters, and deployment. Source copies stay until consumers adopt an immutable release.

Repository release versions and event `schema` strings are separate identifiers. This branch is
unreleased. Review it with affected producer, receiver, and security/privacy owners before release.

- Preserve `mcao.siem.event/v1` and all five documented type meanings during extraction.
- Changed canonical bytes/meanings, required members, closed-object fields, and incompatible
  enum/identity changes need a new wire version.
- New types may retain the ID only if existing meanings stay intact; old closed validators still
  reject them. Publish the updated contract and accepting readers first.
- Never silently change golden bytes as a documentation correction.
- Keep old artifacts available during deprecation and record actual consumer pins before removal.

MCAO activity v1 defines no general application/service identity or cloud parent/helper/attempt
fields. Do not insert those IDs, roles, or OIDC claims into closed v1 objects. A versioned profile
must define them and review their privacy properties first.

## Adoption sequence

1. Review and merge the extraction after conformance and repository checks.
2. Agree the application/cloud profile and version change in migration task A0-02.
3. Publish immutable specs, schemas, fixtures, release commit, and SHA-256 artifact checksums.
4. Pin the release in receiving validators and production adapters before enabling new output.
5. Qualify Python/Rust/Go adapters with the same vectors, including exact signed-byte checks.
6. Verify authenticated ingest, retries, duplicate/conflict handling, quarantine, privacy, actual
   destination entries, retention, and recovery before declaring end-to-end delivery.
7. Redirect legacy documentation and remove duplicate schemas only after their consumers adopt.

No release, deployment, consumer cutover, or deletion is part of the extraction branch.
