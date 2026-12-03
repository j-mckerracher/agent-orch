"""Conformance-only semantics for the application/cloud event v2 profile."""

from dataclasses import dataclass
from datetime import datetime
import hashlib
import hmac
import json
from pathlib import Path
import re
from typing import Any, Iterable

from jsonschema import Draft202012Validator, FormatChecker

PROFILE_VERSION = "motif.audit.application-cloud/v2"
HASH_DOMAIN = (PROFILE_VERSION + "\n").encode("utf-8")
MAX_EVENT_BYTES = 32 * 1024
MAX_RAW_EVENT_BYTES = 64 * 1024
ROOT = Path(__file__).resolve().parents[1]
SCHEMA = json.loads(
    (ROOT / "schemas/application-cloud/v2/event.schema.json").read_text()
)
Draft202012Validator.check_schema(SCHEMA)
_VALIDATOR = Draft202012Validator(SCHEMA, format_checker=FormatChecker())

CORRELATION_KEYS = (
    "task_id",
    "run_id",
    "root_run_id",
    "attempt_id",
    "fence_id",
    "execution_id",
    "parent_run_id",
    "child_run_id",
    "tool_invocation_id",
    "checkpoint_id",
    "control_command_id",
    "publication_id",
)
RUN = frozenset({"task_id", "run_id", "root_run_id"})
PARENT = frozenset({"parent_run_id"})
ATTEMPT = RUN | frozenset({"attempt_id", "fence_id", "execution_id"})
TOOL = ATTEMPT | frozenset({"tool_invocation_id"})
CHECKPOINT = ATTEMPT | frozenset({"checkpoint_id"})
CONTROL = RUN | frozenset({"control_command_id"})
PUBLICATION = RUN | frozenset({"publication_id"})


@dataclass(frozen=True)
class EventRule:
    category: str
    outcomes: frozenset[str]
    required: frozenset[str] = frozenset()
    optional: frozenset[str] = frozenset()
    operation_required: bool = False

    @property
    def allowed(self) -> frozenset[str]:
        return self.required | self.optional


EVENT_CATALOG: dict[str, EventRule] = {}


def _add(
    names: Iterable[str],
    category: str,
    outcomes: Iterable[str],
    required: Iterable[str] = (),
    optional: Iterable[str] = (),
    operation_required: bool = False,
) -> None:
    rule = EventRule(
        category,
        frozenset(outcomes),
        frozenset(required),
        frozenset(optional),
        operation_required,
    )
    for name in names:
        EVENT_CATALOG[name] = rule


_add(("authentication.accepted",), "identity", ("success", "rejected"), optional=RUN)
_add(("authentication.rejected",), "identity", ("success", "rejected"))
_add(("authorization.accepted",), "identity", ("success",), optional=RUN | PARENT)
_add(("authorization.rejected",), "identity", ("rejected",), optional=RUN | PARENT)
_add(("task.admitted",), "admission", ("accepted",), RUN, PARENT, True)
_add(
    ("task.rejected",),
    "admission",
    ("rejected",),
    optional=RUN | PARENT,
    operation_required=True,
)
_add(
    ("run.dispatch.requested",),
    "lifecycle",
    ("accepted",),
    RUN,
    PARENT | {"attempt_id"},
    True,
)
_add(
    ("run.dispatch.completed",),
    "lifecycle",
    ("success", "failure"),
    RUN,
    PARENT | {"attempt_id"},
    True,
)
_add(
    ("run.dispatch.rejected",),
    "lifecycle",
    ("rejected",),
    RUN,
    PARENT | {"attempt_id"},
    True,
)
_add(("attempt.started",), "execution", ("success",), ATTEMPT, PARENT)
_add(
    ("attempt.completed",),
    "execution",
    ("success", "failure", "cancelled", "unavailable"),
    ATTEMPT,
    PARENT,
)
_add(("attempt.refused",), "execution", ("refused",), ATTEMPT, PARENT)
_add(
    ("attempt.interrupted-nonterminal",), "execution", ("nonterminal",), ATTEMPT, PARENT
)
_add(("agent.started",), "execution", ("success",), ATTEMPT, PARENT)
_add(
    ("agent.completed",),
    "execution",
    ("success", "failure", "cancelled", "unavailable"),
    ATTEMPT,
    PARENT,
)
_add(("model.started",), "execution", ("success",), ATTEMPT, PARENT)
_add(
    ("model.completed",),
    "execution",
    ("success", "failure", "cancelled", "unavailable"),
    ATTEMPT,
    PARENT,
)
_add(("tool.started",), "tool", ("success",), TOOL, PARENT)
_add(
    ("tool.completed",),
    "tool",
    ("success", "failure", "cancelled", "unavailable"),
    TOOL,
    PARENT,
)
_add(("tool.rejected",), "tool", ("rejected",), TOOL, PARENT)
_add(("command.started",), "tool", ("success",), TOOL, PARENT)
_add(
    ("command.completed",),
    "tool",
    ("success", "failure", "cancelled", "unavailable"),
    TOOL,
    PARENT,
)
_add(("command.rejected",), "tool", ("rejected",), TOOL, PARENT)
_add(
    ("checkpoint.committed", "checkpoint.restored"),
    "checkpoint",
    ("success",),
    CHECKPOINT,
    PARENT,
)
_add(("checkpoint.rejected",), "checkpoint", ("rejected",), ATTEMPT, PARENT, True)
_add(("continuation.requested",), "continuation", ("accepted",), ATTEMPT, PARENT, True)
_add(
    ("continuation.committed",), "continuation", ("success",), CHECKPOINT, PARENT, True
)
_add(("continuation.rejected",), "continuation", ("rejected",), ATTEMPT, PARENT, True)
_add(("helper.requested",), "delegation", ("accepted",), RUN, PARENT, True)
_add(
    ("helper.admitted",),
    "delegation",
    ("success",),
    RUN | {"child_run_id"},
    PARENT,
    True,
)
_add(("helper.rejected",), "delegation", ("rejected",), RUN, PARENT, True)
_add(
    ("helper.started", "helper.completed"),
    "delegation",
    ("success", "failure", "cancelled", "unavailable"),
    ATTEMPT | PARENT,
)
_add(
    ("helper.result.applied",),
    "delegation",
    ("success",),
    ATTEMPT | {"child_run_id"},
    PARENT,
    True,
)
_add(
    ("helper.result.rejected",),
    "delegation",
    ("rejected",),
    ATTEMPT | {"child_run_id"},
    PARENT,
    True,
)
_add(("control.accepted",), "control", ("accepted",), CONTROL, PARENT, True)
_add(
    ("control.delivered", "control.applied"),
    "control",
    ("success",),
    ATTEMPT | {"control_command_id"},
    PARENT,
    True,
)
_add(("control.withdrawn",), "control", ("success",), CONTROL, PARENT, True)
_add(("control.rejected",), "control", ("rejected",), CONTROL, PARENT, True)
_add(("cancellation.requested",), "control", ("accepted",), CONTROL, PARENT, True)
_add(
    ("cancellation.completed",),
    "control",
    ("cancelled", "unavailable"),
    CONTROL,
    PARENT,
    True,
)
_add(
    ("result.publication.requested",),
    "delivery",
    ("accepted",),
    PUBLICATION,
    PARENT,
    True,
)
_add(
    ("result.publication.completed",),
    "delivery",
    ("success", "failure"),
    PUBLICATION,
    PARENT,
    True,
)
_add(
    ("result.publication.rejected",),
    "delivery",
    ("rejected",),
    PUBLICATION,
    PARENT,
    True,
)
_add(("audit.gap",), "audit", ("lost",))

ATTEMPT_EVENTS = frozenset(
    name for name, rule in EVENT_CATALOG.items() if "attempt_id" in rule.required
)
ATTEMPT_CLOSERS = frozenset(
    {"attempt.completed", "attempt.refused", "attempt.interrupted-nonterminal"}
)
TERMINAL_OBSERVATIONS = frozenset(
    {
        "attempt.completed",
        "agent.completed",
        "model.completed",
        "tool.completed",
        "command.completed",
        "helper.completed",
        "cancellation.completed",
    }
)
_REASON_BY_OUTCOME = {
    "attempt.completed": {
        "success": frozenset({"attempt_completed"}),
        "failure": frozenset({"attempt_failed"}),
        "cancelled": frozenset({"cancelled"}),
        "unavailable": frozenset({"execution_unavailable"}),
    },
    "attempt.refused": {"refused": frozenset({"resource_limit"})},
    "attempt.interrupted-nonterminal": {
        "nonterminal": frozenset({"interrupted", "handoff", "waiting_for_helpers"}),
    },
    "agent.completed": {
        "success": frozenset({"agent_completed"}),
        "failure": frozenset({"agent_failed"}),
        "cancelled": frozenset({"cancelled"}),
        "unavailable": frozenset({"execution_unavailable"}),
    },
    "model.completed": {
        "success": frozenset({"model_completed"}),
        "failure": frozenset({"model_failed"}),
        "cancelled": frozenset({"cancelled"}),
        "unavailable": frozenset({"execution_unavailable"}),
    },
    "tool.completed": {
        "success": frozenset({"tool_completed"}),
        "failure": frozenset({"tool_failed"}),
        "cancelled": frozenset({"cancelled"}),
        "unavailable": frozenset({"execution_unavailable"}),
    },
    "command.completed": {
        "success": frozenset({"command_completed"}),
        "failure": frozenset({"command_failed"}),
        "cancelled": frozenset({"cancelled"}),
        "unavailable": frozenset({"execution_unavailable"}),
    },
    "helper.completed": {
        "success": frozenset({"helper_completed"}),
        "failure": frozenset({"helper_failed"}),
        "cancelled": frozenset({"cancelled"}),
        "unavailable": frozenset({"execution_unavailable"}),
    },
    "result.publication.completed": {
        "success": frozenset({"publication_completed"}),
        "failure": frozenset({"publication_failed"}),
    },
}
_REQUESTER_VERSION = re.compile(r"^[a-z0-9][a-z0-9._-]{0,31}$")
_UNSIGNED_INTEGER_TOKEN = re.compile(r"(?:0|[1-9][0-9]*)\Z")
_MAX_INTEGER = 9223372036854775807


def _parse_unsigned_integer(token: str) -> int:
    if not _UNSIGNED_INTEGER_TOKEN.fullmatch(token):
        raise ValueError("non-canonical unsigned integer")
    return int(token)


def _reject_noninteger_number(token: str) -> Any:
    raise ValueError("non-integer number token")


def _unique_object(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate object member")
        result[key] = value
    return result


def decode_raw_event(raw: str | bytes) -> dict[str, Any]:
    """Decode one bounded event object without losing JSON number spelling."""
    try:
        text = raw.decode("utf-8") if isinstance(raw, bytes) else raw
        if not isinstance(text, str) or len(text.encode("utf-8")) > MAX_RAW_EVENT_BYTES:
            raise ValueError
        event = json.loads(
            text,
            parse_int=_parse_unsigned_integer,
            parse_float=_reject_noninteger_number,
            parse_constant=_reject_noninteger_number,
            object_pairs_hook=_unique_object,
        )
    except (UnicodeError, ValueError, TypeError, RecursionError):
        raise ValueError("invalid raw event JSON") from None
    if not isinstance(event, dict):
        raise ValueError("raw event must be an object")
    return event


def validate_raw_event(raw: str | bytes) -> tuple[str, ...]:
    try:
        event = decode_raw_event(raw)
    except ValueError:
        return ("raw_json",)
    return validate_event(event)


def _requester_input_bytes(value: Any, limit: int) -> bytes:
    if not isinstance(value, str) or not value:
        raise ValueError("identity input is missing")
    try:
        encoded = value.encode("utf-8")
    except UnicodeEncodeError:
        raise ValueError("identity input is not valid UTF-8") from None
    if len(encoded) > limit:
        raise ValueError("identity input exceeds byte limit")
    return encoded


def _check_canonical_numbers(value: Any) -> None:
    if isinstance(value, float):
        raise ValueError("floating-point values are outside this profile")
    if (
        isinstance(value, int)
        and not isinstance(value, bool)
        and not 0 <= value <= _MAX_INTEGER
    ):
        raise ValueError("integer is outside this profile")
    if isinstance(value, dict):
        if any(not isinstance(key, str) for key in value):
            raise ValueError("canonical object keys must be strings")
        for item in value.values():
            _check_canonical_numbers(item)
    elif isinstance(value, (list, tuple)):
        for item in value:
            _check_canonical_numbers(item)


def canonical_json(value: Any) -> bytes:
    """Encode profile JSON with Go-compatible bytes; raw inputs use decode_raw_event."""
    _check_canonical_numbers(value)
    text = json.dumps(
        value,
        ensure_ascii=False,
        allow_nan=False,
        separators=(",", ":"),
        sort_keys=True,
    )
    return (
        text.replace("\u2028", "\\u2028").replace("\u2029", "\\u2029").encode("utf-8")
    )


def event_hash(event: dict[str, Any]) -> str:
    """Hash one complete event; the profile contains no self-hash member."""
    if "event_hash" in event:
        raise ValueError("event_hash is not a profile field")
    return hashlib.sha256(HASH_DOMAIN + canonical_json(event)).hexdigest()


def derive_requester_id(
    key: bytes,
    key_version: str,
    application_namespace: str,
    verified_issuer: str,
    verified_subject: str,
) -> str:
    """Derive a pseudonym from already-verified claims and configured namespace."""
    if not isinstance(key, bytes) or not key:
        raise ValueError("pseudonymization key must be non-empty bytes")
    if not isinstance(key_version, str) or not _REQUESTER_VERSION.fullmatch(
        key_version
    ):
        raise ValueError("invalid key version label")
    _requester_input_bytes(application_namespace, 256)
    _requester_input_bytes(verified_issuer, 1024)
    _requester_input_bytes(verified_subject, 1024)
    identity = {
        "application": application_namespace,
        "issuer": verified_issuer,
        "subject": verified_subject,
    }
    preimage = b"motif.audit.requester/v1\n" + canonical_json(identity)
    digest = hmac.new(key, preimage, hashlib.sha256).hexdigest()
    return f"requester:{key_version}:{digest}"


def derive_user_requester_id(
    key: bytes,
    key_version: str,
    application_namespace: str,
    verified_issuer: str,
    verified_subject: str,
) -> str:
    """Derive a pseudonym for a user principal from already-verified claims."""
    if not isinstance(key, bytes) or not key:
        raise ValueError("pseudonymization key must be non-empty bytes")
    if not isinstance(key_version, str) or not _REQUESTER_VERSION.fullmatch(
        key_version
    ):
        raise ValueError("invalid key version label")
    _requester_input_bytes(application_namespace, 256)
    _requester_input_bytes(verified_issuer, 1024)
    _requester_input_bytes(verified_subject, 1024)
    identity = {
        "application": application_namespace,
        "issuer": verified_issuer,
        "subject": verified_subject,
    }
    preimage = b"motif.audit.user-requester/v2\n" + canonical_json(identity)
    digest = hmac.new(key, preimage, hashlib.sha256).hexdigest()
    return f"requester:{key_version}:{digest}"


def validate_event(event: Any) -> tuple[str, ...]:
    """Validate JSON structure and in-event semantics, not registry authority."""
    if not isinstance(event, dict):
        return ("event_object",)
    if any(_VALIDATOR.iter_errors(event)):
        return ("schema",)
    return tuple(sorted(set(_semantic_event_errors(event))))


def _semantic_event_errors(event: dict[str, Any]) -> list[str]:
    errors: list[str] = []
    event_type = event.get("event_type")
    rule = EVENT_CATALOG.get(event_type)
    if rule is None:
        return ["unknown_event_type"]
    if event.get("category") != rule.category:
        errors.append("category_mismatch")
    if event.get("outcome") not in rule.outcomes:
        errors.append("outcome_not_allowed")
    if rule.operation_required and event.get("operation_id") is None:
        errors.append("operation_id_required")

    correlation = event.get("correlation")
    if not isinstance(correlation, dict):
        return errors + ["correlation_object"]
    for key in CORRELATION_KEYS:
        value = correlation.get(key)
        if value is not None and key not in rule.allowed:
            errors.append("correlation_unexpected")
    for key in rule.required:
        if correlation.get(key) is None:
            errors.append("correlation_required")

    task_id = correlation.get("task_id")
    run_id = correlation.get("run_id")
    root_run_id = correlation.get("root_run_id")
    parent_run_id = correlation.get("parent_run_id")
    if run_id is None:
        if root_run_id is not None or parent_run_id is not None:
            errors.append("run_lineage_without_run")
        if any(
            correlation.get(key) is not None
            for key in ("attempt_id", "fence_id", "execution_id")
        ):
            errors.append("attempt_without_run")
    else:
        if task_id is None or root_run_id is None:
            errors.append("run_requires_task_and_root")
        if run_id == root_run_id and parent_run_id is not None:
            errors.append("root_has_parent")
        if run_id != root_run_id and parent_run_id is None:
            errors.append("child_missing_parent")
    if correlation.get("child_run_id") == run_id and run_id is not None:
        errors.append("child_targets_self")

    attempt_fields = tuple(
        correlation.get(key) for key in ("attempt_id", "fence_id", "execution_id")
    )
    if event_type in {
        "run.dispatch.requested",
        "run.dispatch.completed",
        "run.dispatch.rejected",
    }:
        if attempt_fields[1] is not None or attempt_fields[2] is not None:
            errors.append("dispatch_attempt_not_started")
    elif event_type in ATTEMPT_EVENTS and any(
        value is None for value in attempt_fields
    ):
        errors.append("attempt_tuple_required")
    elif event_type not in ATTEMPT_EVENTS and any(
        value is not None for value in attempt_fields
    ):
        errors.append("attempt_tuple_unexpected")

    requester = event.get("requester")
    actor = event.get("actor")
    if event_type == "authentication.accepted" and requester is None:
        errors.append("accepted_authentication_requires_requester")
    if event_type == "authentication.rejected" and requester is not None:
        errors.append("rejected_authentication_must_not_claim_requester")
    if isinstance(actor, dict) and actor.get("kind") == "agent":
        if run_id is None or actor.get("id") != "agent:" + run_id:
            errors.append("agent_actor_must_match_run")

    if event_type in {
        "control.accepted",
        "control.delivered",
        "control.applied",
        "control.withdrawn",
        "control.rejected",
        "cancellation.requested",
        "cancellation.completed",
    }:
        if event.get("operation_id") != correlation.get("control_command_id"):
            errors.append("control_operation_mismatch")
    if event_type.startswith("result.publication.") and event.get(
        "operation_id"
    ) != correlation.get("publication_id"):
        errors.append("publication_operation_mismatch")

    timestamp = event.get("occurred_at_utc")
    source_day = event.get("source_day")
    if isinstance(timestamp, str) and isinstance(source_day, str):
        try:
            utc_day = (
                datetime.fromisoformat(timestamp[:-1] + "+00:00").date().isoformat()
            )
        except ValueError:
            errors.append("timestamp_invalid")
        else:
            if source_day != utc_day:
                errors.append("source_day_mismatch")

    detail = event.get("detail")
    if isinstance(detail, dict):
        reason = detail.get("reason_code")
        expected = _REASON_BY_OUTCOME.get(event_type, {}).get(event.get("outcome"))
        if expected is not None and reason not in expected:
            errors.append("reason_outcome_mismatch")
        if event.get("outcome") == "success" and detail.get("error_class") is not None:
            errors.append("success_has_error_class")
        if event.get("outcome") == "unavailable":
            if detail.get("duration_ms") is not None:
                errors.append("unavailable_duration_must_be_null")
            if event_type == "model.completed" and any(
                detail.get(key) is not None for key in ("input_tokens", "output_tokens")
            ):
                errors.append("unavailable_usage_must_be_null")
            if (
                event_type in {"tool.completed", "command.completed"}
                and detail.get("exit_class") != "unavailable"
            ):
                errors.append("unavailable_exit_class")
        if event_type in {"tool.completed", "command.completed"}:
            expected_exit = {
                "success": "zero",
                "failure": "nonzero",
                "cancelled": "not_applicable",
                "unavailable": "unavailable",
            }.get(event.get("outcome"))
            if expected_exit is not None and detail.get("exit_class") != expected_exit:
                errors.append("exit_class_outcome_mismatch")
        if event_type == "cancellation.completed":
            if event.get("outcome") == "cancelled" and (
                detail.get("termination_state") != "confirmed"
                or detail.get("stopped_descendants") is None
            ):
                errors.append("cancellation_confirmation_required")
            if event.get("outcome") == "unavailable" and (
                detail.get("termination_state") != "unavailable"
                or detail.get("stopped_descendants") is not None
            ):
                errors.append("unavailable_cancellation_must_not_claim_count")

    if event_type == "result.publication.completed":
        result_id = detail.get("result_id")
        result_hash = detail.get("result_sha256")
        if event.get("outcome") == "success" and (
            result_id is None or result_hash is None
        ):
            errors.append("publication_success_requires_result")
        if event.get("outcome") == "failure":
            if (result_id is None) != (result_hash is None):
                errors.append("publication_reference_pair_mismatch")
            if detail.get("error_class") is None:
                errors.append("publication_failure_requires_error_class")
    try:
        if len(canonical_json(event)) > MAX_EVENT_BYTES:
            errors.append("event_too_large")
    except (TypeError, ValueError, UnicodeError):
        errors.append("event_not_canonicalizable")
    if (
        event.get("supersedes_event_id") is not None
        and event_type not in TERMINAL_OBSERVATIONS
    ):
        errors.append("supersedes_not_terminal_observation")
    return errors


def validate_stream(events: Any) -> tuple[str, ...]:
    """Validate ordered stream, lineage, attempt epochs, and previous hashes."""
    if not isinstance(events, list) or not events:
        return ("stream_empty_or_not_list",)
    errors: list[str] = []
    for index, event in enumerate(events):
        for code in validate_event(event):
            errors.append(f"event_{index}:{code}")
    if errors:
        return tuple(errors)

    stream_id = events[0]["stream_id"]
    if any(event["stream_id"] != stream_id for event in events):
        errors.append("stream_id_mismatch")
    seen_event_ids: set[str] = set()
    previous_hash = None
    parent_for_run: dict[str, str | None] = {}
    root_for_run: dict[str, str] = {}
    task_for_run: dict[str, str] = {}
    stream_root_run_id: str | None = None
    active_attempt: dict[str, tuple[str, str, str]] = {}
    after_gap = False
    seen_attempt_parts: dict[str, tuple[set[str], set[str], set[str]]] = {}
    by_event_id: dict[str, dict[str, Any]] = {}
    superseded: set[str] = set()

    for index, event in enumerate(events):
        event_id = event["event_id"]
        if event_id in seen_event_ids:
            errors.append("duplicate_event_id")
        seen_event_ids.add(event_id)
        if event["sequence"] != index:
            errors.append("sequence_gap")
        if event["previous_event_hash"] != previous_hash:
            errors.append("previous_event_hash_mismatch")
        try:
            previous_hash = event_hash(event)
        except (TypeError, ValueError, UnicodeError):
            errors.append("event_hash_unavailable")
            previous_hash = None

        correlation = event["correlation"]
        run_id = correlation["run_id"]
        root_run_id = correlation["root_run_id"]
        parent_run_id = correlation["parent_run_id"]
        child_run_id = correlation["child_run_id"]
        event_type = event["event_type"]
        if run_id is not None:
            if stream_root_run_id is None:
                stream_root_run_id = root_run_id
            elif stream_root_run_id != root_run_id:
                errors.append("stream_root_mismatch")
            if run_id == root_run_id:
                if parent_run_id is not None:
                    errors.append("root_parent_mismatch")
                parent_for_run.setdefault(run_id, None)
                root_for_run.setdefault(run_id, root_run_id)
            else:
                if run_id not in parent_for_run:
                    if not after_gap:
                        errors.append("child_not_admitted")
                elif parent_for_run[run_id] != parent_run_id:
                    errors.append("child_parent_mismatch")
                if root_for_run.get(run_id, root_run_id) != root_run_id:
                    errors.append("child_root_mismatch")
            if run_id in root_for_run and root_for_run[run_id] != root_run_id:
                errors.append("run_root_changed")
            else:
                root_for_run[run_id] = root_run_id
            task_id = correlation["task_id"]
            if run_id in task_for_run and task_for_run[run_id] != task_id:
                errors.append("run_task_changed")
            else:
                task_for_run[run_id] = task_id
            if parent_run_id is not None and task_for_run.get(parent_run_id) == task_id:
                errors.append("child_task_matches_parent")

        if event_type == "helper.admitted":
            if run_id is None or child_run_id is None or child_run_id in parent_for_run:
                errors.append("invalid_child_admission")
            else:
                parent_for_run[child_run_id] = run_id
                root_for_run[child_run_id] = root_run_id
        elif event_type in {"helper.result.applied", "helper.result.rejected"}:
            if child_run_id is None or parent_for_run.get(child_run_id) != run_id:
                if not after_gap or child_run_id in parent_for_run:
                    errors.append("helper_target_not_direct_child")
        elif child_run_id is not None:
            errors.append("unexpected_child_target")

        if event_type == "attempt.started":
            attempt = (
                correlation["attempt_id"],
                correlation["fence_id"],
                correlation["execution_id"],
            )
            if run_id in active_attempt:
                errors.append("attempt_overlap")
            parts = seen_attempt_parts.setdefault(run_id, (set(), set(), set()))
            if any(value in seen for value, seen in zip(attempt, parts)):
                errors.append("attempt_identity_reused")
            for value, seen in zip(attempt, parts):
                seen.add(value)
            active_attempt[run_id] = attempt
        elif event_type in ATTEMPT_CLOSERS and event.get("supersedes_event_id") is None:
            attempt = (
                correlation["attempt_id"],
                correlation["fence_id"],
                correlation["execution_id"],
            )
            if active_attempt.get(run_id) != attempt:
                if not after_gap:
                    errors.append("attempt_closure_not_active")
            else:
                del active_attempt[run_id]
        elif event_type in ATTEMPT_EVENTS and event_type not in ATTEMPT_CLOSERS:
            attempt = (
                correlation["attempt_id"],
                correlation["fence_id"],
                correlation["execution_id"],
            )
            if active_attempt.get(run_id) != attempt and not after_gap:
                errors.append("worker_event_outside_active_attempt")
        elif event_type == "audit.gap":
            after_gap = True
            active_attempt.clear()

        supersedes_id = event.get("supersedes_event_id")
        if supersedes_id is not None:
            if event_id == supersedes_id:
                errors.append("superseding_event_id_must_differ")
            prior = by_event_id.get(supersedes_id)
            if prior is None:
                if not after_gap:
                    errors.append("superseded_event_not_earlier")
            elif supersedes_id in superseded:
                errors.append("event_superseded_more_than_once")
            else:
                prior_corr = prior["correlation"]
                if (
                    prior["event_type"] != event_type
                    or prior["outcome"] != "unavailable"
                    or event["outcome"] == "unavailable"
                ):
                    errors.append("invalid_superseding_observation")
                if prior_corr != correlation:
                    errors.append("superseding_correlation_mismatch")
                if prior["operation_id"] != event["operation_id"]:
                    errors.append("superseding_operation_mismatch")
                superseded.add(supersedes_id)
        by_event_id[event_id] = event

    return tuple(errors)


def replay_decision(stored: Any, retry: Any) -> str:
    """Classify event-id replay without treating operation_id as append identity."""
    if not isinstance(stored, dict) or not isinstance(retry, dict):
        return "invalid_event"
    if stored.get("event_id") != retry.get("event_id"):
        return "event_id_mismatch"
    try:
        if canonical_json(stored) == canonical_json(retry):
            return "same"
    except (TypeError, ValueError, UnicodeError):
        return "invalid_event"
    return "event_id_conflict"
