// Package host runs a complete server on a data folder: certificate, catalog,
// store, network and cleanup.
package host

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/sha256"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/hex"
	"encoding/pem"
	"errors"
	"fmt"
	"io/fs"
	"log/slog"
	"math/big"
	"net"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"sync"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/link"
	"rust-box/internal/lock"
	"rust-box/internal/meta"
	"rust-box/internal/server"
	"rust-box/internal/storage"
)

// DefaultPort is the port servers listen on.
const DefaultPort = 47600

// InviteTTL is how long a link code lasts.
const InviteTTL = time.Hour

// Host is an open server. It must be closed with Close.
type Host struct {
	Meta   *meta.Store
	Server *server.Server
	dir    string
	log    *slog.Logger
	cert   tls.Certificate
	fp     [sha256.Size]byte
	unlock func()

	mu   sync.Mutex
	http *http.Server
	udp  *net.UDPConn
	port int
	// cleaning prevents two cleanups at once.
	cleaning sync.Mutex
}

// Open opens the data. It fails with lock.ErrHeld if another server is using it.
func Open(ctx context.Context, dir string, log *slog.Logger) (_ *Host, err error) {
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	unlock, err := lock.Acquire(filepath.Join(dir, "server.lock"))
	if err != nil {
		return nil, err
	}
	h := &Host{dir: dir, log: log, unlock: unlock}
	defer func() {
		if err != nil {
			h.Close()
		}
	}()
	if h.cert, h.fp, err = identity(dir); err != nil {
		return nil, fmt.Errorf("read the server identity: %w", err)
	}
	if h.Meta, err = meta.Open(ctx, filepath.Join(dir, "rustbox.db")); err != nil {
		return nil, fmt.Errorf("open the database: %w", err)
	}
	blobs, err := storage.NewDisk(filepath.Join(dir, "blobs"))
	if err != nil {
		return nil, fmt.Errorf("open the store: %w", err)
	}
	h.Server = server.New(h.Meta, blobs, log)
	return h, nil
}

// identity reads the server's key and certificate, or creates them the first time.
func identity(dir string) (c tls.Certificate, fp [sha256.Size]byte, err error) {
	file := filepath.Join(dir, "identity.pem")
	data, err := os.ReadFile(file)
	if errors.Is(err, fs.ErrNotExist) {
		if data, err = newIdentity(); err != nil {
			return c, fp, err
		}
		// Temporary file and rename: a half-written identity would lock every device out.
		if err = os.WriteFile(file+".tmp", data, 0o600); err == nil {
			err = os.Rename(file+".tmp", file)
		}
	}
	if err != nil {
		return c, fp, err
	}
	if c, err = tls.X509KeyPair(data, data); err != nil {
		return c, fp, err
	}
	leaf, err := x509.ParseCertificate(c.Certificate[0])
	if err != nil {
		return c, fp, err
	}
	return c, link.Fingerprint(leaf), nil
}

func newIdentity() ([]byte, error) {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return nil, err
	}
	serial, err := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 120))
	if err != nil {
		return nil, err
	}
	tpl := &x509.Certificate{SerialNumber: serial, Subject: pkix.Name{CommonName: "rust-box"},
		NotBefore: time.Now().Add(-24 * time.Hour), NotAfter: time.Now().AddDate(50, 0, 0),
		KeyUsage: x509.KeyUsageDigitalSignature, ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth}}
	der, err := x509.CreateCertificate(rand.Reader, tpl, tpl, &key.PublicKey, key)
	if err != nil {
		return nil, err
	}
	pk, err := x509.MarshalPKCS8PrivateKey(key)
	if err != nil {
		return nil, err
	}
	return append(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: der}),
		pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: pk})...), nil
}

// Fingerprint is how devices recognize this server.
func (h *Host) Fingerprint() string { return hex.EncodeToString(h.fp[:]) }

// Listen starts serving on addr. If it was already listening on another address,
// it replaces it. Outside 127.0.0.1 it also answers searches on the local network.
func (h *Host) Listen(addr string) error {
	h.stopListening()
	ln, err := net.Listen("tcp", addr)
	if err != nil {
		return err
	}
	tcp := ln.Addr().(*net.TCPAddr)
	// No ReadTimeout or WriteTimeout: they would cut large transfers.
	srv := &http.Server{Handler: h.Server.Handler(), ReadHeaderTimeout: 10 * time.Second, IdleTimeout: 2 * time.Minute, MaxHeaderBytes: 64 << 10,
		TLSConfig: &tls.Config{Certificates: []tls.Certificate{h.cert}, MinVersion: tls.VersionTLS13},
		ErrorLog:  slog.NewLogLogger(h.log.Handler(), slog.LevelDebug)}
	h.mu.Lock()
	h.http, h.port = srv, tcp.Port
	if !tcp.IP.IsLoopback() {
		if h.udp, err = net.ListenUDP("udp4", &net.UDPAddr{Port: tcp.Port}); err != nil {
			h.udp = nil
			h.log.Warn("devices won't be able to find this server if its address changes", "err", err)
		} else {
			go link.Answer(h.udp, h.fp, strconv.Itoa(tcp.Port))
		}
	}
	h.mu.Unlock()
	go func() {
		if err := srv.ServeTLS(ln, "", ""); !errors.Is(err, http.ErrServerClosed) {
			h.log.Error("the server stopped serving", "err", err)
		}
	}()
	h.log.Info("server ready", "addr", ln.Addr().String())
	return nil
}

func (h *Host) stopListening() {
	h.mu.Lock()
	srv, udp := h.http, h.udp
	h.http, h.udp = nil, nil
	h.mu.Unlock()
	if udp != nil {
		_ = udp.Close()
	}
	if srv != nil {
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		if srv.Shutdown(ctx) != nil {
			_ = srv.Close() // whatever was left half done is retried by the device
		}
	}
}

// Port is the port in use.
func (h *Host) Port() int { h.mu.Lock(); defer h.mu.Unlock(); return h.port }

// Invite generates a link code. extra holds additional addresses, such as a
// public name; they go after the local ones.
func (h *Host) Invite(ctx context.Context, ips []string, extra ...string) (string, error) {
	var hosts []string
	for _, ip := range ips {
		hosts = append(hosts, net.JoinHostPort(ip, strconv.Itoa(h.Port())))
	}
	for _, e := range extra {
		if !api.ValidHost(e) {
			return "", fmt.Errorf("invalid address: %q (it has to be name:port)", e)
		}
		hosts = append(hosts, e)
	}
	if len(hosts) == 0 {
		return "", errors.New("this device isn't connected to any network")
	}
	in := api.NewInvite(h.fp, hosts)
	return in.String(), h.Meta.AddInvite(ctx, in.SecretText(), InviteTTL)
}

// Clean expires history older than keep days (0 = never) and frees the contents
// nobody uses anymore.
func (h *Host) Clean(ctx context.Context, keepDays int) (freed int64, err error) {
	h.cleaning.Lock()
	defer h.cleaning.Unlock()
	if keepDays > 0 {
		if _, err := h.Meta.PurgeOlder(ctx, time.Now().AddDate(0, 0, -keepDays)); err != nil {
			return 0, err
		}
	}
	if freed, err = h.Server.Collect(ctx); freed > 0 {
		h.log.Info("space freed", "bytes", freed)
	}
	return freed, err
}

// Close stops serving and releases the data.
func (h *Host) Close() {
	h.stopListening()
	if h.Meta != nil {
		_ = h.Meta.Close()
	}
	h.unlock()
}
