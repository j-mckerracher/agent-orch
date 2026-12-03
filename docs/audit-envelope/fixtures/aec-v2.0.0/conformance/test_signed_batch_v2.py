"""V2 framing, registered event profiles, and receipt conformance."""

import copy
import hashlib
import json
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, FormatChecker
from referencing import Registry, Resource

from conformance.test_contracts import semantic_error

ROOT = Path(__file__).resolve().parents[1]
APP_SCHEMA = "schemas/application-cloud/v1/event.schema.json"
APP_EVENTS = "fixtures/application-cloud/v1/events"


def load_json(path):
    return json.loads((ROOT / path).read_text())


def fixture_bytes(path):
    return (ROOT / "fixtures/batches/v2" / path).read_bytes()


def local_profile_registry():
    registry = Registry()
    for path in ["schemas/v1/event.schema.json", "schemas/v2/event.schema.json", APP_SCHEMA]:
        schema_path = ROOT / path
        if not schema_path.exists():
            continue
        schema = json.loads(schema_path.read_text())
        registry = registry.with_resource(schema["$id"], Resource.from_contents(schema))
    return registry


def batch_semantic_error(batch):
    if batch["day_utc"] != batch["created_at_utc"][:10]:
        return "day_utc"
    event_ids = [event["event_id"] for event in batch["events"]]
    if len(event_ids) != len(set(event_ids)):
        return "duplicate_event_id"
    for event in batch["events"]:
        if event.get("schema") in ("mcao.siem.event/v1", "mcao.siem.event/v2"):
            error = semantic_error(event)
            if error:
                return error
    return None


def receipt_semantic_error(receipt, batch):
    results = receipt["results"]
    if len(results) != len(batch["events"]):
        return "result_count"
    if [result["event_id"] for result in results] != [
        event["event_id"] for event in batch["events"]
    ]:
        return "result_order"
    allowed_reasons = {
        "accepted": set(),
        "duplicate": set(),
        "quarantined": {"signing_key_revoked", "policy_quarantine"},
        "rejected": {
            "event_invalid",
            "unsupported_profile",
            "producer_unauthorized",
            "event_id_conflict",
            "batch_id_conflict",
            "signing_principal_unauthorized",
        },
        "retryable": {
            "dependency_unavailable",
            "key_registry_unavailable",
            "capacity_exhausted",
            "temporarily_unavailable",
        },
    }
    for result in results:
        reason = result.get("reason")
        if reason is not None and reason not in allowed_reasons[result["result"]]:
            return "reason_status"
    return None


class SignedBatchV2Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.batch_schema = load_json("schemas/batch/v2/batch.schema.json")
        cls.receipt_schema = load_json("schemas/batch/v2/receipt.schema.json")
        Draft202012Validator.check_schema(cls.batch_schema)
        Draft202012Validator.check_schema(cls.receipt_schema)
        cls.batch_validator = Draft202012Validator(
            cls.batch_schema,
            registry=local_profile_registry(),
            format_checker=FormatChecker(),
        )
        cls.receipt_validator = Draft202012Validator(
            cls.receipt_schema, format_checker=FormatChecker()
        )
        cls.app_schema_path = ROOT / APP_SCHEMA
        cls.app_event_path = ROOT / APP_EVENTS / "authentication.accepted.json"

    def test_registered_schema_ids_and_closed_fields(self):
        self.assertEqual(
            self.batch_schema["$id"],
            "urn:motif:audit-event-contracts:signed-batch:v2",
        )
        self.assertEqual(
            self.receipt_schema["$id"],
            "urn:motif:audit-event-contracts:signed-batch-receipt:v2",
        )
        self.assertEqual(
            set(self.batch_schema["properties"]),
            {
                "schema",
                "batch_id",
                "signing_principal_id",
                "day_utc",
                "created_at_utc",
                "signing_key_id",
                "signature",
                "events",
            },
        )
        self.assertEqual(
            set(self.receipt_schema["properties"]),
            {"schema", "batch_id", "batch_sha256", "receipt_sha256", "results"},
        )
        items = self.batch_schema["properties"]["events"]["items"]
        self.assertEqual(
            {branch["then"]["$ref"] for branch in items["allOf"]},
            {
                "urn:motif:audit-event-contracts:siem-event:v1",
                "urn:motif:audit-event-contracts:siem-event:v2",
                "urn:motif:audit-event-contracts:application-cloud-event:v1",
            },
        )
        selectors = items["oneOf"]
        self.assertEqual(
            {key for branch in selectors for key in branch["properties"]},
            {"schema", "profile_version"},
        )
        self.assertEqual(
            selectors[0]["properties"]["schema"]["const"], "mcao.siem.event/v1"
        )
        self.assertEqual(
            selectors[1]["properties"]["profile_version"]["const"],
            "motif.audit.application-cloud/v1",
        )
        self.assertTrue(self.batch_schema["additionalProperties"] is False)
        self.assertTrue(self.receipt_schema["additionalProperties"] is False)

    def test_positive_vector_and_registered_legacy_event_semantics(self):
        batch = load_json("fixtures/batches/v2/positive.json")
        self.batch_schema_validator_for_events(batch, legacy_only=True)
        self.assertIsNone(batch_semantic_error(batch))
        self.assertLessEqual(len(fixture_bytes("positive.json")), 4 << 20)
        self.assertLessEqual(len(batch["events"]), 1000)

    def test_application_profile_uses_profile_version_and_local_schema(self):
        batch = load_json("fixtures/batches/v2/positive.json")
        application_events = [
            event for event in batch["events"] if "profile_version" in event
        ]
        if not self.app_schema_path.exists() or not self.app_event_path.exists():
            self.skipTest(
                "application-cloud profile branch is not integrated in this worktree"
            )
        self.assertTrue(application_events)
        approved_event = load_json(str(self.app_event_path.relative_to(ROOT)))
        self.assertEqual(application_events, [approved_event])
        self.batch_validator.validate(batch)
        from conformance.application_cloud_v1 import validate_event

        self.assertEqual(validate_event(approved_event), ())
        bad_alias = copy.deepcopy(batch)
        app_event = next(
            event for event in bad_alias["events"] if "profile_version" in event
        )
        app_event["schema"] = "motif.audit.application-cloud/v1"
        self.assertFalse(self.batch_validator.is_valid(bad_alias))
        self.assertNotEqual(
            batch["signing_principal_id"],
            approved_event["producer"]["id"],
        )

    def test_invalid_profiles_semantics_and_duplicate_event_ids_are_rejected(self):
        batch = load_json("fixtures/batches/v2/positive.json")
        legacy_batch = copy.deepcopy(batch)
        legacy_batch["events"] = [
            event
            for event in batch["events"]
            if event.get("schema") == "mcao.siem.event/v1"
        ]
        legacy_batch["events"][0]["unapproved"] = True
        self.assertFalse(self.batch_validator.is_valid(legacy_batch))

        duplicate = copy.deepcopy(batch)
        duplicate["events"][1]["event_id"] = duplicate["events"][0]["event_id"]
        self.assertEqual(batch_semantic_error(duplicate), "duplicate_event_id")

        wrong_day = copy.deepcopy(batch)
        wrong_day["day_utc"] = "2026-01-02"
        self.assertEqual(batch_semantic_error(wrong_day), "day_utc")

        wrong_legacy_semantics = copy.deepcopy(legacy_batch)
        wrong_legacy_semantics["events"][0]["event_id"] = "audit.finding:wrong"
        self.assertEqual(batch_semantic_error(wrong_legacy_semantics), "event_id")

        activity = load_json("fixtures/events/valid/activity.json")
        activity["data"]["actor"]["id"] = "synthetic-other-actor"
        self.assertEqual(semantic_error(activity), "actor_identity")

        unknown_profile = copy.deepcopy(legacy_batch)
        unknown_profile["events"][0]["schema"] = "unregistered/v1"
        self.assertFalse(self.batch_validator.is_valid(unknown_profile))

    def batch_schema_validator_for_events(self, batch, legacy_only=False):
        candidate = copy.deepcopy(batch)
        if legacy_only:
            candidate["events"] = [
                event
                for event in candidate["events"]
                if event.get("schema") == "mcao.siem.event/v1"
            ]
        self.batch_validator.validate(candidate)

    def test_signature_and_canonical_vectors_match_frozen_bytes(self):
        vectors = load_json("fixtures/batches/v2/vectors.json")["vectors"]
        for vector in vectors:
            with self.subTest(vector=vector["name"]):
                payload = fixture_bytes(vector["payload"])
                self.assertEqual(
                    hashlib.sha256(payload).hexdigest(), vector["payload_sha256"]
                )
                batch = load_json(f"fixtures/batches/v2/{vector['batch']}")
                self.assertEqual(batch["signature"], vector["signature_base64"])

    def test_receipt_digest_order_and_result_semantics(self):
        batch = load_json("fixtures/batches/v2/positive.json")
        receipt = load_json("fixtures/batches/v2/receipt.json")
        self.receipt_validator.validate(receipt)
        self.assertIsNone(receipt_semantic_error(receipt, batch))
        self.assertEqual(receipt["batch_id"], batch["batch_id"])
        self.assertEqual(
            receipt["batch_sha256"],
            hashlib.sha256(fixture_bytes("positive.payload.json")).hexdigest(),
        )
        receipt_payload = fixture_bytes("receipt.payload.json")
        without_digest = {
            key: value for key, value in receipt.items() if key != "receipt_sha256"
        }
        self.assertEqual(json.loads(receipt_payload), without_digest)
        self.assertEqual(
            hashlib.sha256(receipt_payload).hexdigest(), receipt["receipt_sha256"]
        )

        wrong_order = copy.deepcopy(receipt)
        wrong_order["results"][0], wrong_order["results"][1] = (
            wrong_order["results"][1],
            wrong_order["results"][0],
        )
        self.assertEqual(receipt_semantic_error(wrong_order, batch), "result_order")

        bad_reason = copy.deepcopy(receipt)
        bad_reason["results"][0]["reason"] = "raw-payload-value"
        self.assertFalse(self.receipt_validator.is_valid(bad_reason))

        for result in ["accepted", "duplicate", "quarantined", "rejected", "retryable"]:
            candidate = copy.deepcopy(receipt)
            candidate["results"][0]["result"] = result
            self.assertTrue(self.receipt_validator.is_valid(candidate), result)

    def test_signer_batch_id_replay_conflict_vector(self):
        replay = load_json("fixtures/batches/v2/replay-conflict.json")
        self.assertEqual(
            replay["same_content_replay"]["batch_sha256"],
            replay["original"]["batch_sha256"],
        )
        self.assertEqual(replay["same_content_replay"]["result"], "duplicate")
        self.assertEqual(
            replay["changed_content"]["signing_principal_id"],
            replay["original"]["signing_principal_id"],
        )
        self.assertEqual(
            replay["changed_content"]["batch_id"], replay["original"]["batch_id"]
        )
        self.assertNotEqual(
            replay["changed_content"]["batch_sha256"],
            replay["original"]["batch_sha256"],
        )
        self.assertEqual(replay["changed_content"]["result"], "rejected")
        self.assertEqual(replay["changed_content"]["reason"], "batch_id_conflict")


if __name__ == "__main__":
    unittest.main()
