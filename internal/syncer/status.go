package syncer

import (
	"sort"
	"sync"
	"time"
)

// Phase is the overall situation, for the interface.
type Phase string

// Possible phases.
const (
	PhaseStarting Phase = "starting" // the first cycle hasn't finished yet
	PhaseSyncing  Phase = "syncing"
	PhaseOK       Phase = "ok"      // everything up to date
	PhaseOffline  Phase = "offline" // the server can't be reached
	PhaseUnlinked Phase = "unlinked"
	PhaseError    Phase = "error" // the folder can't be worked with
)

// Problem is a file that couldn't be synced.
type Problem struct {
	Path   string `json:"path"`
	Reason string `json:"reason"`
}

// Status is a snapshot of the progress.
type Status struct {
	Phase    Phase     `json:"phase"`
	Total    int       `json:"total"` // files in this cycle
	Done     int       `json:"done"`
	Current  string    `json:"current"` // one of those being transferred
	Problems []Problem `json:"problems"`
	Error    string    `json:"error"`
	LastOK   time.Time `json:"lastOk"` // last time everything was up to date
}

// statusBoard gathers the progress so other goroutines can read it.
type statusBoard struct {
	mu       sync.Mutex
	now      Status
	problems map[string]Problem // from this cycle
	previous map[string]Problem // from the previous one, to avoid repeating warnings in the log
}

const maxProblems = 200

func (b *statusBoard) newRound() {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.previous, b.problems = b.problems, map[string]Problem{}
}

// problem records a problem and says whether it's new.
func (b *statusBoard) problem(key, path, reason string) (isNew bool) {
	b.mu.Lock()
	defer b.mu.Unlock()
	p := Problem{Path: path, Reason: reason}
	b.problems[key] = p
	return b.previous[key] != p
}

func (b *statusBoard) start(tasks []task) {
	n := 0
	for _, t := range tasks {
		if t.action != Forget && t.action != Adopt {
			n++
		}
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	b.now.Total, b.now.Done, b.now.Current = n, 0, ""
	if n > 0 && b.now.Phase != PhaseStarting {
		b.now.Phase = PhaseSyncing
	}
}

func (b *statusBoard) working(path string) { b.mu.Lock(); b.now.Current = path; b.mu.Unlock() }

func (b *statusBoard) done(t task) {
	if t.action != Forget && t.action != Adopt {
		b.mu.Lock()
		b.now.Done++
		b.mu.Unlock()
	}
}

func (b *statusBoard) finish() { b.mu.Lock(); b.now.Current = ""; b.mu.Unlock() }

func (b *statusBoard) set(p Phase, err error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.now.Phase, b.now.Error = p, ""
	if err != nil {
		b.now.Error = err.Error()
	}
	if p == PhaseOK {
		b.now.LastOK = time.Now()
	}
}

// Status returns the current progress. It can be called from any goroutine.
func (s *Syncer) Status() Status {
	b := &s.status
	b.mu.Lock()
	defer b.mu.Unlock()
	out := b.now
	if out.Phase == "" {
		out.Phase = PhaseStarting
	}
	// During a cycle the problems from the previous one are still shown.
	all := map[string]Problem{}
	if out.Phase == PhaseSyncing || out.Phase == PhaseStarting {
		for k, p := range b.previous {
			all[k] = p
		}
	}
	for k, p := range b.problems {
		all[k] = p
	}
	out.Problems = make([]Problem, 0, len(all))
	for _, p := range all {
		out.Problems = append(out.Problems, p)
	}
	sort.Slice(out.Problems, func(i, j int) bool { return out.Problems[i].Path < out.Problems[j].Path })
	out.Problems = out.Problems[:min(len(out.Problems), maxProblems)]
	return out
}
