"""Conformance tests consume frozen, language-neutral profile vectors."""

from copy import deepcopy
import json
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, FormatChecker

import application_cloud_v1 as profile

ROOT = Path(__file__).resolve().parents[1]
FIXTURE_ROOT = ROOT / "fixtures/application-cloud/v1"
VECTOR_PATH = FIXTURE_ROOT / "vectors.json"
RAW_EVENT_PATH = FIXTURE_ROOT / "events/authentication.accepted.json"


def load(path):
    return json.loads(path.read_text())


def load_raw_event(path):
    return profile.decode_raw_event(path.read_bytes())


def uid(number):
    return f"019a0000-0000-7000-8000-{number:012x}"


def reseal(events):
    for index, event in enumerate(events):
        event["sequence"] = index
        event["previous_event_hash"] = (
            None if index == 0 else profile.event_hash(events[index - 1])
        )


class ApplicationCloudV1Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.vectors = load(VECTOR_PATH)
        cls.schema = load(ROOT / "schemas/application-cloud/v1/event.schema.json")
        Draft202012Validator.check_schema(cls.schema)
        cls.validator = Draft202012Validator(cls.schema, format_checker=FormatChecker())
        cls.raw_events = {
            item["name"]: item["event"] for item in cls.vectors["raw_events"]
        }

    def stream(self, name):
        return deepcopy(
            next(item for item in self.vectors["streams"] if item["name"] == name)[
                "events"
            ]
        )

    def test_registered_catalog_has_complete_frozen_event_records(self):
        names = set(self.raw_events)
        self.assertEqual(names, set(profile.EVENT_CATALOG))
        self.assertEqual(
            names, set(self.schema["$defs"]["base"]["properties"]["event_type"]["enum"])
        )
        self.assertEqual(
            names, {case["event_type"] for case in self.vectors["event_cases"]}
        )
        for name, event in self.raw_events.items():
            with self.subTest(event_type=name):
                self.validator.validate(event)
                self.assertEqual(event["event_type"], name)
                self.assertEqual(profile.validate_event(event), ())

    def test_first_raw_event_file_matches_frozen_vector(self):
        raw = RAW_EVENT_PATH.read_bytes()
        self.assertEqual(profile.validate_raw_event(raw), ())
        self.assertEqual(
            load_raw_event(RAW_EVENT_PATH), self.raw_events["authentication.accepted"]
        )

    def test_invalid_full_event_vectors_are_refused(self):
        self.assertTrue(self.vectors["invalid_events"])
        for vector in self.vectors["invalid_events"]:
            with self.subTest(vector=vector["name"]):
                self.assertEqual(
                    profile.validate_event(vector["event"]),
                    tuple(vector["expected_errors"]),
                )

    def test_schema_invalid_types_short_circuit_semantics(self):
        for name in ("event-type-container", "outcome-container"):
            event = next(
                item["event"]
                for item in self.vectors["invalid_events"]
                if item["name"] == name
            )
            self.assertEqual(profile.validate_event(event), ("schema",))

    def test_registry_authority_is_not_inferred_from_structure(self):
        event = deepcopy(self.raw_events["authentication.accepted"])
        event["producer"]["id"] = "service:synthetic-unregistered"
        self.assertEqual(profile.validate_event(event), ())

    def test_principal_actor_may_differ_from_requester_agent_stays_run_bound(self):
        event = self.raw_events["authorization.accepted"]
        self.assertNotEqual(event["actor"]["id"], event["requester"]["id"])
        self.assertEqual(profile.validate_event(event), ())
        agent = deepcopy(self.raw_events["agent.started"])
        agent["actor"]["id"] = "agent:" + uid(9999)
        self.assertIn("agent_actor_must_match_run", profile.validate_event(agent))

    def test_root_child_ancestry_and_parent_pointer(self):
        events = self.stream("direct-child-lineage-and-parent-result")
        self.assertEqual(profile.validate_stream(events), ())
        self.assertIsNone(events[0]["correlation"]["parent_run_id"])
        events[2]["correlation"]["parent_run_id"] = uid(999)
        reseal(events)
        self.assertIn("child_parent_mismatch", profile.validate_stream(events))

    def test_stream_rejects_unrelated_root_lineages_after_resealing(self):
        events = self.stream("platform-retry-uses-new-attempt-fence-execution")
        for event in events[2:]:
            event["correlation"].update(
                task_id=uid(9900), run_id=uid(9901), root_run_id=uid(9901)
            )
        reseal(events)
        self.assertTrue(all(profile.validate_event(event) == () for event in events))
        self.assertIn("stream_root_mismatch", profile.validate_stream(events))

    def test_child_task_must_differ_from_parent_after_resealing(self):
        events = self.stream("direct-child-lineage-and-parent-result")
        parent_task = events[0]["correlation"]["task_id"]
        for event in events:
            if event["correlation"]["parent_run_id"] is not None:
                event["correlation"]["task_id"] = parent_task
        reseal(events)
        self.assertTrue(all(profile.validate_event(event) == () for event in events))
        self.assertIn("child_task_matches_parent", profile.validate_stream(events))

    def test_retry_uses_new_attempt_fence_and_execution(self):
        events = self.stream("platform-retry-uses-new-attempt-fence-execution")
        self.assertEqual(profile.validate_stream(events), ())
        first = events[0]["correlation"]
        second = events[2]["correlation"]
        self.assertIsNone(first["parent_run_id"])
        self.assertTrue(
            all(
                first[key] != second[key]
                for key in ("attempt_id", "fence_id", "execution_id")
            )
        )
        for key in ("attempt_id", "fence_id", "execution_id"):
            events[2]["correlation"][key] = first[key]
        reseal(events)
        self.assertIn("attempt_identity_reused", profile.validate_stream(events))

    def test_control_transitions_have_distinct_event_ids_shared_operation_id(self):
        events = self.stream(
            "control-transitions-have-distinct-events-and-shared-operation"
        )
        self.assertEqual(profile.validate_stream(events), ())
        transitions = events[1:]
        self.assertEqual(len({event["event_id"] for event in transitions}), 3)
        self.assertEqual(len({event["operation_id"] for event in transitions}), 1)
        self.assertEqual(
            len({event["correlation"]["control_command_id"] for event in transitions}),
            1,
        )
        self.assertTrue(
            all(event["correlation"]["parent_run_id"] is None for event in events)
        )

    def test_publication_failure_before_commit_keeps_result_references_null(self):
        events = self.stream("root-publication-precommit-failure")
        self.assertEqual(profile.validate_stream(events), ())
        self.assertTrue(
            all(event["correlation"]["parent_run_id"] is None for event in events)
        )
        detail = events[1]["detail"]
        self.assertIsNone(detail["result_id"])
        self.assertIsNone(detail["result_sha256"])
        changed = deepcopy(events)
        changed[1]["detail"]["result_id"] = "result:synthetic-uncommitted"
        reseal(changed)
        self.assertTrue(
            any(
                "publication_reference_pair_mismatch" in error
                for error in profile.validate_stream(changed)
            )
        )
        changed = deepcopy(events)
        changed[1]["detail"]["error_class"] = None
        self.assertTrue(
            any(
                "publication_failure_requires_error_class" in error
                for error in profile.validate_stream(changed)
            )
        )

    def test_hash_vectors_freeze_canonical_utf8_and_domain_separation(self):
        self.assertEqual(profile.HASH_DOMAIN, b"motif.audit.application-cloud/v1\n")
        self.assertNotEqual(profile.HASH_DOMAIN, b"motif.audit.application-cloud/v1\\n")
        for vector in self.vectors["canonical_hash_vectors"]:
            with self.subTest(vector=vector["name"]):
                if "event_file" in vector:
                    event = load_raw_event(FIXTURE_ROOT / vector["event_file"])
                else:
                    event = profile.decode_raw_event(vector["event_json"])
                self.assertEqual(
                    profile.canonical_json(event).decode("utf-8"),
                    vector["canonical_utf8"],
                )
                self.assertEqual(profile.event_hash(event), vector["event_hash"])
        large = next(
            item
            for item in self.vectors["canonical_hash_vectors"]
            if item["name"].startswith("large-integer")
        )
        self.assertIn("9007199254740993", large["canonical_utf8"])
        for stream in self.vectors["streams"]:
            self.assertEqual(
                stream["event_hashes"],
                [profile.event_hash(event) for event in stream["events"]],
            )
            self.assertEqual(profile.validate_stream(stream["events"]), ())

    def test_raw_integer_tokens_reject_negative_zero_negative_fraction_and_exponent(
        self,
    ):
        self.assertEqual(profile.validate_raw_event(RAW_EVENT_PATH.read_bytes()), ())
        for vector in self.vectors["raw_token_cases"]:
            with self.subTest(token=vector["name"]):
                self.assertEqual(
                    profile.validate_raw_event(vector["raw_event_json"]), ("raw_json",)
                )

    def test_replay_identity_and_changed_content_conflict(self):
        for vector in self.vectors["replay_vectors"]:
            with self.subTest(vector=vector["name"]):
                self.assertEqual(
                    profile.replay_decision(vector["stored"], vector["retry"]),
                    vector["expected"],
                )

    def test_unavailable_then_authoritative_observation_preserves_operation_identity(
        self,
    ):
        events = self.stream("unavailable-then-authoritative-observation-is-appended")
        self.assertEqual(profile.validate_stream(events), ())
        unavailable, authoritative = events[1:]
        self.assertEqual(unavailable["outcome"], "unavailable")
        self.assertNotEqual(unavailable["event_id"], authoritative["event_id"])
        self.assertEqual(unavailable["operation_id"], authoritative["operation_id"])
        self.assertEqual(authoritative["supersedes_event_id"], unavailable["event_id"])
        events[2]["operation_id"] = uid(9998)
        reseal(events)
        self.assertIn("superseding_operation_mismatch", profile.validate_stream(events))

    def test_requester_hmac_separates_issuer_and_application(self):
        results = []
        for vector in self.vectors["requester_derivation"]:
            results.append(
                profile.derive_requester_id(
                    bytes.fromhex(vector["key_hex"]),
                    vector["key_version"],
                    vector["application"],
                    vector["issuer"],
                    vector["subject"],
                )
            )
        self.assertEqual(
            results,
            [vector["expected"] for vector in self.vectors["requester_derivation"]],
        )
        self.assertEqual(len(set(results)), len(results))


if __name__ == "__main__":
    unittest.main()
