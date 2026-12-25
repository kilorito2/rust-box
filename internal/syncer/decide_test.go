package syncer

import "testing"

func TestDecide(t *testing.T) {
	l := func(h string) *Local { return &Local{Hash: h} }
	b := func(v int64, h string) *Base { return &Base{Version: v, Hash: h} }
	r := func(v int64, h string) *Remote { return &Remote{Version: v, Hash: h} }
	del := func(v int64) *Remote { return &Remote{Version: v, Hash: "A", Deleted: true} }

	cases := []struct {
		name   string
		local  *Local
		base   *Base
		remote *Remote
		want   Action
	}{
		{"nothing anywhere", nil, nil, nil, None},
		{"only the tombstone is left", nil, nil, del(2), None},
		{"new local file", l("A"), nil, nil, Upload},
		{"new remote file", nil, nil, r(1, "A"), Download},
		{"same on both ends without history", l("A"), nil, r(1, "A"), Adopt},
		{"different on both ends without history", l("A"), nil, r(1, "B"), Conflict},
		{"recreated over a tombstone", l("A"), nil, del(2), Upload},
		{"synced", l("A"), b(1, "A"), r(1, "A"), None},
		{"local change", l("B"), b(1, "A"), r(1, "A"), Upload},
		{"remote change", l("A"), b(1, "A"), r(2, "B"), Download},
		{"change on both ends", l("B"), b(1, "A"), r(2, "C"), Conflict},
		{"same change on both ends", l("B"), b(1, "A"), r(2, "B"), Adopt},
		{"local deletion", nil, b(1, "A"), r(1, "A"), DeleteRemote},
		{"remote deletion", l("A"), b(1, "A"), del(2), TrashLocal},
		{"deleted on both ends", nil, b(1, "A"), del(2), Forget},
		{"local deletion and remote change: the change wins", nil, b(1, "A"), r(2, "B"), Download},
		{"local change and remote deletion: the change wins", l("B"), b(1, "A"), del(2), Upload},
		{"the server doesn't know the path: never delete", l("A"), b(3, "A"), nil, Upload},
		{"the server doesn't know the path and it isn't here either", nil, b(3, "A"), nil, Forget},
		{"server restored from an old copy, different", l("B"), b(5, "B"), r(2, "A"), Conflict},
		{"server restored, missing locally: don't delete remotely", nil, b(5, "B"), r(2, "A"), Download},
		{"same version with another hash: untrustworthy history", l("B"), b(2, "B"), r(2, "A"), Conflict},
		{"tombstone older than the base: don't delete", l("B"), b(5, "B"), del(2), Upload},
	}
	for _, c := range cases {
		t.Run(c.name, func(t *testing.T) {
			if got := Decide(c.local, c.base, c.remote); got != c.want {
				t.Fatalf("got %v, want %v", got, c.want)
			}
		})
	}
}
