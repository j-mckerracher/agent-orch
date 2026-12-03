"""Conformance checks for mcao.siem.event/v2 activity events.

fixtures/events/v2 is shared with conformance/reference/siem_event_v2_test.go.
"""

import json
import unittest
from pathlib import Path

from jsonschema import Draft202012Validator, FormatChecker

from conformance.test_contracts import semantic_error
from conformance.test_signed_batch_v2 import batch_semantic_error, local_profile_registry

ROOT = Path(__file__).resolve().parents[1]
V2 = "fixtures/events/v2/"


def load(path):
    return json.loads((ROOT / path).read_text())


def with_data(event, **members):
    return dict(event, data=dict(event["data"], **members))


class SiemEventV2Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        event_schema = load("schemas/v2/event.schema.json")
        batch_schema = load("schemas/batch/v2/batch.schema.json")
        Draft202012Validator.check_schema(event_schema)
        cls.events = Draft202012Validator(event_schema, format_checker=FormatChecker())
        cls.batches = Draft202012Validator(
            batch_schema, registry=local_profile_registry(), format_checker=FormatChecker()
        )
        cls.cases = load(V2 + "cases.json")["cases"]

    def test_vectors_at_event_level(self):
        for case in self.cases:
            with self.subTest(file=case["file"]):
                event = load(V2 + case["file"])
                self.assertEqual(self.events.is_valid(event), case["valid"])
                if case["valid"]:
                    self.assertIsNone(semantic_error(event))

    def test_vectors_at_batch_level(self):
        template = load("fixtures/batches/v2/positive.json")
        for case in self.cases:
            with self.subTest(file=case["file"]):
                batch = dict(template, events=[load(V2 + case["file"])])
                self.assertEqual(self.batches.is_valid(batch), case["valid"])
                if case["valid"]:
                    self.assertIsNone(batch_semantic_error(batch))

    def test_scope_is_required(self):
        event = load(V2 + "valid/session-scope.json")
        data = {key: value for key, value in event["data"].items() if key != "scope"}
        self.assertFalse(self.events.is_valid(dict(event, data=data)))

    def test_task_and_policy_scopes_forbid_a_real_session_identifier(self):
        session_id = load(V2 + "valid/session-scope.json")["data"]["session_id"]
        for path in ["valid/task-approval.json", "valid/policy-changed.json"]:
            with self.subTest(file=path):
                event = with_data(load(V2 + path), session_id=session_id)
                self.assertFalse(self.events.is_valid(event))


if __name__ == "__main__":
    unittest.main()
