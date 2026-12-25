package host

import (
	"context"
	"crypto/sha256"
	"errors"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/netip"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"

	"rust-box/internal/api"
	"rust-box/internal/link"
	"rust-box/internal/lock"
	"rust-box/internal/testutil"
)

var (
	ctx   = context.Background()
	quiet = slog.New(slog.DiscardHandler)
	local = []string{"127.0.0.1"}
)

func start(t *testing.T, dir string) *Host {
	t.Helper()
	h, err := Open(ctx, dir, quiet)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(h.Close)
	if err := h.Listen("127.0.0.1:0"); err != nil {
		t.Fatal(err)
	}
	return h
}

func status(t *testing.T, p link.Paired, hosts []string) (int, error) {
	t.Helper()
	d, err := link.NewDialer(hosts, p.Fingerprint, nil)
	if err != nil {
		t.Fatal(err)
	}
	c := d.Client()
	defer c.CloseIdleConnections()
	req, _ := http.NewRequest("GET", link.BaseURL+api.PathStatus, nil)
	req.Header.Set("Authorization", "Bearer "+p.Token)
	res, err := c.Do(req)
	if err != nil {
		return 0, err
	}
	defer res.Body.Close()
	_, _ = io.Copy(io.Discard, res.Body)
	return res.StatusCode, nil
}

func TestPairAndPin(t *testing.T) {
	dir := testutil.Dir(t)
	h := start(t, dir)
	if _, err := Open(ctx, dir, quiet); !errors.Is(err, lock.ErrHeld) {
		t.Fatalf("two servers on the same data: %v", err)
	}
	code, err := h.Invite(ctx, local)
	if err != nil {
		t.Fatal(err)
	}
	p, err := link.Pair(ctx, code, "Laptop")
	if err != nil {
		t.Fatal(err)
	}
	if p.Name != "Laptop" || p.Fingerprint != h.Fingerprint() {
		t.Fatalf("linking: %+v", p)
	}
	if c, err := status(t, p, p.Hosts); c != 200 || err != nil {
		t.Fatalf("can't get in: %d %v", c, err)
	}
	if _, err := link.Pair(ctx, code, "Another"); err == nil {
		t.Fatal("the code worked twice")
	}

	// Another server at a known address: it doesn't get the key and the next one is tried.
	impostor := start(t, testutil.Dir(t))
	bad := net.JoinHostPort("127.0.0.1", strconv.Itoa(impostor.Port()))
	if _, err := status(t, p, []string{bad}); !errors.Is(err, link.ErrWrongServer) {
		t.Fatalf("accepted an impostor: %v", err)
	}
	if c, err := status(t, p, append([]string{bad}, p.Hosts...)); c != 200 || err != nil {
		t.Fatalf("didn't try the other address: %d %v", c, err)
	}

	// The identity survives a restart.
	h.Close()
	h2 := start(t, dir)
	if h2.Fingerprint() != p.Fingerprint {
		t.Fatal("the identity changed")
	}
	if c, err := status(t, p, []string{net.JoinHostPort("127.0.0.1", strconv.Itoa(h2.Port()))}); c != 200 || err != nil {
		t.Fatalf("after restarting: %d %v", c, err)
	}
}

func TestDiscover(t *testing.T) {
	conn, err := net.ListenUDP("udp4", &net.UDPAddr{IP: net.IPv4(127, 0, 0, 1)})
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	fp := sha256.Sum256([]byte("x"))
	go link.Answer(conn, fp, "4321")
	to := []netip.AddrPort{conn.LocalAddr().(*net.UDPAddr).AddrPort()}
	if got := link.Discover(ctx, fp, to); len(got) != 1 || got[0] != "127.0.0.1:4321" {
		t.Fatalf("didn't find it: %v", got)
	}
	if got := link.Discover(ctx, sha256.Sum256([]byte("y")), to); len(got) != 0 {
		t.Fatalf("answered for someone else: %v", got)
	}
}

// An error while opening has to come back as an error and release the data, not crash the program.
func TestOpenFailureReleasesEverything(t *testing.T) {
	dir := testutil.Dir(t)
	log := slog.New(slog.DiscardHandler)
	canceled, cancel := context.WithCancel(context.Background())
	cancel()
	if h, err := Open(canceled, dir, log); err == nil {
		h.Close()
		t.Fatal("opened with a canceled context")
	}
	h, err := Open(context.Background(), dir, log)
	if err != nil {
		t.Fatalf("something was left locked: %v", err)
	}
	h.Close()

	db := filepath.Join(dir, "rustbox.db")
	for _, f := range []string{db + "-wal", db + "-shm"} {
		_ = os.Remove(f)
	}
	if err := os.WriteFile(db, []byte(strings.Repeat("this is not a database ", 500)), 0o600); err != nil {
		t.Fatal(err)
	}
	if h, err := Open(context.Background(), dir, log); err == nil {
		h.Close()
		t.Fatal("opened a damaged database")
	}
}
