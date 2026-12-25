package api

import (
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/base32"
	"errors"
	"net"
	"strings"
)

// Invite is what a new device needs to connect: where the server is, how to
// recognize it, and a single-use secret.
type Invite struct {
	Hosts       []string // host:port
	Fingerprint [fpSize]byte
	Secret      [secretSize]byte
}

const (
	invitePrefix = "RUST1"
	fpSize       = 20 // 160 bits of the SHA-256 of the public key
	secretSize   = 10
	maxHosts     = 8
)

// ErrBadInvite means the code is incomplete or was copied wrong.
var ErrBadInvite = errors.New("that code isn't valid: copy all of it, exactly as shown on the other device")

var b32 = base32.StdEncoding.WithPadding(base32.NoPadding)

// NewInvite creates an invitation with a random secret.
func NewInvite(fingerprint [sha256.Size]byte, hosts []string) Invite {
	in := Invite{Hosts: hosts[:min(len(hosts), maxHosts)], Fingerprint: [fpSize]byte(fingerprint[:fpSize])}
	_, _ = rand.Read(in.Secret[:]) // crypto/rand.Read never returns an error
	return in
}

// Matches tells whether the server's public key is the one in the invitation.
func (in Invite) Matches(fingerprint [sha256.Size]byte) bool {
	return subtle.ConstantTimeCompare(in.Fingerprint[:], fingerprint[:fpSize]) == 1
}

// SecretText is the secret as it travels in PairRequest.
func (in Invite) SecretText() string { return b32.EncodeToString(in.Secret[:]) }

// String builds the code that people copy from one device to the other.
func (in Invite) String() string {
	raw := append(append([]byte{}, in.Fingerprint[:]...), in.Secret[:]...)
	raw = append(raw, strings.Join(in.Hosts, ",")...)
	sum := sha256.Sum256(raw)
	return invitePrefix + b32.EncodeToString(append(raw, sum[:3]...))
}

// ParseInvite reads a code. It tolerates spaces, line breaks and lowercase,
// because codes get sent over chat or email.
func ParseInvite(s string) (in Invite, err error) {
	s = strings.ToUpper(strings.Join(strings.Fields(s), ""))
	body, ok := strings.CutPrefix(s, invitePrefix)
	if !ok || len(body) > 2048 {
		return in, ErrBadInvite
	}
	raw, err := b32.DecodeString(body)
	if err != nil || len(raw) < fpSize+secretSize+3 {
		return in, ErrBadInvite
	}
	raw, check := raw[:len(raw)-3], raw[len(raw)-3:]
	if sum := sha256.Sum256(raw); string(sum[:3]) != string(check) {
		return in, ErrBadInvite
	}
	copy(in.Fingerprint[:], raw)
	copy(in.Secret[:], raw[fpSize:])
	in.Hosts = strings.Split(string(raw[fpSize+secretSize:]), ",")
	if len(in.Hosts) > maxHosts {
		return in, ErrBadInvite
	}
	for _, h := range in.Hosts {
		if !ValidHost(h) {
			return in, ErrBadInvite
		}
	}
	return in, nil
}

// ValidHost accepts "name:port" or "ip:port".
func ValidHost(h string) bool {
	host, port, err := net.SplitHostPort(h)
	if err != nil || host == "" || len(h) > 260 || strings.ContainsAny(host, "/,@ \t%?#") {
		return false
	}
	n, err := net.LookupPort("tcp", port)
	return err == nil && n > 0
}
