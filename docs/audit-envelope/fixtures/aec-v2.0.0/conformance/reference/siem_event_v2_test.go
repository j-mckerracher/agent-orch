package ingest

import (
	"encoding/json"
	"testing"
)

// TestSiemEventV2VectorsFramingVerdicts runs every fixtures/events/v2 vector through signed-batch v2
// framing; the Python suite checks the same vectors against the JSON Schema.
func TestSiemEventV2VectorsFramingVerdicts(t *testing.T) {
	var index struct {
		Cases []struct {
			File  string `json:"file"`
			Valid bool   `json:"valid"`
		} `json:"cases"`
	}
	if err := json.Unmarshal(registeredFixture(t, "events/v2/cases.json"), &index); err != nil {
		t.Fatal(err)
	}
	if len(index.Cases) == 0 {
		t.Fatal("v2 event index has no cases")
	}
	for _, tc := range index.Cases {
		t.Run(tc.File, func(t *testing.T) {
			var event map[string]any
			if err := json.Unmarshal(registeredFixture(t, "events/v2/"+tc.File), &event); err != nil {
				t.Fatal(err)
			}
			_, _, err := SigningPayloadV2(marshalV2TestBatch(t, []any{event}))
			if admitted := err == nil; admitted != tc.Valid {
				t.Fatalf("framing admitted = %t, fixture valid = %t: %v", admitted, tc.Valid, err)
			}
		})
	}
}
