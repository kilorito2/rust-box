package syncer

// dirHash takes the place of the hash for folders: they all "contain" the same, so
// existing or not is the only thing compared.
const dirHash = "folder"

// Local is what is on the disk now.
type Local struct{ Hash string }

// Base is the last content that was the same on both ends.
type Base struct {
	Version int64
	Hash    string
}

// Remote is what the server last reported.
type Remote struct {
	Version int64
	Hash    string
	Deleted bool
}

// Action is what has to be done with a path.
type Action int

// Possible actions, in the order they should run: deletions go first so a folder
// can take the place of a file, and the other way around.
const (
	None Action = iota
	Forget
	Adopt
	DeleteRemote
	TrashLocal
	Conflict
	Download
	Upload
)

func (a Action) String() string {
	return [...]string{"None", "Forget", "Adopt", "DeleteRemote", "TrashLocal", "Conflict", "Download", "Upload"}[a]
}

// Decide compares the three views of a path. nil means "doesn't exist".
//
// Two rules prevent data loss: only an explicit tombstone newer than the base
// deletes a local file (the server not knowing the path isn't enough), and
// between a deletion and an edit, the edit always wins.
func Decide(local *Local, base *Base, remote *Remote) Action {
	// If the server went back in time (an old backup was restored), the base no
	// longer describes a shared history and can't tell who changed what.
	if base != nil && remote != nil {
		sameButDifferent := remote.Version == base.Version && (remote.Deleted || remote.Hash != base.Hash)
		if remote.Version < base.Version || sameButDifferent {
			base = nil
		}
	}
	remoteLive := remote != nil && !remote.Deleted

	if local == nil {
		switch {
		case remoteLive && base != nil && remote.Version == base.Version:
			return DeleteRemote
		case remoteLive:
			return Download
		case base != nil:
			return Forget
		}
		return None
	}

	if !remoteLive {
		if remote != nil && base != nil && local.Hash == base.Hash {
			return TrashLocal
		}
		return Upload
	}
	if local.Hash == remote.Hash {
		if base != nil && base.Version == remote.Version {
			return None
		}
		return Adopt
	}
	switch {
	case base == nil:
		return Conflict
	case remote.Version == base.Version:
		return Upload
	case local.Hash == base.Hash:
		return Download
	}
	return Conflict
}
