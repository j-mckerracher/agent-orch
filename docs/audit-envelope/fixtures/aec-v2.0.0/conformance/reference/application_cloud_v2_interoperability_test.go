package ingest

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"testing"
)

func TestApplicationCloudV2ReferenceInteroperability(t *testing.T) {
	root, err := filepath.Abs("../..")
	if err != nil {
		t.Fatal(err)
	}
	// The Python reference and unchanged Go encoder independently implement the wire rules.
	const script = `
import copy, json, pathlib, sys
root = pathlib.Path(sys.argv[1])
sys.path.insert(0, str(root / "conformance"))
from application_cloud_v2 import canonical_json, decode_raw_event, event_hash
fixtures = root / "fixtures/application-cloud/v2"
event = json.loads((fixtures / "events/authentication.accepted.json").read_bytes())
assert event["profile_version"] == "motif.audit.application-cloud/v2"
large = copy.deepcopy(event)
large["sequence"] = 9007199254740993
large["previous_event_hash"] = "0" * 64
rows = []
for name, value in (("registered-event", event), ("large-integer-event", large)):
    rows.append({"name": name, "value": value, "canonical": canonical_json(value).decode("utf-8"), "event_hash": event_hash(value)})
value = {"unicode": "a\u2028b\u2029c\U0001f600", "integer": 9007199254740993, "empty": [], "null": None}
rows.append({"name": "canonical-only-unicode-and-types", "value": value, "canonical": canonical_json(value).decode("utf-8")})
vectors = json.loads((fixtures / "vectors.json").read_text())
for vector in vectors["canonical_hash_vectors"]:
    if "event_file" in vector:
        value = decode_raw_event((fixtures / vector["event_file"]).read_bytes())
    else:
        value = decode_raw_event(vector["event_json"])
    rows.append({"name": vector["name"], "value": value, "canonical": canonical_json(value).decode("utf-8"), "event_hash": vector["event_hash"]})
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
	vectorFile, err := os.ReadFile(filepath.Join(root, "fixtures/application-cloud/v2/vectors.json"))
	if err != nil {
		t.Fatal(err)
	}
	var vectors struct {
		CanonicalHashVectors []json.RawMessage `json:"canonical_hash_vectors"`
	}
	if err := json.Unmarshal(vectorFile, &vectors); err != nil {
		t.Fatal(err)
	}
	if want := 3 + len(vectors.CanonicalHashVectors); len(rows) != want {
		t.Fatalf("expected %d independent cases, got %d", want, len(rows))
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
				input := append([]byte("motif.audit.application-cloud/v2\n"), canonical...)
				sum := sha256.Sum256(input)
				if hex.EncodeToString(sum[:]) != row.EventHash {
					t.Fatal("domain-separated event hash differs")
				}
			}
		})
	}
}
