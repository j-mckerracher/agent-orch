package ingest

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestApplicationCloudReferenceInteroperability(t *testing.T) {
	root, err := filepath.Abs("../..")
	if err != nil {
		t.Fatal(err)
	}
	// The Python reference and unchanged Go encoder independently implement the wire rules.
	const script = `
import copy, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
sys.path.insert(0, str(root / "conformance"))
from application_cloud_v1 import canonical_json, event_hash
event = json.loads((root / "fixtures/application-cloud/v1/events/authentication.accepted.json").read_bytes())
assert event["profile_version"] == "motif.audit.application-cloud/v1"
large = copy.deepcopy(event)
large["sequence"] = 9007199254740993
large["previous_event_hash"] = "0" * 64
rows = []
for name, value in (("registered-event", event), ("large-integer-event", large)):
    rows.append({"name": name, "value": value, "canonical": canonical_json(value).decode("utf-8"), "event_hash": event_hash(value)})
value = {"unicode": "a\u2028b\u2029c\U0001f600", "integer": 9007199254740993, "empty": [], "null": None}
rows.append({"name": "canonical-only-unicode-and-types", "value": value, "canonical": canonical_json(value).decode("utf-8")})
print(json.dumps(rows, ensure_ascii=False))
`
	command := exec.Command("python3", "-c", script, root)
	output, err := command.CombinedOutput()
	if err != nil {
		t.Fatalf("Python reference: %v\n%s", err, output)
	}
	var rows []struct {
		Name      string          `json:"name"`
		Value     json.RawMessage `json:"value"`
		Canonical string          `json:"canonical"`
		EventHash string          `json:"event_hash"`
	}
	if err := json.Unmarshal(output, &rows); err != nil {
		t.Fatal(err)
	}
	if len(rows) != 3 {
		t.Fatalf("expected three independent cases, got %d", len(rows))
	}
	for _, row := range rows {
		t.Run(row.Name, func(t *testing.T) {
			value, err := DecodeV2Object(row.Value)
			if err != nil {
				t.Fatal(err)
			}
			canonical, err := CanonicalJSON(value)
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(canonical, []byte(row.Canonical)) {
				t.Fatalf("canonical bytes differ\nGo: %s\nPython: %s", canonical, row.Canonical)
			}
			if row.EventHash != "" {
				input := append([]byte("motif.audit.application-cloud/v1\n"), canonical...)
				sum := sha256.Sum256(input)
				if hex.EncodeToString(sum[:]) != row.EventHash {
					t.Fatal("domain-separated event hash differs")
				}
			}
		})
	}
}
