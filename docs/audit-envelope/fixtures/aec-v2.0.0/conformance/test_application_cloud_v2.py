"""Conformance tests consume frozen, language-neutral profile vectors."""

from copy import deepcopy
import json
from pathlib import Path
import unittest

from jsonschema import Draft202012Validator, FormatChecker

import application_cloud_v2 as profile

ROOT = Path(__file__).resolve().parents[1]
FIXTURE_ROOT = ROOT / "fixtures/application-cloud/v2"
VECTOR_PATH = FIXTURE_ROOT / "vectors.json"
RAW_EVENT_PATH = FIXTURE_ROOT / "events/authentication.accepted.json"
RUN_AUTHENTICATION_PATH = FIXTURE_ROOT / "events/authentication-accepted-run.json"
V1_SCHEMA_PATH = ROOT / "schemas/application-cloud/v1/event.schema.json"
SYNTHETIC_KEY = b"synthetic-test-key"
SYNTHETIC_NAMESPACE = "app:synthetic-one"
SYNTHETIC_ISSUER = "https://issuer-a.invalid"
SYNTHETIC_SUBJECT = "subject-synthetic-1"
USER_REQUESTER = profile.derive_user_requester_id(
    SYNTHETIC_KEY, "v1", SYNTHETIC_NAMESPACE, SYNTHETIC_ISSUER, SYNTHETIC_SUBJECT
)
ATTEMPT_IDENTITY = ("attempt_id", "fence_id", "execution_id")
ATTEMPT_KEYS = frozenset({"task_id", "run_id", "root_run_id", *ATTEMPT_IDENTITY})
PARENT_KEYS = frozenset({"parent_run_id"})
RUN_KEYS = frozenset({"task_id", "run_id", "root_run_id"})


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


def copy_attempt_identity(target, source):
    for key in ATTEMPT_IDENTITY:
        target["correlation"][key] = source["correlation"][key]


class ApplicationCloudV2Tests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.vectors = load(VECTOR_PATH)
        cls.schema = load(ROOT / "schemas/application-cloud/v2/event.schema.json")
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

    def audit_gap(self, stream_id, number):
        event = deepcopy(self.raw_events["audit.gap"])
        event["stream_id"] = stream_id
        event["event_id"] = uid(number)
        return event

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

    def test_authentication_accepted_may_carry_root_run_correlation(self):
        raw = RUN_AUTHENTICATION_PATH.read_bytes()
        self.assertEqual(profile.validate_raw_event(raw), ())
        event = load_raw_event(RUN_AUTHENTICATION_PATH)
        self.validator.validate(event)
        self.assertEqual(profile.validate_event(event), ())

    def test_authentication_rejected_refuses_run_correlation(self):
        event = deepcopy(self.raw_events["authentication.rejected"])
        event["correlation"].update(task_id=uid(1), run_id=uid(2), root_run_id=uid(2))
        self.assertEqual(set(profile.validate_event(event)), {"correlation_unexpected"})

    def test_stopped_descendant_and_duration_caps_are_inclusive(self):
        stopped = deepcopy(self.raw_events["cancellation.completed"])
        stopped["detail"]["stopped_descendants"] = 1_000_000
        self.validator.validate(stopped)
        self.assertEqual(profile.validate_event(stopped), ())
        stopped["detail"]["stopped_descendants"] = 1_000_001
        self.assertEqual(profile.validate_event(stopped), ("schema",))

        duration = deepcopy(self.raw_events["attempt.completed"])
        duration["detail"]["duration_ms"] = 2_592_000_000
        self.validator.validate(duration)
        self.assertEqual(profile.validate_event(duration), ())
        duration["detail"]["duration_ms"] = 2_592_000_001
        self.assertEqual(profile.validate_event(duration), ("schema",))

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
        self.assertEqual(profile.HASH_DOMAIN, b"motif.audit.application-cloud/v2\n")
        self.assertNotEqual(
            profile.HASH_DOMAIN, b"motif.audit.application-cloud/v2\\n"
        )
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

    def test_v2_catalog_keeps_v1_rules_except_authentication_run_correlation(self):
        import application_cloud_v1 as profile_v1

        self.assertLessEqual(set(profile_v1.EVENT_CATALOG), set(profile.EVENT_CATALOG))
        for name, old in profile_v1.EVENT_CATALOG.items():
            with self.subTest(event_type=name):
                new = profile.EVENT_CATALOG[name]
                self.assertEqual(new.category, old.category)
                self.assertEqual(new.outcomes, old.outcomes)
                self.assertEqual(new.required, old.required)
                expected_allowed = (
                    RUN_KEYS if name == "authentication.accepted" else old.allowed
                )
                self.assertEqual(new.allowed, expected_allowed)
                self.assertEqual(new.operation_required, old.operation_required)

    def test_v2_catalog_adds_exactly_four_events(self):
        v1_names = set(
            load(V1_SCHEMA_PATH)["$defs"]["base"]["properties"]["event_type"]["enum"]
        )
        added = {
            "model.started": (
                "execution",
                {"success"},
                ATTEMPT_KEYS,
                ATTEMPT_KEYS | PARENT_KEYS,
            ),
            "attempt.refused": (
                "execution",
                {"refused"},
                ATTEMPT_KEYS,
                ATTEMPT_KEYS | PARENT_KEYS,
            ),
            "attempt.interrupted-nonterminal": (
                "execution",
                {"nonterminal"},
                ATTEMPT_KEYS,
                ATTEMPT_KEYS | PARENT_KEYS,
            ),
            "audit.gap": ("audit", {"lost"}, frozenset(), frozenset()),
        }
        self.assertEqual(set(profile.EVENT_CATALOG) - v1_names, set(added))
        self.assertEqual(v1_names - set(profile.EVENT_CATALOG), set())
        for name, (category, outcomes, required, allowed) in added.items():
            with self.subTest(event_type=name):
                rule = profile.EVENT_CATALOG[name]
                self.assertEqual(rule.category, category)
                self.assertEqual(rule.outcomes, outcomes)
                self.assertEqual(rule.required, required)
                self.assertEqual(rule.allowed, allowed)
                self.assertFalse(rule.operation_required)

    def test_model_started_requires_active_attempt(self):
        event = deepcopy(self.raw_events["model.started"])
        for key in ATTEMPT_IDENTITY:
            event["correlation"][key] = None
        self.assertEqual(
            profile.validate_event(event),
            ("attempt_tuple_required", "correlation_required"),
        )
        self.assertEqual(
            profile.validate_stream(self.stream("model-started-inside-attempt")), ()
        )
        with self.subTest(case="before-attempt"):
            started, model_started, model_completed, completed = self.stream(
                "model-started-inside-attempt"
            )
            events = [model_started, started, model_completed, completed]
            reseal(events)
            self.assertEqual(
                profile.validate_stream(events),
                ("worker_event_outside_active_attempt",),
            )
        with self.subTest(case="after-attempt-closed"):
            started, model_started, model_completed, completed = self.stream(
                "model-started-inside-attempt"
            )
            events = [started, completed, model_started]
            reseal(events)
            self.assertEqual(
                profile.validate_stream(events),
                ("worker_event_outside_active_attempt",),
            )
        with self.subTest(case="other-attempt"):
            events = self.stream("model-started-inside-attempt")
            events[1]["correlation"].update(
                attempt_id=uid(9710), fence_id=uid(9711), execution_id=uid(9712)
            )
            reseal(events)
            self.assertEqual(
                profile.validate_stream(events),
                ("worker_event_outside_active_attempt",),
            )

    def test_model_started_detail_is_closed(self):
        self.assertEqual(profile.validate_event(self.raw_events["model.started"]), ())
        extra = deepcopy(self.raw_events["model.started"])
        extra["detail"]["input_tokens"] = 1
        self.assertEqual(profile.validate_event(extra), ("schema",))
        missing = deepcopy(self.raw_events["model.started"])
        del missing["detail"]["model_id"]
        self.assertEqual(profile.validate_event(missing), ("schema",))

    def test_attempt_refused_closes_attempt(self):
        self.assertEqual(
            profile.validate_stream(self.stream("attempt-refusal-then-new-attempt")),
            (),
        )
        with self.subTest(case="new-attempt-without-refusal"):
            events = self.stream("attempt-refusal-then-new-attempt")
            del events[1]
            reseal(events)
            self.assertEqual(profile.validate_stream(events), ("attempt_overlap",))
        with self.subTest(case="closer-after-new-attempt"):
            events = self.stream("attempt-refusal-then-new-attempt")
            copy_attempt_identity(events[3], events[0])
            reseal(events)
            self.assertEqual(
                profile.validate_stream(events), ("attempt_closure_not_active",)
            )

    def test_attempt_refused_reason_is_closed(self):
        self.assertEqual(profile.validate_event(self.raw_events["attempt.refused"]), ())
        for reason in ("interrupted", "handoff", "waiting_for_helpers"):
            with self.subTest(reason=reason):
                event = deepcopy(self.raw_events["attempt.refused"])
                event["detail"]["reason_code"] = reason
                self.assertEqual(profile.validate_event(event), ("schema",))

    def test_refused_cannot_be_superseded(self):
        superseding = deepcopy(self.raw_events["attempt.refused"])
        superseding["supersedes_event_id"] = uid(9720)
        self.assertEqual(
            profile.validate_event(superseding),
            ("supersedes_not_terminal_observation",),
        )
        events = self.stream("attempt-refusal-then-new-attempt")
        refused, superseder = events[1], events[3]
        copy_attempt_identity(superseder, events[0])
        superseder["operation_id"] = refused["operation_id"]
        superseder["supersedes_event_id"] = refused["event_id"]
        reseal(events)
        self.assertEqual(
            profile.validate_stream(events), ("invalid_superseding_observation",)
        )

    def test_nonterminal_reasons_are_closed(self):
        self.assertEqual(
            profile.validate_event(self.raw_events["attempt.interrupted-nonterminal"]),
            (),
        )
        for reason in ("interrupted", "handoff", "waiting_for_helpers"):
            with self.subTest(reason=reason):
                event = deepcopy(self.raw_events["attempt.interrupted-nonterminal"])
                event["detail"]["reason_code"] = reason
                self.assertEqual(profile.validate_event(event), ())
        for reason in ("resource_limit", "attempt_failed"):
            with self.subTest(reason=reason):
                event = deepcopy(self.raw_events["attempt.interrupted-nonterminal"])
                event["detail"]["reason_code"] = reason
                self.assertEqual(profile.validate_event(event), ("schema",))

    def test_nonterminal_cannot_be_superseded(self):
        superseding = deepcopy(self.raw_events["attempt.interrupted-nonterminal"])
        superseding["supersedes_event_id"] = uid(9721)
        self.assertEqual(
            profile.validate_event(superseding),
            ("supersedes_not_terminal_observation",),
        )
        events = self.stream("nonterminal-then-resume")
        nonterminal, superseder = events[1], events[3]
        copy_attempt_identity(superseder, events[0])
        superseder["operation_id"] = nonterminal["operation_id"]
        superseder["supersedes_event_id"] = nonterminal["event_id"]
        reseal(events)
        self.assertEqual(
            profile.validate_stream(events), ("invalid_superseding_observation",)
        )

    def test_resume_needs_new_attempt_identity(self):
        for stream_name in (
            "attempt-refusal-then-new-attempt",
            "nonterminal-then-resume",
        ):
            for key in ATTEMPT_IDENTITY:
                with self.subTest(stream=stream_name, reused=key):
                    events = self.stream(stream_name)
                    self.assertEqual(profile.validate_stream(events), ())
                    for event in events[2:]:
                        event["correlation"][key] = events[0]["correlation"][key]
                    reseal(events)
                    self.assertEqual(
                        profile.validate_stream(events), ("attempt_identity_reused",)
                    )

    def test_audit_gap_occupies_next_sequence(self):
        events = self.stream("gap-then-cancel")
        self.assertEqual(profile.validate_stream(events), ())
        # The gap holds sequence 1, so the event after it may not claim that slot.
        events[2]["sequence"] = 1
        events[3]["previous_event_hash"] = profile.event_hash(events[2])
        self.assertEqual(profile.validate_stream(events), ("sequence_gap",))

    def test_sequence_hole_still_refused_without_gap(self):
        events = self.stream("attempt-refusal-then-new-attempt")
        self.assertEqual(profile.validate_stream(events), ())
        for index in range(2, len(events)):
            events[index]["sequence"] = index + 1
            events[index]["previous_event_hash"] = profile.event_hash(
                events[index - 1]
            )
        self.assertEqual(set(profile.validate_stream(events)), {"sequence_gap"})

    def test_audit_gap_rejects_requester_correlation_and_operation(self):
        self.assertEqual(profile.validate_event(self.raw_events["audit.gap"]), ())
        with_requester = deepcopy(self.raw_events["audit.gap"])
        with_requester["requester"] = deepcopy(
            self.raw_events["authorization.accepted"]["requester"]
        )
        with_correlation = deepcopy(self.raw_events["audit.gap"])
        with_correlation["correlation"]["run_id"] = uid(9730)
        with_operation = deepcopy(self.raw_events["audit.gap"])
        with_operation["operation_id"] = uid(9731)
        for member, event in (
            ("requester", with_requester),
            ("correlation", with_correlation),
            ("operation_id", with_operation),
        ):
            with self.subTest(member=member):
                self.assertEqual(profile.validate_event(event), ("schema",))

    def test_audit_gap_lost_count_bounds(self):
        for count in (None, 1, 9223372036854775807):
            with self.subTest(lost_event_count=count):
                event = deepcopy(self.raw_events["audit.gap"])
                event["detail"]["lost_event_count"] = count
                self.assertEqual(profile.validate_event(event), ())
        for count in (0, -1, 9223372036854775808):
            with self.subTest(lost_event_count=count):
                event = deepcopy(self.raw_events["audit.gap"])
                event["detail"]["lost_event_count"] = count
                self.assertEqual(profile.validate_event(event), ("schema",))

    def test_audit_gap_error_class_is_closed(self):
        for error_class in ("capacity", "storage"):
            with self.subTest(error_class=error_class):
                event = deepcopy(self.raw_events["audit.gap"])
                event["detail"]["error_class"] = error_class
                self.assertEqual(profile.validate_event(event), ())
        for error_class in ("internal", "transport", None):
            with self.subTest(error_class=error_class):
                event = deepcopy(self.raw_events["audit.gap"])
                event["detail"]["error_class"] = error_class
                self.assertEqual(profile.validate_event(event), ("schema",))

    def test_gap_allows_orphan_closer(self):
        events = self.stream("orphan-closer-after-gap")
        self.assertEqual(profile.validate_stream(events), ())
        without_gap = events[1:]
        reseal(without_gap)
        self.assertEqual(
            profile.validate_stream(without_gap), ("attempt_closure_not_active",)
        )

    def test_gap_keeps_identity_reuse_strict(self):
        events = self.stream("attempt-refusal-then-new-attempt")
        for event in events[2:]:
            copy_attempt_identity(event, events[0])
        events.insert(2, self.audit_gap(events[0]["stream_id"], 9740))
        reseal(events)
        self.assertEqual(profile.validate_stream(events), ("attempt_identity_reused",))

    def test_gap_keeps_hash_chain_strict(self):
        events = self.stream("gap-then-cancel")
        self.assertEqual(profile.validate_stream(events), ())
        events[2]["previous_event_hash"] = "0" * 64
        self.assertEqual(
            set(profile.validate_stream(events)), {"previous_event_hash_mismatch"}
        )

    def test_user_principal_requester_validates(self):
        event = deepcopy(self.raw_events["authorization.accepted"])
        event["requester"] = {"kind": "user-principal", "id": USER_REQUESTER}
        self.assertEqual(profile.validate_event(event), ())
        event["requester"]["kind"] = "user"
        self.assertEqual(profile.validate_event(event), ("schema",))
        rejected = {
            "pseudonymization key must be non-empty bytes": (
                b"",
                "v1",
                SYNTHETIC_NAMESPACE,
                SYNTHETIC_ISSUER,
                SYNTHETIC_SUBJECT,
            ),
            "invalid key version label": (
                SYNTHETIC_KEY,
                "Bad_Version",
                SYNTHETIC_NAMESPACE,
                SYNTHETIC_ISSUER,
                SYNTHETIC_SUBJECT,
            ),
            "identity input is missing": (
                SYNTHETIC_KEY,
                "v1",
                SYNTHETIC_NAMESPACE,
                SYNTHETIC_ISSUER,
                "",
            ),
            "identity input exceeds byte limit": (
                SYNTHETIC_KEY,
                "v1",
                SYNTHETIC_NAMESPACE,
                SYNTHETIC_ISSUER,
                "s" * 1025,
            ),
            "identity input is not valid UTF-8": (
                SYNTHETIC_KEY,
                "v1",
                SYNTHETIC_NAMESPACE,
                SYNTHETIC_ISSUER,
                "\ud800",
            ),
        }
        for message, args in rejected.items():
            with self.subTest(message=message):
                with self.assertRaises(ValueError) as caught:
                    profile.derive_user_requester_id(*args)
                self.assertEqual(str(caught.exception), message)
        for vector in self.vectors["user_requester_derivation"]:
            with self.subTest(subject=vector["subject"], issuer=vector["issuer"]):
                self.assertEqual(
                    profile.derive_user_requester_id(
                        bytes.fromhex(vector["key_hex"]),
                        vector["key_version"],
                        vector["application"],
                        vector["issuer"],
                        vector["subject"],
                    ),
                    vector["expected"],
                )

    def test_user_principal_is_not_an_actor(self):
        event = deepcopy(self.raw_events["authorization.accepted"])
        event["actor"] = {"kind": "user-principal", "id": USER_REQUESTER}
        self.assertEqual(profile.validate_event(event), ("schema",))

    def test_user_and_application_requester_ids_differ(self):
        application = profile.derive_requester_id(
            SYNTHETIC_KEY,
            "v1",
            SYNTHETIC_NAMESPACE,
            SYNTHETIC_ISSUER,
            SYNTHETIC_SUBJECT,
        )
        self.assertNotEqual(application, USER_REQUESTER)
        for vector in self.vectors["user_requester_derivation"]:
            with self.subTest(subject=vector["subject"], issuer=vector["issuer"]):
                self.assertNotEqual(
                    profile.derive_requester_id(
                        bytes.fromhex(vector["key_hex"]),
                        vector["key_version"],
                        vector["application"],
                        vector["issuer"],
                        vector["subject"],
                    ),
                    vector["expected"],
                )


if __name__ == "__main__":
    unittest.main()
