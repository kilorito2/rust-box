package syncer

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptrace"
	"net/url"
	"strconv"
	"sync/atomic"
	"time"

	"rust-box/internal/api"
)

const (
	stallTimeout = 60 * time.Second // no progress in a transfer
	jsonTimeout  = 30 * time.Second
	pingTimeout  = 10 * time.Second // no reply yet to the periodic check
	maxJSON      = 64 << 20
	expectAbove  = 256 << 10
)

// apiError is an error response from the server.
type apiError struct {
	Status int
	api.ErrorDetail
}

func (e *apiError) Error() string {
	return fmt.Sprintf("server: %s (%d %s)", e.Message, e.Status, e.Code)
}

func hasCode(err error, codes ...string) bool {
	var ae *apiError
	if errors.As(err, &ae) {
		for _, c := range codes {
			if ae.Code == c {
				return true
			}
		}
	}
	return false
}

// unavailable tells "the server is gone" from a problem with one file.
func unavailable(err error) bool {
	var ue *url.Error
	return errors.As(err, &ue)
}

type remote struct {
	base, token string
	http        *http.Client
}

func (r *remote) do(ctx context.Context, method, route string, q url.Values, body io.Reader, prep func(*http.Request)) (*http.Response, error) {
	req, err := http.NewRequestWithContext(ctx, method, r.base+route+"?"+q.Encode(), body)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Authorization", "Bearer "+r.token)
	if prep != nil {
		prep(req)
	}
	res, err := r.http.Do(req)
	if err != nil {
		return nil, err
	}
	if res.StatusCode == http.StatusOK {
		return res, nil
	}
	defer res.Body.Close()
	var eb api.ErrorBody
	if json.NewDecoder(io.LimitReader(res.Body, 1<<20)).Decode(&eb) != nil || eb.Error.Code == "" {
		eb.Error = api.ErrorDetail{Code: "UNEXPECTED", Message: "unexpected response"}
	}
	return nil, &apiError{Status: res.StatusCode, ErrorDetail: eb.Error}
}

func decode(res *http.Response, v any) error {
	defer res.Body.Close()
	return json.NewDecoder(io.LimitReader(res.Body, maxJSON)).Decode(v)
}

func (r *remote) changes(ctx context.Context, since int64) (out api.Changes, err error) {
	ctx, cancel := context.WithTimeout(ctx, jsonTimeout)
	defer cancel()
	// An unplugged cable gives no notice: without this shorter limit, the panel would
	// keep saying "Up to date" for half a minute. It only starts once connected,
	// because finding the device at another address may take longer.
	silent := time.AfterFunc(jsonTimeout, cancel)
	defer silent.Stop()
	ctx = httptrace.WithClientTrace(ctx, &httptrace.ClientTrace{GotConn: func(httptrace.GotConnInfo) { silent.Reset(pingTimeout) }})
	res, err := r.do(ctx, http.MethodGet, api.PathChanges, url.Values{"since": {strconv.FormatInt(since, 10)}}, nil, nil)
	silent.Stop()
	if err != nil {
		return out, err
	}
	return out, decode(res, &out)
}

func contentQuery(path string, base int64) url.Values {
	return url.Values{"path": {path}, "baseVersion": {strconv.FormatInt(base, 10)}}
}

// put writes a path without sending content: a folder, or a file whose content the
// server may already have (if not, CodeContentMissing).
func (r *remote) put(ctx context.Context, path string, base int64, f cached) (e api.Entry, err error) {
	ctx, cancel := context.WithTimeout(ctx, jsonTimeout)
	defer cancel()
	q := contentQuery(path, base)
	if f.IsDir {
		q.Set("dir", "1")
	} else {
		q.Set("link", "1")
	}
	res, err := r.do(ctx, http.MethodPut, api.PathContent, q, nil, describe(f))
	if err != nil {
		return e, err
	}
	return e, decode(res, &e)
}

func describe(f cached) func(*http.Request) {
	return func(req *http.Request) {
		if !f.IsDir {
			req.Header.Set(api.HeaderSHA256, f.hash)
			req.Header.Set(api.HeaderMTime, strconv.FormatInt(time.Unix(0, f.MTime).UnixMilli(), 10))
		}
	}
}

func (r *remote) upload(ctx context.Context, path string, base int64, f cached, body io.Reader) (e api.Entry, err error) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	watched := watchStall(body, cancel)
	defer watched.stop()
	var reader io.Reader = watched
	if f.Size == 0 {
		reader = http.NoBody
	}
	res, err := r.do(ctx, http.MethodPut, api.PathContent, contentQuery(path, base), reader, func(req *http.Request) {
		describe(f)(req)
		req.ContentLength = f.Size
		if f.Size > expectAbove {
			req.Header.Set("Expect", "100-continue") // on a conflict, the body isn't sent
		}
	})
	if err != nil {
		if readErr := watched.failure(); readErr != nil {
			return e, readErr // the problem is reading the file, not the connection
		}
		return e, err
	}
	return e, decode(res, &e)
}

func (r *remote) delete(ctx context.Context, path string, base int64) (e api.Entry, err error) {
	ctx, cancel := context.WithTimeout(ctx, jsonTimeout)
	defer cancel()
	res, err := r.do(ctx, http.MethodDelete, api.PathContent, contentQuery(path, base), nil, nil)
	if err != nil {
		return e, err
	}
	return e, decode(res, &e)
}

// content is what the server declares about what it sends.
type content struct {
	Base
	MTime int64 // Unix milliseconds; 0 = unknown
}

// download writes the content to w and returns what the server declares. The
// caller checks that what was written matches.
func (r *remote) download(ctx context.Context, path string, w io.Writer) (content, error) {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	res, err := r.do(ctx, http.MethodGet, api.PathContent, url.Values{"path": {path}}, nil, nil)
	if err != nil {
		return content{}, err
	}
	defer res.Body.Close()
	b := content{Base: Base{Hash: res.Header.Get(api.HeaderSHA256)}}
	b.MTime, _ = strconv.ParseInt(res.Header.Get(api.HeaderMTime), 10, 64) // optional
	b.Version, err = strconv.ParseInt(res.Header.Get(api.HeaderVersion), 10, 64)
	if err != nil || b.Version < 1 || !api.ValidSHA256(b.Hash) {
		return content{}, errors.New("the server didn't report a valid version and hash")
	}
	body := watchStall(res.Body, cancel)
	defer body.stop()
	_, err = io.Copy(w, body)
	return b, err
}

// stallReader cancels the transfer if too long goes by without reading anything.
type stallReader struct {
	r     io.Reader
	timer *time.Timer
	err   atomic.Pointer[error]
}

func watchStall(r io.Reader, cancel func()) *stallReader {
	return &stallReader{r: r, timer: time.AfterFunc(stallTimeout, cancel)}
}

func (s *stallReader) Read(p []byte) (int, error) {
	n, err := s.r.Read(p)
	if err != nil {
		s.timer.Stop() // done reading: ResponseHeaderTimeout applies from here on
		if err != io.EOF {
			s.err.Store(&err)
		}
	} else {
		s.timer.Reset(stallTimeout)
	}
	return n, err
}

func (s *stallReader) stop() { s.timer.Stop() }

// failure returns the error the read gave, if any.
func (s *stallReader) failure() error {
	if p := s.err.Load(); p != nil {
		return *p
	}
	return nil
}
