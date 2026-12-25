package api

import (
	"strings"
	"testing"
)

func TestValidatePath(t *testing.T) {
	ok := []string{"a.txt", "docs/año 2026/final report.pdf", ".env", "..a", "console.txt", "x/.rustbox", strings.Repeat("ñ", 255)}
	bad := []string{"", "/a", "a/", "a//b", "..", "../a", "a/../../b", "./a", `a\b`, `..\a`, "C:/x", "c:x", "a.txt:hidden",
		"nul", "NUL.txt", "a/com1.log", "nul .txt", "a.", "a ", "a/b./c", "x\x00y", "a\nb", ".rustbox/x", ".RUSTBOX/state.db", "a?b",
		strings.Repeat("ñ", 256), "\xff", `\\srv\c`, strings.Repeat("a/", 3000) + "a"}
	for _, p := range ok {
		if err := ValidatePath(p); err != nil {
			t.Errorf("should have accepted %q: %v", p, err)
		}
	}
	for _, p := range bad {
		if ValidatePath(p) == nil {
			t.Errorf("should have rejected %q", p)
		}
	}
}

func TestValidClientName(t *testing.T) {
	for _, s := range []string{"pc1", "a", "Home-PC_2", "José laptop"} {
		if !ValidClientName(s) {
			t.Errorf("should have accepted %q", s)
		}
	}
	for _, s := range []string{"", "../x", "a/b", " a", "a.", "a ", strings.Repeat("a", 41)} {
		if ValidClientName(s) {
			t.Errorf("should have rejected %q", s)
		}
	}
}
