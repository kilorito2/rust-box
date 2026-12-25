// Package link connects a device to its server. It doesn't use certificate
// authorities: it recognizes the server by the fingerprint of its public key,
// which travels in the link code.
package link

import (
	"bytes"
	"context"
	"crypto/sha256"
	"crypto/subtle"
	"crypto/tls"
	"crypto/x509"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"sync"
	"time"

	"rust-box/internal/api"
)

// BaseURL is the address used in requests: the name is symbolic, Dialer picks
// the actual connection.
const BaseURL = "https://rustbox.internal"

const (
	dialTimeout   = 4 * time.Second
	discoverEvery = 30 * time.Second
)

// ErrWrongServer means a different server answers at that address.
var ErrWrongServer = errors.New("the address responds, but it isn't your server")

// Fingerprint identifies the public key of a certificate.
func Fingerprint(c *x509.Certificate) [sha256.Size]byte {
	return sha256.Sum256(c.RawSubjectPublicKeyInfo)
}

// Dialer opens encrypted connections to a single server, trying its known
// addresses and, if none responds, looking for it on the local network.
type Dialer struct {
	verify  func([sha256.Size]byte) bool
	changed func(hosts []string) // tells the caller to save a new list of addresses

	mu       sync.Mutex
	hosts    []string // the last one that worked goes first
	searched time.Time

	// discover looks for the server on the network; tests replace it.
	discover func(ctx context.Context, port string) []string
}

// NewDialer remembers an already linked server. fingerprint is hexadecimal.
// changed may be nil.
func NewDialer(hosts []string, fingerprint string, changed func([]string)) (*Dialer, error) {
	want, err := hex.DecodeString(fingerprint)
	if err != nil || len(want) != sha256.Size {
		return nil, errors.New("the server fingerprint is damaged: link this device again")
	}
	if len(hosts) == 0 {
		return nil, errors.New("the server address is missing")
	}
	d := &Dialer{hosts: append([]string{}, hosts...), changed: changed,
		verify: func(got [sha256.Size]byte) bool { return subtle.ConstantTimeCompare(got[:], want) == 1 }}
	d.discover = func(ctx context.Context, port string) []string {
		return Discover(ctx, [sha256.Size]byte(want), broadcastTargets(port))
	}
	return d, nil
}

// Client returns an HTTP client that only talks to that server.
func (d *Dialer) Client() *http.Client {
	return &http.Client{
		Transport: &http.Transport{
			DialTLSContext:        func(ctx context.Context, _, _ string) (net.Conn, error) { return d.dial(ctx) },
			MaxIdleConnsPerHost:   8,
			IdleConnTimeout:       90 * time.Second,
			ExpectContinueTimeout: 10 * time.Second,
			ResponseHeaderTimeout: 5 * time.Minute, // the server only confirms after writing to disk
		},
		// A redirect would send the key somewhere nobody configured.
		CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse },
	}
}

func (d *Dialer) dial(ctx context.Context) (net.Conn, error) {
	d.mu.Lock()
	hosts := append([]string{}, d.hosts...)
	d.mu.Unlock()
	conn, errs := d.try(ctx, hosts)
	if conn != nil {
		return conn, nil
	}
	d.mu.Lock()
	search := time.Since(d.searched) > discoverEvery
	if search {
		d.searched = time.Now()
	}
	d.mu.Unlock()
	if search && d.discover != nil && ctx.Err() == nil {
		_, port, _ := net.SplitHostPort(hosts[0])
		if conn, _ := d.try(ctx, d.discover(ctx, port)); conn != nil {
			return conn, nil
		}
	}
	return nil, errs
}

// try goes through the addresses in order and remembers the one that works.
func (d *Dialer) try(ctx context.Context, hosts []string) (net.Conn, error) {
	var errs error
	for _, h := range hosts {
		if err := ctx.Err(); err != nil {
			return nil, errors.Join(errs, err)
		}
		conn, err := d.one(ctx, h)
		if err != nil {
			errs = errors.Join(errs, fmt.Errorf("%s: %w", h, err))
			continue
		}
		d.promote(h)
		return conn, nil
	}
	return nil, errs
}

func (d *Dialer) one(ctx context.Context, host string) (net.Conn, error) {
	ctx, cancel := context.WithTimeout(ctx, dialTimeout)
	defer cancel()
	raw, err := (&net.Dialer{KeepAlive: 30 * time.Second}).DialContext(ctx, "tcp", host)
	if err != nil {
		return nil, err
	}
	conn := tls.Client(raw, &tls.Config{
		MinVersion: tls.VersionTLS13,
		// The certificate chain isn't validated because it is self-signed: the exact
		// public key is required instead. TLS 1.3 proves the other end holds it.
		InsecureSkipVerify: true, //nolint:gosec // replaced by VerifyConnection
		VerifyConnection: func(cs tls.ConnectionState) error {
			if len(cs.PeerCertificates) == 0 || !d.verify(Fingerprint(cs.PeerCertificates[0])) {
				return ErrWrongServer
			}
			return nil
		},
	})
	if err := conn.HandshakeContext(ctx); err != nil {
		_ = raw.Close()
		return nil, err
	}
	return conn, nil
}

func (d *Dialer) promote(host string) {
	d.mu.Lock()
	if d.hosts[0] == host {
		d.mu.Unlock()
		return
	}
	next := []string{host}
	for _, h := range d.hosts {
		if h != host && len(next) < 8 {
			next = append(next, h)
		}
	}
	d.hosts = next
	d.mu.Unlock()
	if d.changed != nil {
		d.changed(append([]string{}, next...))
	}
}

// Paired is what has to be saved to connect again.
type Paired struct {
	Name        string   `json:"name"`
	Token       string   `json:"token"`
	Hosts       []string `json:"hosts"`
	Fingerprint string   `json:"fingerprint"`
}

// unreachable explains what to check when the other device can't be reached. The
// technical detail goes to the log.
type unreachable struct{ cause error }

func (e unreachable) Error() string {
	if errors.Is(e.cause, ErrWrongServer) {
		return "a different device answered at that address. Create a new code and try again"
	}
	return "couldn't reach the other device. Check that it's on, with Rust Box open and on the same network. " +
		"If all of that is fine, its firewall may be blocking it: open Rust Box there and go to Devices"
}
func (e unreachable) Unwrap() error { return e.cause }

// Pair trades in a link code.
func Pair(ctx context.Context, code, name string) (Paired, error) {
	in, err := api.ParseInvite(code)
	if err != nil {
		return Paired{}, err
	}
	var full [sha256.Size]byte
	d := &Dialer{hosts: in.Hosts, verify: func(got [sha256.Size]byte) bool { full = got; return in.Matches(got) }}
	c := d.Client()
	defer c.CloseIdleConnections()
	ctx, cancel := context.WithTimeout(ctx, 40*time.Second)
	defer cancel()
	body, err := json.Marshal(api.PairRequest{Secret: in.SecretText(), Name: name})
	if err != nil {
		return Paired{}, err
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodPost, BaseURL+api.PathPair, bytes.NewReader(body))
	if err != nil {
		return Paired{}, err
	}
	res, err := c.Do(req)
	if err != nil {
		return Paired{}, unreachable{err}
	}
	defer res.Body.Close()
	data := io.LimitReader(res.Body, 1<<16)
	if res.StatusCode != http.StatusOK {
		var eb api.ErrorBody
		if json.NewDecoder(data).Decode(&eb) != nil || eb.Error.Message == "" {
			return Paired{}, fmt.Errorf("unexpected response from the server (%d)", res.StatusCode)
		}
		return Paired{}, errors.New(eb.Error.Message)
	}
	var pr api.PairResponse
	if err := json.NewDecoder(data).Decode(&pr); err != nil || pr.Token == "" || !api.ValidClientName(pr.Name) {
		return Paired{}, errors.New("unexpected response from the server")
	}
	return Paired{Name: pr.Name, Token: pr.Token, Hosts: d.hosts, Fingerprint: hex.EncodeToString(full[:])}, nil
}
