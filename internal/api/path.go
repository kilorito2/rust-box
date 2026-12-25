package api

import (
	"errors"
	"fmt"
	"regexp"
	"strings"
	"unicode/utf16"
	"unicode/utf8"
)

// MetaDir is the client's internal folder; it is never synced.
const MetaDir = ".rustbox"

const (
	maxPathBytes    = 4096
	maxSegmentUnits = 255 // NTFS limit, in UTF-16 units
)

// ErrBadPath wraps every path rejection.
var ErrBadPath = errors.New("invalid path")

var (
	clientName = regexp.MustCompile(`^[\p{L}\p{N}](?:[\p{L}\p{N} ._-]{0,38}[\p{L}\p{N}_-])?$`)
	sha256Hex  = regexp.MustCompile(`^[0-9a-f]{64}$`)
	// Windows reserves these names even with an extension.
	reserved = regexp.MustCompile(`(?i)^(con|prn|aux|nul|conin\$|conout\$|com[0-9¹²³]|lpt[0-9¹²³]) *(\..*)?$`)
)

// ValidatePath only accepts relative paths using "/" that can be created on
// Windows without leaving the synced folder. Both ends use it: neither one
// trusts the other.
func ValidatePath(p string) error {
	bad := func(why string) error { return fmt.Errorf("%w %q: %s", ErrBadPath, p, why) }
	if p == "" || len(p) > maxPathBytes {
		return bad("length not allowed")
	}
	if !utf8.ValidString(p) {
		return bad("not UTF-8")
	}
	for i, seg := range strings.Split(p, "/") {
		switch {
		case seg == "" || seg == "." || seg == "..":
			return bad("empty or relative segment")
		case strings.HasSuffix(seg, ".") || strings.HasSuffix(seg, " "):
			return bad("ends with a dot or a space")
		case strings.ContainsFunc(seg, func(r rune) bool { return r < 32 || strings.ContainsRune(`<>:"\|?*`, r) }):
			return bad("character not allowed")
		case len(utf16.Encode([]rune(seg))) > maxSegmentUnits:
			return bad("name too long")
		case reserved.MatchString(seg):
			return bad("name reserved by Windows")
		case i == 0 && strings.EqualFold(seg, MetaDir):
			return bad("internal folder")
		}
	}
	return nil
}

// Key identifies a path ignoring case, like Windows does.
func Key(p string) string { return strings.ToLower(p) }

// ValidClientName limits names to characters that are safe in a file name.
func ValidClientName(s string) bool { return clientName.MatchString(s) }

// ValidSHA256 tells whether s is a SHA-256 in lowercase hexadecimal.
func ValidSHA256(s string) bool { return sha256Hex.MatchString(s) }
