package syncer

import (
	"context"
	"errors"
	"time"

	"rust-box/internal/api"
)

const (
	debounce   = 300 * time.Millisecond
	purgeEvery = 6 * time.Hour
	// scanShare limits walking the folder to a fraction of the time: with a huge
	// number of files, frequent notifications must not hog the processor.
	scanShare = 5
)

// Kick asks for a full cycle as soon as possible. It can be called from any goroutine.
func (s *Syncer) Kick() {
	select {
	case s.kick <- struct{}{}:
	default:
	}
}

// Run syncs until ctx is canceled. System notifications only bring the next cycle
// forward; correctness depends on the periodic rescan. It returns an error if it
// can't go on: ErrFolderMissing or ErrUnlinked.
func (s *Syncer) Run(ctx context.Context) error {
	var events <-chan string
	w, err := newWatcher(s.cfg.Dir)
	if err != nil {
		s.log.Warn("no change notifications: rescanning only", "err", err)
		s.cfg.Rescan = min(s.cfg.Rescan, 5*time.Second)
	} else {
		defer w.close()
		w.refresh(s.folder.root.FS())
		events = w.events
	}

	timer := time.NewTimer(0)
	defer timer.Stop()
	var backoff time.Duration
	var lastScan, lastPurge time.Time
	dirty := true // there is something local to look at
	for {
		select {
		case <-ctx.Done():
			return nil
		case p := <-events:
			if !dirty && relevant(p) {
				dirty = true // more notifications don't postpone the cycle
				if backoff == 0 {
					timer.Reset(max(debounce, scanShare*s.scanTook-time.Since(lastScan)))
				}
			}
			continue
		case <-s.kick:
			dirty = true
			backoff = 0
		case <-timer.C:
		}

		changed, err := s.pull(ctx)
		again := false
		if err == nil && (dirty || changed || time.Since(lastScan) >= max(s.cfg.Rescan, scanShare*s.scanTook)) {
			dirty = false
			again, err = s.reconcile(ctx)
			lastScan = time.Now()
			if w != nil {
				w.refresh(s.folder.root.FS())
			}
		}
		switch {
		case ctx.Err() != nil:
			return nil
		case errors.Is(err, ErrUnlinked):
			s.status.set(PhaseUnlinked, err)
			return err
		case errors.Is(err, ErrFolderMissing):
			s.status.set(PhaseError, ErrFolderMissing)
			return err
		case err != nil:
			dirty = true
			if backoff == 0 {
				s.log.Warn("not syncing, will retry", "err", err)
			}
			if unavailable(err) {
				s.status.set(PhaseOffline, err)
			} else {
				s.status.set(PhaseError, err)
			}
			backoff = min(max(2*backoff, time.Second), maxBackoff)
			timer.Reset(backoff)
			continue
		}
		if backoff > 0 {
			s.log.Info("connection restored")
			backoff = 0
		}
		if again {
			dirty = true
			timer.Reset(max(min(debounce, s.cfg.Poll), scanShare*s.scanTook))
			continue
		}
		if !dirty {
			s.status.set(PhaseOK, nil)
		}
		if s.cfg.TrashDays > 0 && time.Since(lastPurge) > purgeEvery {
			lastPurge = time.Now()
			if err := s.folder.purgeTrash(lastPurge.AddDate(0, 0, -s.cfg.TrashDays)); err != nil {
				s.log.Warn("couldn't clean the local trash", "err", err)
			}
		}
		timer.Reset(s.cfg.Poll)
	}
}

func relevant(p string) bool {
	if p == "" {
		return true // notifications were lost: it could be anything
	}
	first := p
	for i := range p {
		if p[i] == '/' {
			first = p[:i]
			break
		}
	}
	return api.Key(first) != api.MetaDir && !ignored(p)
}
