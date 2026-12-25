package server

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"io"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"net/url"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/meta"
	"rust-box/internal/storage"
	"rust-box/internal/testutil"
)

// token is the key of device "pc1", different in each test.
var token string

func start(t *testing.T) (*httptest.Server, *Server) {
	t.Helper()
	dir := testutil.Dir(t)
	m, err := meta.Open(context.Background(), filepath.Join(dir, "m.db"))
	if err != nil {
		t.Fatal(err)
	}
	b, err := storage.NewDisk(filepath.Join(dir, "blobs"))
	if err != nil {
		t.Fatal(err)
	}
	s := New(m, b, slog.New(slog.DiscardHandler))
	if _, token, err = m.AddDevice(context.Background(), "pc1"); err != nil {
		t.Fatal(err)
	}
	ts := httptest.NewServer(s.Handler())
	t.Cleanup(func() { ts.Close(); m.Close() })
	return ts, s
}

func sum(s string) string { h := sha256.Sum256([]byte(s)); return hex.EncodeToString(h[:]) }

func do(t *testing.T, ts *httptest.Server, method, route string, q url.Values, body string, hdr map[string]string) (int, string, http.Header) {
	t.Helper()
	req, err := http.NewRequest(method, ts.URL+route+"?"+q.Encode(), strings.NewReader(body))
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("Authorization", "Bearer "+token)
	for k, v := range hdr {
		req.Header.Set(k, v)
	}
	res, err := http.DefaultClient.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	b, _ := io.ReadAll(res.Body)
	return res.StatusCode, string(b), res.Header
}

func q(path string, extra ...string) url.Values {
	v := url.Values{"path": {path}}
	for i := 0; i < len(extra); i += 2 {
		v.Set(extra[i], extra[i+1])
	}
	return v
}

func hash(s string) map[string]string { return map[string]string{api.HeaderSHA256: sum(s)} }

func expect(t *testing.T, what string, code int, body string, wantCode int, contains string) {
	t.Helper()
	if code != wantCode || !strings.Contains(body, contains) {
		t.Fatalf("%s: %d %s; expected %d with %q", what, code, body, wantCode, contains)
	}
}

func TestAuth(t *testing.T) {
	ts, _ := start(t)
	for _, h := range []string{"", "Bearer ", "Bearer other", token, "Basic " + token} {
		for _, route := range []string{api.PathFiles, api.PathChanges, api.PathStatus, api.PathContent, "/api/inexistente"} {
			c, b, _ := do(t, ts, "GET", route, nil, "", map[string]string{"Authorization": h})
			expect(t, route+" with "+h, c, b, 401, api.CodeUnauthorized)
		}
	}
}

func TestFileLifecycle(t *testing.T) {
	ts, _ := start(t)
	p := "docs/año new #1 100%.txt"
	c, b, _ := do(t, ts, "PUT", api.PathContent, q(p), "one", hash("one"))
	expect(t, "create", c, b, 200, `"version":1`)
	c, b, _ = do(t, ts, "PUT", api.PathContent, q(p), "two", hash("two"))
	expect(t, "old version", c, b, 409, api.CodeVersionConflict)
	c, b, _ = do(t, ts, "PUT", api.PathContent, q(p, "baseVersion", "1"), "two", hash("three"))
	expect(t, "wrong hash", c, b, 422, api.CodeHashMismatch)
	c, b, _ = do(t, ts, "PUT", api.PathContent, q(p, "baseVersion", "1"), "two", hash("two"))
	expect(t, "change", c, b, 200, `"version":2`)

	c, b, h := do(t, ts, "GET", api.PathContent, q(p), "", nil)
	expect(t, "download", c, b, 200, "two")
	if h.Get(api.HeaderSHA256) != sum("two") || h.Get(api.HeaderVersion) != "2" {
		t.Fatalf("headers: %v", h)
	}
	c, b, _ = do(t, ts, "DELETE", api.PathContent, q(p, "baseVersion", "1"), "", nil)
	expect(t, "delete old version", c, b, 409, api.CodeVersionConflict)
	c, b, _ = do(t, ts, "DELETE", api.PathContent, q(p, "baseVersion", "2"), "", nil)
	expect(t, "delete", c, b, 200, `"isDeleted":true`)
	c, b, _ = do(t, ts, "GET", api.PathContent, q(p), "", nil)
	expect(t, "download deleted", c, b, 404, api.CodeNotFound)
	c, b, _ = do(t, ts, "GET", api.PathContent, q(p, "version", "2"), "", nil)
	expect(t, "recover from the trash", c, b, 200, "two")

	c, b, _ = do(t, ts, "GET", api.PathStatus, nil, "", nil)
	expect(t, "status", c, b, 200, `"isConnected":true`)
	var st api.Status
	if err := json.Unmarshal([]byte(b), &st); err != nil {
		t.Fatal(err)
	}
	c, b, _ = do(t, ts, "GET", api.PathHistory, url.Values{"days": {"14"}, "offset": {"-180"}}, "", nil)
	expect(t, "history", c, b, 200, `"changed":2,"deleted":1`)
	if len(st.Activity) != 3 || st.FileCount != 0 || len(st.Devices) != 1 {
		t.Fatalf("status: %+v", st)
	}
}

func TestRejectsBadInput(t *testing.T) {
	ts, _ := start(t)
	for _, p := range []string{"../outside.txt", `..\outside.txt`, "/abs", "C:/x", ".rustbox/state.db", ""} {
		for _, m := range []string{"GET", "PUT", "DELETE"} {
			c, b, _ := do(t, ts, m, api.PathContent, q(p), "x", hash("x"))
			expect(t, m+" "+p, c, b, 400, api.CodeInvalid)
		}
	}
	c, b, _ := do(t, ts, "PUT", api.PathContent, q("a"), "x", nil)
	expect(t, "no hash", c, b, 400, api.CodeInvalid)
	c, b, _ = do(t, ts, "GET", api.PathChanges, url.Values{"since": {"-1"}}, "", nil)
	expect(t, "negative since", c, b, 400, api.CodeInvalid)
	c, b, _ = do(t, ts, "GET", api.PathFiles, url.Values{"folder": {"../x"}}, "", nil)
	expect(t, "invalid folder", c, b, 400, api.CodeInvalid)
	for _, v := range []url.Values{nil, {"days": {"0"}, "offset": {"0"}}, {"days": {"9999"}, "offset": {"0"}}, {"days": {"7"}, "offset": {"99999"}}} {
		c, b, _ = do(t, ts, "GET", api.PathHistory, v, "", nil)
		expect(t, "history "+v.Encode(), c, b, 400, api.CodeInvalid)
	}
}

func TestPairing(t *testing.T) {
	ts, s := start(t)
	ctx := context.Background()
	if err := s.meta.AddInvite(ctx, "SECRET", time.Hour); err != nil {
		t.Fatal(err)
	}
	none := map[string]string{"Authorization": ""}
	c, b, _ := do(t, ts, "POST", api.PathPair, nil, `{"secret":"OTHER","name":"pc2"}`, none)
	expect(t, "wrong secret", c, b, 403, api.CodeBadInvite)
	c, b, _ = do(t, ts, "POST", api.PathPair, nil, `{"secret":"SECRET","name":"../x"}`, none)
	expect(t, "invalid name", c, b, 400, api.CodeInvalid)
	c, b, _ = do(t, ts, "POST", api.PathPair, nil, `{"secret":"SECRET","name":"pc2"}`, none)
	expect(t, "link", c, b, 200, `"name":"pc2"`)
	var pr api.PairResponse
	if err := json.Unmarshal([]byte(b), &pr); err != nil {
		t.Fatal(err)
	}
	c, b, _ = do(t, ts, "POST", api.PathPair, nil, `{"secret":"SECRET","name":"pc3"}`, none)
	expect(t, "second use", c, b, 403, api.CodeBadInvite)
	pc2 := map[string]string{"Authorization": "Bearer " + pr.Token}
	c, b, _ = do(t, ts, "GET", api.PathStatus, nil, "", pc2)
	expect(t, "new key", c, b, 200, "pc2")
	devices, err := s.Devices(ctx)
	if err != nil || len(devices) != 2 || !devices[1].Connected {
		t.Fatalf("devices: %+v %v", devices, err)
	}
	if err := s.meta.RemoveDevice(ctx, devices[1].ID); err != nil {
		t.Fatal(err)
	}
	c, b, _ = do(t, ts, "GET", api.PathStatus, nil, "", pc2)
	expect(t, "revoked key", c, b, 401, api.CodeUnauthorized)
}

func TestLinkRestoreAndCollect(t *testing.T) {
	ts, s := start(t)
	ctx := context.Background()
	c, b, _ := do(t, ts, "PUT", api.PathContent, q("a.txt", "link", "1"), "", hash("one"))
	expect(t, "unknown content", c, b, 404, api.CodeContentMissing)
	h := hash("one")
	h[api.HeaderMTime] = "1700000000000"
	c, b, _ = do(t, ts, "PUT", api.PathContent, q("a.txt"), "one", h)
	expect(t, "create", c, b, 200, `"mtimeMs":1700000000000`)
	c, b, _ = do(t, ts, "PUT", api.PathContent, q("folder/b.txt", "link", "1"), "", hash("one"))
	expect(t, "link content", c, b, 200, `"size":3`)
	c, b, _ = do(t, ts, "PUT", api.PathContent, q("empty", "dir", "1"), "", nil)
	expect(t, "folder", c, b, 200, `"isDir":true`)
	c, b, _ = do(t, ts, "GET", api.PathContent, q("empty"), "", nil)
	expect(t, "download a folder", c, b, 404, api.CodeNotFound)
	c, b, _ = do(t, ts, "GET", api.PathFiles, url.Values{"folder": {"folder"}}, "", nil)
	expect(t, "list", c, b, 200, "folder/b.txt")
	c, b, _ = do(t, ts, "GET", api.PathFiles, url.Values{"q": {"B.T"}}, "", nil)
	expect(t, "search", c, b, 200, "folder/b.txt")

	c, b, _ = do(t, ts, "PUT", api.PathContent, q("a.txt", "baseVersion", "1"), "two", hash("two"))
	expect(t, "change", c, b, 200, "")
	c, b, _ = do(t, ts, "POST", api.PathRestore, q("a.txt", "version", "1"), "", nil)
	expect(t, "restore version", c, b, 200, `"version":3`)
	c, b, _ = do(t, ts, "GET", api.PathContent, q("a.txt"), "", nil)
	expect(t, "restored content", c, b, 200, "one")
	c, b, _ = do(t, ts, "GET", api.PathVersions, q("a.txt"), "", nil)
	expect(t, "history", c, b, 200, `"version":2`)
	c, b, _ = do(t, ts, "GET", api.PathVersions, q("nothing"), "", nil)
	expect(t, "missing history", c, b, 404, api.CodeNotFound)

	c, b, _ = do(t, ts, "PUT", api.PathContent, q("c.txt"), "three", hash("three"))
	expect(t, "create c", c, b, 200, "")
	c, b, _ = do(t, ts, "DELETE", api.PathContent, q("c.txt", "baseVersion", "1"), "", nil)
	expect(t, "delete c", c, b, 200, "")
	c, b, _ = do(t, ts, "GET", api.PathTrash, nil, "", nil)
	expect(t, "trash", c, b, 200, "c.txt")
	if _, err := s.meta.EmptyTrash(ctx, ""); err != nil {
		t.Fatal(err)
	}
	// An upload in progress with that content holds back the cleanup.
	release := s.hold(sum("three"))
	if n, err := s.Collect(ctx); n != 0 || err != nil {
		t.Fatalf("cleaned up something in use: %d %v", n, err)
	}
	release()
	if n, err := s.Collect(ctx); n != 5 || err != nil {
		t.Fatalf("freed %d %v", n, err)
	}
	if n, err := s.Collect(ctx); n != 0 || err != nil {
		t.Fatalf("second cleanup: %d %v", n, err)
	}
	c, b, _ = do(t, ts, "POST", api.PathRestore, q("c.txt", "version", "2"), "", nil)
	expect(t, "restore the removed one", c, b, 404, api.CodeNotFound)
	c, b, _ = do(t, ts, "GET", api.PathContent, q("a.txt", "version", "2"), "", nil)
	expect(t, "old versions are still there", c, b, 200, "two")
}
