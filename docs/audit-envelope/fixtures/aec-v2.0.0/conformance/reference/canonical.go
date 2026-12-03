package ingest

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
)

// CanonicalJSON encodes a decoded JSON value in the signing form that batch
// signatures cover: object keys sorted at every level, no insignificant
// whitespace, HTML escaping off, and numbers written as the literal text they
// were decoded from (decode with UseNumber). Go's encoder still escapes U+2028
// and U+2029, so other signers must escape them the same way.
func CanonicalJSON(v any) ([]byte, error) {
	var buf bytes.Buffer
	enc := json.NewEncoder(&buf)
	enc.SetEscapeHTML(false)
	if err := enc.Encode(v); err != nil {
		return nil, err
	}
	return bytes.TrimSuffix(buf.Bytes(), []byte{'\n'}), nil
}

// SigningPayload returns the bytes a batch signature covers and the signature
// text the batch carries. The payload is the canonical form of the batch object
// with its "signature" member removed, so any spelling of the same batch
// (whitespace, key order, number text aside) verifies against one signature.
func SigningPayload(body []byte) ([]byte, string, error) {
	doc, err := decodeObject(body)
	if err != nil {
		return nil, "", err
	}
	sig, ok := doc["signature"].(string)
	if !ok {
		return nil, "", errors.New("signature must be a string")
	}
	delete(doc, "signature")
	payload, err := CanonicalJSON(doc)
	if err != nil {
		return nil, "", err
	}
	return payload, sig, nil
}

// decodeObject decodes exactly one JSON object, keeping numbers as their
// literal text so canonicalization never changes a signed number.
func decodeObject(raw []byte) (map[string]any, error) {
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	var doc map[string]any
	if err := dec.Decode(&doc); err != nil {
		return nil, err
	}
	if doc == nil {
		return nil, errors.New("body must be a JSON object")
	}
	var extra json.RawMessage
	if err := dec.Decode(&extra); err != io.EOF {
		return nil, errors.New("body must contain exactly one JSON value")
	}
	return doc, nil
}

func sha256Hex(b []byte) string {
	sum := sha256.Sum256(b)
	return hex.EncodeToString(sum[:])
}
