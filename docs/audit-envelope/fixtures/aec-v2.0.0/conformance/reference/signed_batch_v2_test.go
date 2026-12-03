package ingest

import (
	"bytes"
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"strings"
	"testing"
)

func TestDecodeV2ObjectPreservesNumberTokens(t *testing.T) {
	value, err := DecodeV2Object([]byte(`{"n":1e+9,"decimal":1.2300,"items":[-0,1E-3]}`))
	if err != nil {
		t.Fatal(err)
	}
	got, err := CanonicalJSON(value)
	if err != nil {
		t.Fatal(err)
	}
	want := []byte(`{"decimal":1.2300,"items":[-0,1E-3],"n":1e+9}`)
	if !bytes.Equal(got, want) {
		t.Fatalf("canonical number tokens changed: got %s, want %s", got, want)
	}
}

func TestDecodeV2ObjectPreservesEmptyArraysAndNull(t *testing.T) {
	value, err := DecodeV2Object([]byte(`{"empty":[],"nested":[{"empty":[]}],"null":null}`))
	if err != nil {
		t.Fatal(err)
	}
	got, err := CanonicalJSON(value)
	if err != nil {
		t.Fatal(err)
	}
	want := []byte(`{"empty":[],"nested":[{"empty":[]}],"null":null}`)
	if !bytes.Equal(got, want) {
		t.Fatalf("empty array or null changed: got %s, want %s", got, want)
	}
	if value["empty"].([]any) == nil {
		t.Fatal("decoded empty array is nil")
	}
}

func TestDecodeV2ObjectRejectsAmbiguousOrMalformedJSON(t *testing.T) {
	for _, input := range []string{
		`{"x":1,"x":2}`,
		`{"outer":{"key":1,"\u006bey":2}` + `}`,
		`{"items":[{"x":1,"\u0078":2}]}`,
		`{"x":"\uD800"}`,
		`{"x":"\uDC00"}`,
		`{"n":01}`,
		`{"n":1.}`,
		`{"n":1e}`,
		`{"n":+1}`,
		`{"n":NaN}`,
		`{"x":1} {}`,
		`[]`,
		`null`,
		`"object"`,
	} {
		if _, err := DecodeV2Object([]byte(input)); err == nil {
			t.Errorf("accepted invalid input %q", input)
		}
	}

	if _, err := DecodeV2Object([]byte{'{', '"', 'x', '"', ':', '"', 0xff, '"', '}'}); err == nil {
		t.Fatal("accepted invalid UTF-8")
	}

	validPair, err := DecodeV2Object([]byte(`{"x":"\uD834\uDD1E"}`))
	if err != nil || validPair["x"] != "𝄞" {
		t.Fatalf("valid surrogate pair failed: %#v, %v", validPair, err)
	}
}

func TestDecodeV2ObjectEnforcesInputAndNestingBounds(t *testing.T) {
	const maxInput = 4 << 20
	atLimit := []byte(`{"x":"` + strings.Repeat("a", maxInput-8) + `"}`)
	if len(atLimit) != maxInput {
		t.Fatalf("test body size is %d, want %d", len(atLimit), maxInput)
	}
	if _, err := DecodeV2Object(atLimit); err != nil {
		t.Fatalf("rejected %d-byte body: %v", maxInput, err)
	}
	tooLarge := []byte(`{"x":"` + strings.Repeat("a", maxInput-7) + `"}`)
	if _, err := DecodeV2Object(tooLarge); err == nil {
		t.Fatal("accepted body larger than 4 MiB")
	}

	atDepth := []byte(`{"x":` + strings.Repeat("[", 63) + strings.Repeat("]", 63) + `}`)
	if _, err := DecodeV2Object(atDepth); err != nil {
		t.Fatalf("rejected maximum supported nesting: %v", err)
	}
	tooDeep := []byte(`{"x":` + strings.Repeat("[", 64) + strings.Repeat("]", 64) + `}`)
	if _, err := DecodeV2Object(tooDeep); err == nil {
		t.Fatal("accepted nesting beyond 64 containers")
	}
}

func TestDecodeV2ObjectReturnsJSONNumbers(t *testing.T) {
	value, err := DecodeV2Object([]byte(`{"n":1.0}`))
	if err != nil {
		t.Fatal(err)
	}
	if number, ok := value["n"].(json.Number); !ok || number.String() != "1.0" {
		t.Fatalf("decoded number %#v, want json.Number(1.0)", value["n"])
	}
}
func TestSigningPayloadV2UsesClosedFrameAndPreservesEventOrder(t *testing.T) {
	events := []any{
		map[string]any{"schema": "mcao.siem.event/v1", "event_id": "audit.activity:first"},
		map[string]any{"profile_version": "motif.audit.application-cloud/v1", "event_id": "019a0000-0000-7000-8000-000000000001"},
	}
	body := marshalV2TestBatch(t, events)
	payload, signature, err := SigningPayloadV2(body)
	if err != nil {
		t.Fatal(err)
	}
	if signature != base64.StdEncoding.EncodeToString(make([]byte, ed25519.SignatureSize)) {
		t.Fatalf("signature %q differs from input", signature)
	}
	want := []byte(`{"batch_id":"01J00000000000000000000000","created_at_utc":"2026-01-03T00:05:00Z","day_utc":"2026-01-03","events":[{"event_id":"audit.activity:first","schema":"mcao.siem.event/v1"},{"event_id":"019a0000-0000-7000-8000-000000000001","profile_version":"motif.audit.application-cloud/v1"}],"schema":"motif.audit.signed-batch/v2","signing_key_id":"synthetic-key-v2-1","signing_principal_id":"service:synthetic-recorder"}`)
	if !bytes.Equal(payload, want) {
		t.Fatalf("payload differs: got %s, want %s", payload, want)
	}
}

func TestSigningPayloadV2RejectsInvalidFrameAndDuplicateEventIDs(t *testing.T) {
	validEvents := []any{map[string]any{"schema": "mcao.siem.event/v1", "event_id": "audit.activity:one"}}
	for _, mutate := range []func(map[string]any){
		func(batch map[string]any) { batch["unexpected"] = true },
		func(batch map[string]any) { batch["schema"] = "motif.audit.signed-batch/v1" },
		func(batch map[string]any) { batch["day_utc"] = "2026-02-30" },
		func(batch map[string]any) { batch["day_utc"] = "2026-01-02" },
		func(batch map[string]any) { batch["created_at_utc"] = "2026-01-03T0:05:00Z" },
		func(batch map[string]any) { batch["created_at_utc"] = "2026-01-03T00:05:00,1Z" },
		func(batch map[string]any) { batch["created_at_utc"] = "2026-01-03T00:05:00.1234567891Z" },
		func(batch map[string]any) {
			batch["events"] = []any{map[string]any{"profile_version": "motif.audit.application-cloud/v1", "schema": nil, "event_id": "019a0000-0000-7000-8000-000000000001"}}
		},
		func(batch map[string]any) {
			batch["events"] = []any{map[string]any{"schema": "mcao.siem.event/v1", "profile_version": nil, "event_id": "audit.activity:one"}}
		},
		func(batch map[string]any) {
			batch["events"] = []any{map[string]any{"profile_version": nil, "event_id": "019a0000-0000-7000-8000-000000000001"}}
		},
		func(batch map[string]any) { batch["signature"] = "not-base64" },
		func(batch map[string]any) { batch["events"] = []any{} },
		func(batch map[string]any) { batch["events"] = []any{nil} },
		func(batch map[string]any) {
			batch["events"] = []any{
				map[string]any{"schema": "mcao.siem.event/v1", "event_id": "audit.activity:one"},
				map[string]any{"schema": "mcao.siem.event/v1", "event_id": "audit.activity:one"},
			}
		},
		func(batch map[string]any) {
			batch["events"] = []any{map[string]any{"schema": "unregistered/v1", "event_id": "event:one"}}
		},
	} {
		batch := v2TestBatchDocument(validEvents)
		mutate(batch)
		if _, _, err := SigningPayloadV2(marshalV2TestDocument(t, batch)); err == nil {
			t.Errorf("accepted invalid v2 frame after mutation %#v", batch)
		}
	}

	many := make([]any, 1001)
	for index := range many {
		many[index] = map[string]any{
			"schema":   "mcao.siem.event/v1",
			"event_id": fmt.Sprintf("audit.activity:%d", index),
		}
	}
	if _, _, err := SigningPayloadV2(marshalV2TestBatch(t, many[:1000])); err != nil {
		t.Fatalf("rejected exactly 1,000 events: %v", err)
	}
	if _, _, err := SigningPayloadV2(marshalV2TestBatch(t, many)); err == nil {
		t.Fatal("accepted more than 1,000 events")
	}
}

func v2TestBatchDocument(events []any) map[string]any {
	return map[string]any{
		"schema":               "motif.audit.signed-batch/v2",
		"batch_id":             "01J00000000000000000000000",
		"signing_principal_id": "service:synthetic-recorder",
		"day_utc":              "2026-01-03",
		"created_at_utc":       "2026-01-03T00:05:00Z",
		"signing_key_id":       "synthetic-key-v2-1",
		"signature":            base64.StdEncoding.EncodeToString(make([]byte, ed25519.SignatureSize)),
		"events":               events,
	}
}

func marshalV2TestBatch(t *testing.T, events []any) []byte {
	t.Helper()
	return marshalV2TestDocument(t, v2TestBatchDocument(events))
}

func marshalV2TestDocument(t *testing.T, batch map[string]any) []byte {
	t.Helper()
	raw, err := json.Marshal(batch)
	if err != nil {
		t.Fatal(err)
	}
	return raw
}
func TestSignedBatchV2SignatureAndCanonicalVectors(t *testing.T) {
	var corpus struct {
		Vectors []struct {
			Name            string `json:"name"`
			Batch           string `json:"batch"`
			Payload         string `json:"payload"`
			PayloadSHA256   string `json:"payload_sha256"`
			PublicKeyBase64 string `json:"public_key_base64"`
			SignatureBase64 string `json:"signature_base64"`
			SignatureValid  bool   `json:"signature_valid"`
			Mutation        *struct {
				EventID string `json:"event_id"`
				Field   string `json:"field"`
				Value   string `json:"value"`
			} `json:"mutation"`
		} `json:"vectors"`
	}
	if err := json.Unmarshal(registeredFixture(t, "batches/v2/vectors.json"), &corpus); err != nil {
		t.Fatal(err)
	}
	validity := make(map[bool]bool)
	for _, vector := range corpus.Vectors {
		t.Run(vector.Name, func(t *testing.T) {
			body := registeredFixture(t, "batches/v2/"+vector.Batch)
			if vector.Mutation != nil {
				batch, err := DecodeV2Object(body)
				if err != nil {
					t.Fatal(err)
				}
				changed := false
				for _, value := range batch["events"].([]any) {
					event := value.(map[string]any)
					if event["event_id"] != vector.Mutation.EventID {
						continue
					}
					event["data"].(map[string]any)[vector.Mutation.Field] = vector.Mutation.Value
					changed = true
					break
				}
				if !changed {
					t.Fatalf("mutation event %q was not found", vector.Mutation.EventID)
				}
				body, err = json.Marshal(batch)
				if err != nil {
					t.Fatal(err)
				}
			}
			payload, signatureText, err := SigningPayloadV2(body)
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(payload, registeredFixture(t, "batches/v2/"+vector.Payload)) {
				t.Fatal("canonical payload differs from frozen v2 bytes")
			}
			sum := sha256.Sum256(payload)
			if hex.EncodeToString(sum[:]) != vector.PayloadSHA256 {
				t.Fatal("canonical payload digest differs from vector")
			}
			if signatureText != vector.SignatureBase64 {
				t.Fatal("signature text differs from vector")
			}
			publicKey, err := base64.StdEncoding.DecodeString(vector.PublicKeyBase64)
			if err != nil || len(publicKey) != ed25519.PublicKeySize {
				t.Fatal("invalid synthetic v2 public key")
			}
			signature, err := base64.StdEncoding.DecodeString(signatureText)
			if err != nil || len(signature) != ed25519.SignatureSize {
				t.Fatal("invalid synthetic v2 signature")
			}
			if got := ed25519.Verify(publicKey, payload, signature); got != vector.SignatureValid {
				t.Fatalf("signature verification got %v, want %v", got, vector.SignatureValid)
			}
			validity[vector.SignatureValid] = true
		})
	}
	if !validity[true] || !validity[false] {
		t.Fatal("vectors must include positive and negative signature cases")
	}
}

func TestSignedBatchV2CanonicalNumberFixture(t *testing.T) {
	var vector struct {
		Input     string `json:"input"`
		Canonical string `json:"canonical"`
	}
	if err := json.Unmarshal(registeredFixture(t, "batches/v2/canonical-numbers.json"), &vector); err != nil {
		t.Fatal(err)
	}
	value, err := DecodeV2Object([]byte(vector.Input))
	if err != nil {
		t.Fatal(err)
	}
	canonical, err := CanonicalJSON(value)
	if err != nil {
		t.Fatal(err)
	}
	if string(canonical) != vector.Canonical {
		t.Fatalf("canonical numeric fixture got %s, want %s", canonical, vector.Canonical)
	}
}

func TestSignedBatchV2ReceiptCanonicalDigestAndOrdering(t *testing.T) {
	receipt := v2FixtureObject(t, "batches/v2/receipt.json")
	receiptHash, ok := receipt["receipt_sha256"].(string)
	if !ok {
		t.Fatal("receipt_sha256 must be a string")
	}
	delete(receipt, "receipt_sha256")
	payload, err := CanonicalJSON(receipt)
	if err != nil {
		t.Fatal(err)
	}
	if !bytes.Equal(payload, registeredFixture(t, "batches/v2/receipt.payload.json")) {
		t.Fatal("receipt canonical bytes differ from fixture")
	}
	sum := sha256.Sum256(payload)
	if hex.EncodeToString(sum[:]) != receiptHash {
		t.Fatal("receipt_sha256 does not cover the canonical receipt fields")
	}
	batchPayload := registeredFixture(t, "batches/v2/positive.payload.json")
	batchSum := sha256.Sum256(batchPayload)
	if receipt["batch_sha256"] != hex.EncodeToString(batchSum[:]) {
		t.Fatal("batch_sha256 does not bind canonical unsigned batch")
	}
	batch := v2FixtureObject(t, "batches/v2/positive.json")
	events := batch["events"].([]any)
	results := receipt["results"].([]any)
	if len(results) != len(events) {
		t.Fatal("receipt result count differs from event count")
	}
	for index, event := range events {
		if results[index].(map[string]any)["event_id"] != event.(map[string]any)["event_id"] {
			t.Fatalf("receipt event order differs at index %d", index)
		}
	}
}

func TestSignedBatchV2ReplayConflictVector(t *testing.T) {
	var vector struct {
		PublicKeyBase64 string `json:"public_key_base64"`
		Original        struct {
			SigningPrincipalID string `json:"signing_principal_id"`
			BatchID            string `json:"batch_id"`
			Payload            string `json:"payload"`
			BatchSHA256        string `json:"batch_sha256"`
			SignatureBase64    string `json:"signature_base64"`
		} `json:"original"`
		SameContentReplay struct {
			BatchSHA256 string `json:"batch_sha256"`
			Result      string `json:"result"`
		} `json:"same_content_replay"`
		ChangedContent struct {
			SigningPrincipalID string `json:"signing_principal_id"`
			BatchID            string `json:"batch_id"`
			Payload            string `json:"payload"`
			BatchSHA256        string `json:"batch_sha256"`
			SignatureBase64    string `json:"signature_base64"`
			Result             string `json:"result"`
			Reason             string `json:"reason"`
		} `json:"changed_content"`
	}
	if err := json.Unmarshal(registeredFixture(t, "batches/v2/replay-conflict.json"), &vector); err != nil {
		t.Fatal(err)
	}
	publicKeyBytes, err := base64.StdEncoding.DecodeString(vector.PublicKeyBase64)
	if err != nil || len(publicKeyBytes) != ed25519.PublicKeySize {
		t.Fatal("invalid replay vector public key")
	}
	publicKey := ed25519.PublicKey(publicKeyBytes)
	if vector.Original.SigningPrincipalID != vector.ChangedContent.SigningPrincipalID ||
		vector.Original.BatchID != vector.ChangedContent.BatchID ||
		vector.Original.BatchSHA256 == vector.ChangedContent.BatchSHA256 {
		t.Fatal("conflict vector does not reuse signer and batch ID with changed content")
	}
	if vector.SameContentReplay.BatchSHA256 != vector.Original.BatchSHA256 ||
		vector.SameContentReplay.Result != "duplicate" ||
		vector.ChangedContent.Result != "rejected" ||
		vector.ChangedContent.Reason != "batch_id_conflict" {
		t.Fatal("replay outcomes differ from the contract")
	}
	positivePayload := registeredFixture(t, "batches/v2/"+vector.Original.Payload)
	changedPayload := registeredFixture(t, "batches/v2/"+vector.ChangedContent.Payload)
	for _, item := range []struct {
		payload []byte
		digest  string
		sigText string
	}{
		{positivePayload, vector.Original.BatchSHA256, vector.Original.SignatureBase64},
		{changedPayload, vector.ChangedContent.BatchSHA256, vector.ChangedContent.SignatureBase64},
	} {
		sum := sha256.Sum256(item.payload)
		if hex.EncodeToString(sum[:]) != item.digest {
			t.Fatal("replay content digest differs from fixture")
		}
		signature, err := base64.StdEncoding.DecodeString(item.sigText)
		if err != nil || !ed25519.Verify(publicKey, item.payload, signature) {
			t.Fatal("replay content signature does not verify under the same signer key")
		}
	}
}

func v2FixtureObject(t *testing.T, path string) map[string]any {
	t.Helper()
	value, err := DecodeV2Object(registeredFixture(t, path))
	if err != nil {
		t.Fatal(err)
	}
	return value
}
