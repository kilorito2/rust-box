//! Decides what to do with each path by comparing its three views.

/// Takes the place of the hash for folders: they all "contain" the same, so existing or
/// not is the only thing compared.
pub const DIR_HASH: &str = "folder";

/// The last content that was the same on both ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Base {
    pub version: i64,
    pub hash: String,
}

/// What the server last reported.
#[derive(Clone, Copy, Debug)]
pub struct Remote<'a> {
    pub version: i64,
    pub hash: &'a str,
    pub deleted: bool,
}

/// What has to be done with a path, in the order it should run: deletions go first so a
/// folder can take the place of a file, and the other way around.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    None,
    Forget,
    Adopt,
    DeleteRemote,
    TrashLocal,
    /// This device doesn't keep it anymore, but the others do. [`decide`] never picks it.
    Evict,
    Conflict,
    Download,
    Upload,
}

/// Compares the three views of a path; `local` is the hash of what is on the disk now.
/// `None` means "doesn't exist".
///
/// Two rules prevent data loss: only an explicit tombstone newer than the base deletes a
/// local file (the server not knowing the path isn't enough), and between a deletion and
/// an edit, the edit always wins.
pub fn decide(local: Option<&str>, base: Option<&Base>, remote: Option<Remote>) -> Action {
    // If the server went back in time (an old backup was restored), the base no longer
    // describes a shared history and can't tell who changed what.
    let base = base.filter(|b| {
        remote.is_none_or(|r| {
            let same_but_different = r.version == b.version && (r.deleted || r.hash != b.hash);
            r.version >= b.version && !same_but_different
        })
    });
    let live = remote.filter(|r| !r.deleted);

    let Some(local) = local else {
        return match (live, base) {
            (Some(r), Some(b)) if r.version == b.version => Action::DeleteRemote,
            (Some(_), _) => Action::Download,
            (None, Some(_)) => Action::Forget,
            (None, None) => Action::None,
        };
    };
    let unchanged = base.is_some_and(|b| b.hash == local);
    let Some(r) = live else {
        return if remote.is_some() && unchanged { Action::TrashLocal } else { Action::Upload };
    };
    let same_version = base.is_some_and(|b| b.version == r.version);
    match (local == r.hash, same_version) {
        (true, true) => Action::None,
        (true, false) => Action::Adopt,
        (false, true) => Action::Upload,
        (false, false) if unchanged => Action::Download,
        (false, false) => Action::Conflict,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions() {
        let b = |version, hash: &str| Some(Base { version, hash: hash.into() });
        let r = |version, hash| Some(Remote { version, hash, deleted: false });
        let del = |version| Some(Remote { version, hash: "A", deleted: true });
        let l = Some;
        let cases = [
            ("nothing anywhere", None, None, None, Action::None),
            ("only the tombstone is left", None, None, del(2), Action::None),
            ("new local file", l("A"), None, None, Action::Upload),
            ("new remote file", None, None, r(1, "A"), Action::Download),
            ("same on both ends without history", l("A"), None, r(1, "A"), Action::Adopt),
            ("different on both ends without history", l("A"), None, r(1, "B"), Action::Conflict),
            ("recreated over a tombstone", l("A"), None, del(2), Action::Upload),
            ("synced", l("A"), b(1, "A"), r(1, "A"), Action::None),
            ("local change", l("B"), b(1, "A"), r(1, "A"), Action::Upload),
            ("remote change", l("A"), b(1, "A"), r(2, "B"), Action::Download),
            ("change on both ends", l("B"), b(1, "A"), r(2, "C"), Action::Conflict),
            ("same change on both ends", l("B"), b(1, "A"), r(2, "B"), Action::Adopt),
            ("local deletion", None, b(1, "A"), r(1, "A"), Action::DeleteRemote),
            ("remote deletion", l("A"), b(1, "A"), del(2), Action::TrashLocal),
            ("deleted on both ends", None, b(1, "A"), del(2), Action::Forget),
            ("local deletion and remote change: the change wins", None, b(1, "A"), r(2, "B"), Action::Download),
            ("local change and remote deletion: the change wins", l("B"), b(1, "A"), del(2), Action::Upload),
            ("the server doesn't know the path: never delete", l("A"), b(3, "A"), None, Action::Upload),
            ("the server doesn't know the path and it isn't here either", None, b(3, "A"), None, Action::Forget),
            ("server restored from an old copy, different", l("B"), b(5, "B"), r(2, "A"), Action::Conflict),
            ("server restored, missing locally: don't delete remotely", None, b(5, "B"), r(2, "A"), Action::Download),
            ("same version with another hash: untrustworthy history", l("B"), b(2, "B"), r(2, "A"), Action::Conflict),
            ("tombstone older than the base: don't delete", l("B"), b(5, "B"), del(2), Action::Upload),
        ];
        for (name, local, base, remote, want) in cases {
            assert_eq!(decide(local, base.as_ref(), remote), want, "{name}");
        }
    }

    /// The same table written out as in Go, for every combination of values.
    #[test]
    fn same_as_the_original() {
        fn original(local: Option<&str>, mut base: Option<&Base>, remote: Option<Remote>) -> Action {
            if let (Some(b), Some(r)) = (base, remote)
                && (r.version < b.version || r.version == b.version && (r.deleted || r.hash != b.hash))
            {
                base = None;
            }
            let live = remote.is_some_and(|r| !r.deleted);
            let remote_version = remote.map(|r| r.version);
            let base_version = base.map(|b| b.version);
            let Some(local) = local else {
                return if live && base.is_some() && remote_version == base_version {
                    Action::DeleteRemote
                } else if live {
                    Action::Download
                } else if base.is_some() {
                    Action::Forget
                } else {
                    Action::None
                };
            };
            let base_hash = base.map(|b| b.hash.as_str());
            if !live {
                return if remote.is_some() && base_hash == Some(local) { Action::TrashLocal } else { Action::Upload };
            }
            if Some(local) == remote.map(|r| r.hash) {
                return if base_version == remote_version { Action::None } else { Action::Adopt };
            }
            if base.is_none() {
                Action::Conflict
            } else if remote_version == base_version {
                Action::Upload
            } else if base_hash == Some(local) {
                Action::Download
            } else {
                Action::Conflict
            }
        }
        let hashes = ["A", "B", "C"];
        let locals = hashes.map(Some).into_iter().chain([None]);
        for local in locals {
            for b in 0..10 {
                let base = (b < 9).then(|| Base { version: b / 3 + 1, hash: hashes[b as usize % 3].into() });
                for r in 0..19 {
                    let remote = (r < 18).then(|| Remote { version: i64::from(r % 9 / 3 + 1), hash: hashes[r as usize % 3], deleted: r >= 9 });
                    let (got, want) = (decide(local, base.as_ref(), remote), original(local, base.as_ref(), remote));
                    assert_eq!(got, want, "{local:?} {base:?} {remote:?}");
                }
            }
        }
    }
}
