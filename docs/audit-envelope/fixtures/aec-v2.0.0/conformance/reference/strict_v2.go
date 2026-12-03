package ingest

import (
	"bytes"
	"crypto/ed25519"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"regexp"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	v2MaxBodyBytes = 4 << 20
	v2MaxJSONDepth = 64
)

var v2TimestampPattern = regexp.MustCompile(`^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]{1,9})?Z$`)

// DecodeV2Object parses one bounded JSON object without losing number tokens.
// Unlike the legacy decoder, it rejects duplicate decoded keys and invalid
// Unicode scalar sequences before returning the object.
func DecodeV2Object(raw []byte) (map[string]any, error) {
	if len(raw) > v2MaxBodyBytes {
		return nil, fmt.Errorf("v2 body exceeds %d bytes", v2MaxBodyBytes)
	}
	if !utf8.Valid(raw) {
		return nil, errors.New("v2 body is not valid UTF-8")
	}
	if err := rejectV2UnpairedSurrogates(raw); err != nil {
		return nil, err
	}

	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	first, err := dec.Token()
	if err != nil {
		return nil, err
	}
	if first != json.Delim('{') {
		return nil, errors.New("v2 body must be a JSON object")
	}
	value, err := decodeV2Value(dec, first, 1)
	if err != nil {
		return nil, err
	}
	if _, ok := value.(map[string]any); !ok {
		return nil, errors.New("v2 body must be a JSON object")
	}
	if _, err := dec.Token(); err != io.EOF {
		if err != nil {
			return nil, err
		}
		return nil, errors.New("v2 body must contain exactly one JSON object")
	}
	return value.(map[string]any), nil
}

func decodeV2Value(dec *json.Decoder, token any, depth int) (any, error) {
	delim, ok := token.(json.Delim)
	if !ok {
		return token, nil
	}
	if depth > v2MaxJSONDepth {
		return nil, fmt.Errorf("v2 JSON nesting exceeds %d containers", v2MaxJSONDepth)
	}

	switch delim {
	case '{':
		object := make(map[string]any)
		for dec.More() {
			keyToken, err := dec.Token()
			if err != nil {
				return nil, err
			}
			key, ok := keyToken.(string)
			if !ok {
				return nil, errors.New("v2 object member name is not a string")
			}
			if _, exists := object[key]; exists {
				return nil, fmt.Errorf("v2 object contains duplicate member %q", key)
			}
			valueToken, err := dec.Token()
			if err != nil {
				return nil, err
			}
			value, err := decodeV2Value(dec, valueToken, depth+1)
			if err != nil {
				return nil, err
			}
			object[key] = value
		}
		end, err := dec.Token()
		if err != nil {
			return nil, err
		}
		if end != json.Delim('}') {
			return nil, errors.New("v2 object is not closed")
		}
		return object, nil
	case '[':
		array := make([]any, 0)
		for dec.More() {
			valueToken, err := dec.Token()
			if err != nil {
				return nil, err
			}
			value, err := decodeV2Value(dec, valueToken, depth+1)
			if err != nil {
				return nil, err
			}
			array = append(array, value)
		}
		end, err := dec.Token()
		if err != nil {
			return nil, err
		}
		if end != json.Delim(']') {
			return nil, errors.New("v2 array is not closed")
		}
		return array, nil
	default:
		return nil, errors.New("v2 JSON contains an unexpected delimiter")
	}
}

func rejectV2UnpairedSurrogates(raw []byte) error {
	for i := 0; i < len(raw); {
		if raw[i] != '"' {
			i++
			continue
		}
		i++
		for i < len(raw) {
			switch raw[i] {
			case '"':
				i++
				goto nextString
			case '\\':
				if i+1 >= len(raw) {
					return errors.New("v2 JSON contains an incomplete escape")
				}
				if raw[i+1] != 'u' {
					i += 2
					continue
				}
				unit, ok := parseV2HexUnit(raw[i+2:])
				if !ok {
					return errors.New("v2 JSON contains an invalid Unicode escape")
				}
				switch {
				case unit >= 0xd800 && unit <= 0xdbff:
					if i+12 > len(raw) || raw[i+6] != '\\' || raw[i+7] != 'u' {
						return errors.New("v2 JSON contains an unpaired high surrogate")
					}
					low, ok := parseV2HexUnit(raw[i+8:])
					if !ok || low < 0xdc00 || low > 0xdfff {
						return errors.New("v2 JSON contains an unpaired high surrogate")
					}
					i += 12
				case unit >= 0xdc00 && unit <= 0xdfff:
					return errors.New("v2 JSON contains an unpaired low surrogate")
				default:
					i += 6
				}
			default:
				i++
			}
		}
		return errors.New("v2 JSON contains an unterminated string")
	nextString:
	}
	return nil
}

func parseV2HexUnit(raw []byte) (uint16, bool) {
	if len(raw) < 4 {
		return 0, false
	}
	var value uint16
	for _, b := range raw[:4] {
		value <<= 4
		switch {
		case b >= '0' && b <= '9':
			value += uint16(b - '0')
		case b >= 'a' && b <= 'f':
			value += uint16(b-'a') + 10
		case b >= 'A' && b <= 'F':
			value += uint16(b-'A') + 10
		default:
			return 0, false
		}
	}
	return value, true
}

// SigningPayloadV2 returns canonical unsigned frame bytes after strict framing checks.
func SigningPayloadV2(raw []byte) ([]byte, string, error) {
	batch, err := DecodeV2Object(raw)
	if err != nil {
		return nil, "", err
	}
	if err := validateV2BatchFrame(batch); err != nil {
		return nil, "", err
	}
	signature := batch["signature"].(string)
	delete(batch, "signature")
	payload, err := CanonicalJSON(batch)
	if err != nil {
		return nil, "", err
	}
	return payload, signature, nil
}

func validateV2BatchFrame(batch map[string]any) error {
	if len(batch) != 8 {
		return errors.New("v2 batch must contain exactly eight fields")
	}
	for field := range batch {
		switch field {
		case "schema", "batch_id", "signing_principal_id", "day_utc", "created_at_utc", "signing_key_id", "signature", "events":
		default:
			return fmt.Errorf("v2 batch contains unknown field %q", field)
		}
	}
	if batch["schema"] != "motif.audit.signed-batch/v2" {
		return errors.New("v2 batch schema is not supported")
	}
	batchID, ok := batch["batch_id"].(string)
	if !ok || !validV2BatchID(batchID) {
		return errors.New("v2 batch_id is invalid")
	}
	for _, field := range []string{"signing_principal_id", "signing_key_id"} {
		value, ok := batch[field].(string)
		if !ok || !validV2Identifier(value) {
			return fmt.Errorf("v2 %s is invalid", field)
		}
	}
	day, ok := batch["day_utc"].(string)
	if !ok || !validV2Date(day) {
		return errors.New("v2 day_utc is invalid")
	}
	createdAt, ok := batch["created_at_utc"].(string)
	if !ok || !v2TimestampPattern.MatchString(createdAt) {
		return errors.New("v2 created_at_utc must be an RFC 3339 UTC timestamp")
	}
	createdAtTime, err := time.Parse(time.RFC3339Nano, createdAt)
	if err != nil || createdAtTime.Format("2006-01-02") != day {
		return errors.New("v2 created_at_utc must be a valid UTC timestamp matching day_utc")
	}
	signatureText, ok := batch["signature"].(string)
	if !ok {
		return errors.New("v2 signature must be a string")
	}
	signature, err := base64.StdEncoding.DecodeString(signatureText)
	if err != nil || len(signature) != ed25519.SignatureSize || base64.StdEncoding.EncodeToString(signature) != signatureText {
		return errors.New("v2 signature must be canonical padded Ed25519 base64")
	}
	events, ok := batch["events"].([]any)
	if !ok || len(events) == 0 || len(events) > 1000 {
		return errors.New("v2 events must contain 1 to 1,000 items")
	}
	eventIDs := make(map[string]struct{}, len(events))
	for index, value := range events {
		event, ok := value.(map[string]any)
		if !ok {
			return fmt.Errorf("v2 event %d must be an object", index)
		}
		if !supportedV2EventProfile(event) {
			return fmt.Errorf("v2 event %d has an unregistered or ambiguous profile", index)
		}
		if event["schema"] == "mcao.siem.event/v2" && !validV2EventScope(event) {
			return fmt.Errorf("v2 event %d has an invalid scope", index)
		}
		eventID, ok := event["event_id"].(string)
		if !ok || eventID == "" {
			return fmt.Errorf("v2 event %d has no event_id", index)
		}
		if _, exists := eventIDs[eventID]; exists {
			return fmt.Errorf("v2 batch contains duplicate event_id %q", eventID)
		}
		eventIDs[eventID] = struct{}{}
	}
	return nil
}

func supportedV2EventProfile(event map[string]any) bool {
	legacyValue, hasLegacyProfile := event["schema"]
	applicationValue, hasApplicationProfile := event["profile_version"]
	if hasLegacyProfile == hasApplicationProfile {
		return false
	}
	if hasLegacyProfile {
		profile, ok := legacyValue.(string)
		return ok && (profile == "mcao.siem.event/v1" || profile == "mcao.siem.event/v2")
	}
	profile, ok := applicationValue.(string)
	return ok && profile == "motif.audit.application-cloud/v1"
}

// validV2EventScope enforces the presence rules of the scope table in spec/siem-event-v2.md.
// JSON Schema remains normative for member types and patterns.
func validV2EventScope(event map[string]any) bool {
	data, ok := event["data"].(map[string]any)
	if !ok {
		return false
	}
	scope, _ := data["scope"].(string)
	switch scope {
	case "session":
		return validV2NonEmptyString(data["session_id"]) && hasV2Member(data, "task_id") &&
			!hasV2Member(data, "policy_id")
	case "task":
		return validV2NonEmptyString(data["task_id"]) &&
			!hasV2Member(data, "session_id") && !hasV2Member(data, "policy_id")
	case "policy":
		return validV2NonEmptyString(data["policy_id"]) &&
			!hasV2Member(data, "session_id") && !hasV2Member(data, "task_id")
	default:
		return false
	}
}

func hasV2Member(object map[string]any, name string) bool {
	_, ok := object[name]
	return ok
}

func validV2NonEmptyString(value any) bool {
	text, ok := value.(string)
	return ok && text != ""
}

func validV2BatchID(value string) bool {
	if len(value) != 26 {
		return false
	}
	for index := range value {
		if !strings.ContainsRune("0123456789ABCDEFGHJKMNPQRSTVWXYZ", rune(value[index])) {
			return false
		}
	}
	return true
}

func validV2Identifier(value string) bool {
	if len(value) == 0 || len(value) > 256 || !isV2ASCIIAlphaNumeric(value[0]) {
		return false
	}
	for index := 1; index < len(value); index++ {
		b := value[index]
		if !isV2ASCIIAlphaNumeric(b) && !strings.ContainsRune("._:/-", rune(b)) {
			return false
		}
	}
	return true
}

func isV2ASCIIAlphaNumeric(value byte) bool {
	return value >= 'A' && value <= 'Z' || value >= 'a' && value <= 'z' || value >= '0' && value <= '9'
}

func validV2Date(value string) bool {
	date, err := time.Parse("2006-01-02", value)
	return err == nil && date.Format("2006-01-02") == value
}
