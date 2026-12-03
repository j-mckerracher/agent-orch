package ingest

import (
	"bytes"
	"crypto/ed25519"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"os"
	"path/filepath"
	"testing"
)

func registeredFixture(t *testing.T, path string) []byte {
	t.Helper()
	b, err := os.ReadFile(filepath.Join("..", "..", "fixtures", path))
	if err != nil {
		t.Fatal(err)
	}
	return b
}

func TestRegisteredLegacyCanonicalGoldenBytes(t *testing.T) {
	var corpus struct {
		Cases []struct{ Name, Input, Canonical string }
	}
	if err := json.Unmarshal(registeredFixture(t, "canonical/cases.json"), &corpus); err != nil {
		t.Fatal(err)
	}
	for _, c := range corpus.Cases {
		t.Run(c.Name, func(t *testing.T) {
			value, err := decodeObject([]byte(c.Input))
			if err != nil {
				t.Fatal(err)
			}
			got, err := CanonicalJSON(value)
			if err != nil || string(got) != c.Canonical {
				t.Fatalf("got %q, want %q; error %v", got, c.Canonical, err)
			}
		})
	}
}

func TestRegisteredLegacySignedBatchVectors(t *testing.T) {
	var corpus struct {
		Vectors []struct {
			Name            string
			Batch           string
			Payload         string
			PayloadSHA256   string `json:"payload_sha256"`
			PublicKeyBase64 string `json:"public_key_base64"`
			SignatureBase64 string `json:"signature_base64"`
		}
	}
	if err := json.Unmarshal(registeredFixture(t, "batches/vectors.json"), &corpus); err != nil {
		t.Fatal(err)
	}
	for _, v := range corpus.Vectors {
		t.Run(v.Name, func(t *testing.T) {
			body := registeredFixture(t, "batches/"+v.Batch)
			payload, sigText, err := SigningPayload(body)
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(payload, registeredFixture(t, "batches/"+v.Payload)) {
				t.Fatal("canonical payload differs from frozen bytes")
			}
			sum := sha256.Sum256(payload)
			if hex.EncodeToString(sum[:]) != v.PayloadSHA256 || sigText != v.SignatureBase64 {
				t.Fatal("payload hash or signature text differs from vector")
			}
			pub, err := base64.StdEncoding.DecodeString(v.PublicKeyBase64)
			if err != nil || len(pub) != ed25519.PublicKeySize {
				t.Fatal("invalid vector public key")
			}
			sig, err := base64.StdEncoding.DecodeString(sigText)
			if err != nil || !ed25519.Verify(pub, payload, sig) {
				t.Fatal("vector signature does not verify")
			}
			changed := bytes.Clone(payload)
			changed[0] ^= 1
			if ed25519.Verify(pub, changed, sig) {
				t.Fatal("mutated signed bytes verified")
			}
			// Transport whitespace and key ordering do not change the signed payload.
			obj, err := decodeObject(body)
			if err != nil {
				t.Fatal(err)
			}
			pretty, err := json.MarshalIndent(obj, "", "    ")
			if err != nil {
				t.Fatal(err)
			}
			again, _, err := SigningPayload(pretty)
			if err != nil || !bytes.Equal(again, payload) {
				t.Fatal("transport formatting changed signed bytes")
			}
		})
	}
}
func TestRegisteredLegacySigningInputBoundary(t *testing.T) {
	for _, input := range []string{`null`, `[]`, `{}`, `{"signature":null}`, `{"signature":""} {}`} {
		if _, _, err := SigningPayload([]byte(input)); err == nil {
			t.Fatalf("accepted invalid signing input %s", input)
		}
	}
	first, _, err := SigningPayload([]byte(`{"signature":"ignored","n":1}`))
	if err != nil {
		t.Fatal(err)
	}
	second, _, err := SigningPayload([]byte(`{"signature":"ignored","n":1.0}`))
	if err != nil || bytes.Equal(first, second) {
		t.Fatal("number spellings must remain distinct signed bytes")
	}
}
