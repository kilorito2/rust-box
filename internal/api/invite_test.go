package api

import (
	"crypto/sha256"
	"reflect"
	"strings"
	"testing"
)

func TestInvite(t *testing.T) {
	fp := sha256.Sum256([]byte("key"))
	in := NewInvite(fp, []string{"192.168.0.10:47600", "[fe80::1]:47600", "home.example.net:443"})
	code := in.String()
	for _, s := range []string{code, "  " + strings.ToLower(code) + "\n", code[:20] + " \r\n" + code[20:]} {
		got, err := ParseInvite(s)
		if err != nil || !reflect.DeepEqual(got, in) {
			t.Fatalf("%q: %+v %v", s, got, err)
		}
	}
	if !in.Matches(fp) || in.Matches(sha256.Sum256([]byte("another"))) {
		t.Fatal("doesn't tell server keys apart")
	}
	typo := []byte(code)
	typo[30] = map[bool]byte{true: 'B', false: 'A'}[typo[30] == 'A']
	for _, s := range []string{"", "RUST1", code[:len(code)-1], "X" + code, string(typo), "RUST1!!!!"} {
		if _, err := ParseInvite(s); err == nil {
			t.Errorf("should have rejected %q", s)
		}
	}
	if NewInvite(fp, nil).Secret == in.Secret {
		t.Fatal("the secret repeats")
	}
}

func TestValidHost(t *testing.T) {
	for h, want := range map[string]bool{"a:1": true, "10.0.0.1:47600": true, "a": false, ":80": false, "a:0": false, "a:99999": false, "u@a:1": false, "a/b:1": false} {
		if ValidHost(h) != want {
			t.Errorf("%q: expected %v", h, want)
		}
	}
}
