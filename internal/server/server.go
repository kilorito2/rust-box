// Package server exposes the HTTP API used by linked devices.
package server

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net/http"
	"strconv"
	"strings"
	"sync"
	"time"

	"rust-box/internal/api"
	"rust-box/internal/meta"
	"rust-box/internal/storage"
)

const (
	changesPage   = 1000
	listLimit     = 2000
	versionsLimit = 200
	activityLimit = 50
	// connectedFor is longer than the maximum wait between a device's requests.
	connectedFor = 40 * time.Second
)

// Server serves the API on top of a catalog and a content store.
type Server struct {
	meta  *meta.Store
	blobs storage.Blobs
	log   *slog.Logger

	mu       sync.Mutex
	presence map[int64]*presence // per device
	busy     map[string]int      // contents being written or about to be recorded
}

type presence struct {
	last   time.Time
	active int // requests in progress: a long upload also counts as connected
}

// New builds the server.
func New(m *meta.Store, b storage.Blobs, log *slog.Logger) *Server {
	return &Server{meta: m, blobs: b, log: log, presence: map[int64]*presence{}, busy: map[string]int{}}
}

type handler func(w http.ResponseWriter, r *http.Request, d api.Device)

// Handler returns the API routes.
func (s *Server) Handler() http.Handler {
	private := http.NewServeMux()
	for route, h := range map[string]handler{
		"GET " + api.PathContent:    s.download,
		"PUT " + api.PathContent:    s.upload,
		"DELETE " + api.PathContent: s.remove,
		"POST " + api.PathRestore:   s.restore,
		"GET " + api.PathVersions:   s.versions,
		"GET " + api.PathFiles:      s.files,
		"GET " + api.PathTrash:      s.trash,
		"GET " + api.PathChanges:    s.changes,
		"GET " + api.PathStatus:     s.status,
		"GET " + api.PathHistory:    s.history,
	} {
		private.HandleFunc(route, func(w http.ResponseWriter, r *http.Request) {
			h(w, r, r.Context().Value(deviceKey{}).(api.Device))
		})
	}
	mux := http.NewServeMux()
	mux.HandleFunc("POST "+api.PathPair, s.pair)
	mux.Handle("/", s.auth(private))
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		w.Header().Set("Content-Security-Policy", "default-src 'none'; frame-ancestors 'none'")
		w.Header().Set("X-Content-Type-Options", "nosniff")
		w.Header().Set("Cache-Control", "no-store")
		mux.ServeHTTP(w, r)
	})
}

type deviceKey struct{}

func (s *Server) auth(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		token, ok := strings.CutPrefix(r.Header.Get("Authorization"), "Bearer ")
		var d api.Device
		err := meta.ErrNotFound
		if ok {
			d, err = s.meta.Authenticate(r.Context(), token)
		}
		if errors.Is(err, meta.ErrNotFound) {
			w.Header().Set("WWW-Authenticate", "Bearer")
			s.fail(w, http.StatusUnauthorized, api.CodeUnauthorized, "this device isn't linked")
			return
		}
		if err != nil {
			s.failErr(w, r, err)
			return
		}
		defer s.enter(d.ID)()
		next.ServeHTTP(w, r.WithContext(context.WithValue(r.Context(), deviceKey{}, d)))
	})
}

// enter marks the device as present and returns the function that ends the request.
func (s *Server) enter(id int64) func() {
	s.mu.Lock()
	defer s.mu.Unlock()
	p := s.presence[id]
	if p == nil {
		p = &presence{}
		s.presence[id] = p
	}
	p.last = time.Now()
	p.active++
	return func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		p.last = time.Now()
		p.active--
	}
}

// Devices lists the linked devices and tells which ones are connected.
func (s *Server) Devices(ctx context.Context) ([]api.Device, error) {
	list, err := s.meta.Devices(ctx)
	if err != nil {
		return nil, err
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	for i := range list {
		if p := s.presence[list[i].ID]; p != nil {
			list[i].Connected = p.active > 0 || time.Since(p.last) < connectedFor
			list[i].LastSeen = p.last.UTC()
		}
	}
	return list, nil
}

func (s *Server) pair(w http.ResponseWriter, r *http.Request) {
	var req api.PairRequest
	if err := json.NewDecoder(io.LimitReader(r.Body, 4096)).Decode(&req); err != nil || !api.ValidClientName(req.Name) {
		s.fail(w, http.StatusBadRequest, api.CodeInvalid, "invalid device name")
		return
	}
	d, token, err := s.meta.Redeem(r.Context(), req.Secret, req.Name)
	if errors.Is(err, meta.ErrBadInvite) {
		s.log.Warn("link attempt rejected", "name", req.Name, "from", r.RemoteAddr)
	}
	if err != nil {
		s.failErr(w, r, err)
		return
	}
	s.log.Info("device linked", "device", d.Name)
	s.json(w, http.StatusOK, api.PairResponse{Name: d.Name, Token: token})
}

func (s *Server) files(w http.ResponseWriter, r *http.Request, _ api.Device) {
	q := r.URL.Query()
	var out api.FileList
	var err error
	if text := q.Get("q"); text != "" {
		out, err = s.meta.Search(r.Context(), text, listLimit)
	} else {
		if f := q.Get("folder"); f != "" && api.ValidatePath(f) != nil {
			s.fail(w, http.StatusBadRequest, api.CodeInvalid, "invalid folder")
			return
		}
		out, err = s.meta.Children(r.Context(), q.Get("folder"), listLimit)
	}
	s.reply(w, r, out, err)
}

func (s *Server) trash(w http.ResponseWriter, r *http.Request, _ api.Device) {
	out, err := s.meta.Trash(r.Context(), listLimit)
	s.reply(w, r, out, err)
}

func (s *Server) versions(w http.ResponseWriter, r *http.Request, _ api.Device) {
	path, ok := s.path(w, r)
	if !ok {
		return
	}
	list, err := s.meta.Versions(r.Context(), path, versionsLimit)
	if err == nil && len(list) == 0 {
		err = meta.ErrNotFound
	}
	s.reply(w, r, api.FileList{Files: list}, err)
}

func (s *Server) changes(w http.ResponseWriter, r *http.Request, _ api.Device) {
	since, ok := s.number(w, r, "since")
	if !ok {
		return
	}
	out, err := s.meta.Changes(r.Context(), since, changesPage)
	s.reply(w, r, out, err)
}

func (s *Server) status(w http.ResponseWriter, r *http.Request, _ api.Device) {
	st, err := s.meta.Summary(r.Context(), activityLimit)
	if err == nil {
		st.Devices, err = s.Devices(r.Context())
	}
	s.reply(w, r, st, err)
}

func (s *Server) history(w http.ResponseWriter, r *http.Request, _ api.Device) {
	days, err1 := strconv.Atoi(r.URL.Query().Get("days"))
	offset, err2 := strconv.Atoi(r.URL.Query().Get("offset")) // minutes from UTC
	if err1 != nil || err2 != nil || days < 1 || days > 90 || max(offset, -offset) > 24*60 {
		s.fail(w, http.StatusBadRequest, api.CodeInvalid, "invalid period")
		return
	}
	shift := time.Duration(offset) * time.Minute
	today := time.Now().Add(shift).Unix() / (24 * 60 * 60)
	out, err := s.meta.History(r.Context(), today-int64(days)+1, shift)
	s.reply(w, r, out, err)
}

// download serves the current version, or an earlier one with ?version=.
func (s *Server) download(w http.ResponseWriter, r *http.Request, _ api.Device) {
	path, ok := s.path(w, r)
	if !ok {
		return
	}
	version, ok := s.number(w, r, "version")
	if !ok {
		return
	}
	var e api.Entry
	var err error
	if version > 0 {
		e, err = s.meta.GetVersion(r.Context(), path, version)
	} else if e, err = s.meta.Get(r.Context(), path); err == nil && e.Deleted {
		err = meta.ErrNotFound
	}
	if err == nil && e.IsDir {
		err = meta.ErrNotFound
	}
	if err != nil {
		s.failErr(w, r, err)
		return
	}
	rc, err := s.blobs.Open(r.Context(), e.SHA256)
	if err != nil {
		// Metadata without content is a store problem, not a 404.
		s.log.Error("content is missing", "path", e.Path, "sha256", e.SHA256, "err", err)
		s.fail(w, http.StatusInternalServerError, api.CodeInternal, "the server couldn't read the content")
		return
	}
	defer rc.Close()
	h := w.Header()
	h.Set("Content-Type", "application/octet-stream")
	h.Set("Content-Length", strconv.FormatInt(e.Size, 10))
	h.Set(api.HeaderSHA256, e.SHA256)
	h.Set(api.HeaderVersion, strconv.FormatInt(e.Version, 10))
	h.Set(api.HeaderMTime, strconv.FormatInt(e.MTime, 10))
	if _, err := io.Copy(w, rc); err != nil {
		s.log.Debug("download interrupted", "path", e.Path, "err", err)
	}
}

// hold protects a content from the cleanup until it is recorded.
func (s *Server) hold(sha string) (release func()) {
	s.mu.Lock()
	defer s.mu.Unlock()
	s.busy[sha]++
	return func() {
		s.mu.Lock()
		defer s.mu.Unlock()
		if s.busy[sha]--; s.busy[sha] == 0 {
			delete(s.busy, sha)
		}
	}
}

// upload receives a file. With ?dir=1 it creates a folder, and with ?link=1 it
// records a content the server already has, without sending it again.
func (s *Server) upload(w http.ResponseWriter, r *http.Request, d api.Device) {
	path, ok := s.path(w, r)
	if !ok {
		return
	}
	base, ok := s.number(w, r, "baseVersion")
	if !ok {
		return
	}
	put := meta.Write{Path: path, Base: base, Client: d.Name}
	if r.URL.Query().Get("dir") == "1" {
		put.IsDir = true
		e, err := s.meta.Put(r.Context(), put)
		s.reply(w, r, e, err)
		return
	}
	put.SHA256 = r.Header.Get(api.HeaderSHA256)
	if !api.ValidSHA256(put.SHA256) {
		s.fail(w, http.StatusBadRequest, api.CodeInvalid, "the SHA-256 hash of the content is missing")
		return
	}
	put.MTime, _ = strconv.ParseInt(r.Header.Get(api.HeaderMTime), 10, 64) // optional
	defer s.hold(put.SHA256)()
	if r.URL.Query().Get("link") == "1" {
		size, have, err := s.blobs.Has(r.Context(), put.SHA256)
		if err == nil && !have {
			s.fail(w, http.StatusNotFound, api.CodeContentMissing, "the server doesn't have that content")
			return
		}
		if put.Size = size; err != nil {
			s.failErr(w, r, err)
			return
		}
	} else {
		// Checked before reading the body to avoid receiving something large for nothing.
		if err := s.meta.CheckPut(r.Context(), put); err != nil {
			s.failErr(w, r, err)
			return
		}
		size, err := s.blobs.Put(r.Context(), put.SHA256, r.Body)
		if err != nil {
			s.failErr(w, r, err)
			return
		}
		put.Size = size
	}
	e, err := s.meta.Put(r.Context(), put)
	s.reply(w, r, e, err)
}

func (s *Server) remove(w http.ResponseWriter, r *http.Request, d api.Device) {
	path, ok := s.path(w, r)
	if !ok {
		return
	}
	base, ok := s.number(w, r, "baseVersion")
	if !ok {
		return
	}
	e, err := s.meta.Delete(r.Context(), path, base, d.Name)
	s.reply(w, r, e, err)
}

// restore creates a new version with the content of an earlier one.
func (s *Server) restore(w http.ResponseWriter, r *http.Request, d api.Device) {
	path, ok := s.path(w, r)
	if !ok {
		return
	}
	version, ok := s.number(w, r, "version")
	if !ok {
		return
	}
	old, err := s.meta.GetVersion(r.Context(), path, version)
	if err == nil && old.IsDir {
		err = meta.ErrNotFound
	}
	if err != nil {
		s.failErr(w, r, err)
		return
	}
	defer s.hold(old.SHA256)()
	if _, have, err := s.blobs.Has(r.Context(), old.SHA256); err != nil || !have {
		s.failErr(w, r, errors.Join(err, meta.ErrNotFound))
		return
	}
	cur, err := s.meta.Get(r.Context(), path)
	if err != nil {
		s.failErr(w, r, err)
		return
	}
	// New MTime: restoring is a change made today, and programs notice it that way.
	e, err := s.meta.Put(r.Context(), meta.Write{Path: old.Path, Base: cur.Version, SHA256: old.SHA256, Size: old.Size, MTime: time.Now().UnixMilli(), Client: d.Name})
	s.reply(w, r, e, err)
}

// Collect removes the contents no version uses, after emptying the trash or
// expiring the history. It returns how much space it freed.
func (s *Server) Collect(ctx context.Context) (freed int64, err error) {
	for after := ""; ; {
		list, err := s.meta.Garbage(ctx, after, 500)
		if err != nil || len(list) == 0 {
			return freed, err
		}
		for _, sha := range list {
			after = sha
			n, err := s.collect(ctx, sha)
			if err != nil {
				return freed, err
			}
			freed += n
		}
	}
}

func (s *Server) collect(ctx context.Context, sha string) (freed int64, err error) {
	// While the lock is held no upload can start depending on sha between the check
	// and the removal.
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.busy[sha] > 0 {
		return 0, nil // the next cleanup will look at it again
	}
	used, err := s.meta.InUse(ctx, sha)
	if err != nil {
		return 0, err
	}
	if !used {
		if freed, _, err = s.blobs.Has(ctx, sha); err != nil {
			return 0, err
		}
		if err := s.blobs.Delete(ctx, sha); err != nil {
			s.log.Warn("couldn't free a content, will retry in the next cleanup", "sha256", sha, "err", err)
			return 0, nil
		}
	}
	return freed, s.meta.Collected(ctx, sha)
}

func (s *Server) path(w http.ResponseWriter, r *http.Request) (string, bool) {
	p := r.URL.Query().Get("path")
	if err := api.ValidatePath(p); err != nil {
		s.fail(w, http.StatusBadRequest, api.CodeInvalid, err.Error())
		return "", false
	}
	return p, true
}

func (s *Server) number(w http.ResponseWriter, r *http.Request, name string) (int64, bool) {
	v := r.URL.Query().Get(name)
	if v == "" {
		return 0, true
	}
	n, err := strconv.ParseInt(v, 10, 64)
	if err != nil || n < 0 {
		s.fail(w, http.StatusBadRequest, api.CodeInvalid, name+" must be a non-negative integer")
		return 0, false
	}
	return n, true
}

func (s *Server) reply(w http.ResponseWriter, r *http.Request, v any, err error) {
	if err != nil {
		s.failErr(w, r, err)
		return
	}
	s.json(w, http.StatusOK, v)
}

func (s *Server) failErr(w http.ResponseWriter, r *http.Request, err error) {
	switch {
	case errors.Is(err, meta.ErrNotFound):
		s.fail(w, http.StatusNotFound, api.CodeNotFound, "not found")
	case errors.Is(err, meta.ErrVersionConflict):
		s.fail(w, http.StatusConflict, api.CodeVersionConflict, err.Error())
	case errors.Is(err, meta.ErrPathCollision):
		s.fail(w, http.StatusConflict, api.CodePathCollision, err.Error())
	case errors.Is(err, meta.ErrBadInvite):
		s.fail(w, http.StatusForbidden, api.CodeBadInvite, meta.ErrBadInvite.Error())
	case errors.Is(err, storage.ErrHashMismatch):
		s.fail(w, http.StatusUnprocessableEntity, api.CodeHashMismatch, err.Error())
	case errors.Is(err, storage.ErrNoSpace):
		s.log.Error("disk full", "err", err)
		s.fail(w, http.StatusInsufficientStorage, api.CodeNoSpace, storage.ErrNoSpace.Error())
	case errors.Is(err, context.Canceled), errors.Is(err, io.ErrUnexpectedEOF):
		s.fail(w, http.StatusBadRequest, api.CodeInvalid, "request interrupted")
	default:
		s.log.Error("internal error", "method", r.Method, "route", r.URL.Path, "err", err)
		s.fail(w, http.StatusInternalServerError, api.CodeInternal, "internal server error")
	}
}

func (s *Server) fail(w http.ResponseWriter, status int, code, msg string) {
	s.json(w, status, api.ErrorBody{Error: api.ErrorDetail{Code: code, Message: msg}})
}

func (s *Server) json(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json; charset=utf-8")
	w.WriteHeader(status)
	if err := json.NewEncoder(w).Encode(v); err != nil {
		s.log.Debug("couldn't send the response", "err", err)
	}
}
