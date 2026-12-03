"""Conformance checks for contract artifacts, not a runtime producer or receiver."""

import hashlib
import json
from datetime import datetime
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, FormatChecker

ROOT = Path(__file__).resolve().parents[1]


def load(path):
    return json.loads((ROOT / path).read_text())


def semantic_error(event):
    """Relations JSON Schema cannot express portably; see spec/siem-event-v1.md."""
    kind = event["event_type"]
    data = event["data"]
    if kind == "audit.activity":
        key = event["lineage"]["event_id"]
        if data["actor"]["type"] == "user" and data["actor"]["id"] != data["user"]["id"]:
            return "actor_identity"
    elif kind == "audit.selection":
        key = data["selection_id"]
    else:
        key = data["audit_id"]
        if kind == "audit.recommendation":
            key += "#" + str(int(data["rec_index"]))
    if event["event_id"] != kind + ":" + key:
        return "event_id"
    time_field = {"audit.finding": "audited_at_utc", "audit.selection": "requested_at_utc"}.get(kind)
    if time_field:
        def exact_instant(value):
            whole, _, fraction = value[:-1].partition(".")
            return datetime.fromisoformat(whole + "Z"), fraction.rstrip("0")

        if exact_instant(event["occurred_at_utc"]) != exact_instant(data[time_field]):
            return "occurred_at_utc"
    return None


class ContractTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.event_schema = load("schemas/v1/event.schema.json")
        cls.batch_schema = load("schemas/v1/batch.schema.json")
        for schema in [cls.event_schema, cls.batch_schema]:
            Draft202012Validator.check_schema(schema)
        cls.events = Draft202012Validator(cls.event_schema, format_checker=FormatChecker())
        cls.batches = Draft202012Validator(cls.batch_schema, format_checker=FormatChecker())

    def test_timestamp_formats_are_enabled(self):
        self.assertIn("date-time", FormatChecker.checkers)
        event = load("fixtures/events/valid/activity.json")
        for invalid_time in ["2026-02-30T00:00:00.000Z", "2026-01-03T25:00:00.000Z"]:
            self.assertFalse(self.events.is_valid(dict(event, occurred_at_utc=invalid_time)))

    def test_event_corpus(self):
        covered = set()
        for case in load("fixtures/events/cases.json")["cases"]:
            with self.subTest(file=case["file"]):
                event = load("fixtures/events/" + case["file"])
                error = "schema" if list(self.events.iter_errors(event)) else semantic_error(event)
                self.assertEqual(error, None if case["valid"] else case["reason"])
                if case["valid"]:
                    covered.add(event["event_type"])
        self.assertEqual(covered, {"audit." + k for k in self.event_schema["$defs"]})

    def test_every_projected_object_is_closed(self):
        paths = [(), ("data",), ("lineage",), ("data", "agent"), ("data", "actor"), ("data", "user")]
        for case in load("fixtures/events/cases.json")["cases"]:
            if not case["valid"]:
                continue
            for path in paths:
                event = load("fixtures/events/" + case["file"])
                target = event
                for key in path:
                    target = target.get(key) if isinstance(target, dict) else None
                if isinstance(target, dict):
                    with self.subTest(file=case["file"], path=path):
                        target["unapproved_field"] = "synthetic"
                        self.assertFalse(self.events.is_valid(event))

    def test_batch_vectors_and_framing(self):
        for vector in load("fixtures/batches/vectors.json")["vectors"]:
            with self.subTest(vector=vector["name"]):
                batch = load("fixtures/batches/" + vector["batch"])
                self.batches.validate(batch)
                self.assertLessEqual((ROOT / "fixtures/batches" / vector["batch"]).stat().st_size, 4 << 20)
                for event in batch["events"]:
                    self.events.validate(event)
                    self.assertIsNone(semantic_error(event))
                self.assertEqual(batch["signature"], vector["signature_base64"])
                for field, bad in [("events", []), ("events", [None] * 1001), ("day_utc", "2026-02-30"),
                                   ("created_at_utc", "2026-01-03T00:00:00+00:00"),
                                   ("signature", "not-base64"), ("unknown_key", True)]:
                    changed = dict(batch, **{field: bad})
                    self.assertFalse(self.batches.is_valid(changed), field)
                # Receiver framing intentionally leaves event rejection to per-event validation.
                self.batches.validate(dict(batch, events=[None]))

    def test_legacy_optional_selection_lineage(self):
        event = load("fixtures/events/valid/selection.json")
        self.events.validate(dict(event, lineage=None))
        self.assertFalse(self.events.is_valid(dict(event, lineage={})))

    def test_provenance_copies(self):
        provenance = load("provenance/sources.json")
        sources = {s["url"]: s for s in provenance["sources"]}
        for destination, url in provenance["verbatim_copies"].items():
            with self.subTest(destination=destination):
                self.assertEqual(hashlib.sha256((ROOT / destination).read_bytes()).hexdigest(), sources[url]["sha256"])


if __name__ == "__main__":
    unittest.main()
