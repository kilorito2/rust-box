use std::sync::atomic::{AtomicBool, Ordering};

use rustbox_vault::MAX_CHUNK;

use super::*;

fn sum(data: &[u8]) -> String {
    HEXLOWER.encode(&Sha256::digest(data))
}

fn noise(len: usize) -> Vec<u8> {
    let mut state = rand::random::<u64>() | 1;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    };
    (0..len).map(|_| next()).collect()
}

fn put_as(d: &Disk, sha: &str, data: &[u8]) -> Result<u64> {
    let mut u = d.upload(sha)?;
    for part in data.chunks(300_007) {
        u.write(part)?;
    }
    u.finish()
}

fn put(d: &Disk, data: &[u8]) -> String {
    let sha = sum(data);
    assert_eq!(put_as(d, &sha, data).unwrap(), data.len() as u64);
    sha
}

fn read(d: &Disk, sha: &str) -> anyhow::Result<Vec<u8>> {
    let mut content = d.open(sha)?;
    let mut got = Vec::new();
    content.read_to_end(&mut got)?;
    assert_eq!(content.size, got.len() as u64);
    Ok(got)
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for f in fs::read_dir(dir).into_iter().flatten().flatten() {
        if f.path().is_dir() { all.extend(files(&f.path())) } else { all.push(f.path()) }
    }
    all
}

fn temporary(dir: &Path) -> usize {
    files(&dir.join("tmp")).len()
}

/// What the packs take up.
fn space(dir: &Path) -> u64 {
    files(&dir.join("packs")).iter().map(|f| fs::metadata(f).unwrap().len()).sum()
}

fn new() -> (rustbox_testutil::TestDir, Key, Disk) {
    let (dir, key) = (rustbox_testutil::dir(), Key::random());
    let d = Disk::new(&dir, &key).unwrap();
    (dir, key, d)
}

#[test]
fn stores_and_returns() {
    let (dir, _, d) = new();
    for data in [&b""[..], b"hello", &noise(256 << 10), &noise(MAX_CHUNK * 2 + 1), &vec![0; 9 << 20]] {
        for _ in 0..2 {
            put(&d, data); // idempotent
        }
        assert!(read(&d, &sum(data)).unwrap() == data);
        assert_eq!(d.has(&sum(data)).unwrap(), Some(data.len() as u64));
    }
    assert!(matches!(put_as(&d, &sum(b"another"), b"corrupt"), Err(Error::HashMismatch)));
    assert!(matches!(d.open(&sum(b"another")), Err(Error::NotFound)), "should not have been published");
    assert!(d.open("../../secret").is_err() && d.upload("../../secret").is_err() && d.has("../../secret").is_err() && d.delete("../../secret").is_err());
    assert_eq!(temporary(&dir), 0, "temporary files left");
    for _ in 0..2 {
        d.delete(&sum(b"hello")).unwrap();
    }
    assert_eq!(d.has(&sum(b"hello")).unwrap(), None);
}

#[test]
fn a_small_change_takes_little_space() {
    let (dir, _, d) = new();
    let mut data = noise(24 << 20);
    put(&d, &data);
    let before = space(&dir);
    assert!(before < (24 << 20) + 10_000, "{before}");
    data.splice(5_000_000..5_000_010, *b"something longer than what was there"); // everything after it shifts
    let sha = put(&d, &data);
    let added = space(&dir) - before;
    assert!(added <= 2 * MAX_CHUNK as u64, "{added}");
    assert!(read(&d, &sha).unwrap() == data);
}

#[test]
fn repeats_and_text_are_stored_small() {
    let (dir, _, d) = new();
    put(&d, &noise(1 << 20).repeat(8));
    let repeated = space(&dir);
    assert!(repeated < 7 << 20, "{repeated}");
    put(&d, "the same line over and over\n".repeat(200_000).as_bytes());
    assert!(space(&dir) - repeated < 100_000);
}

#[test]
fn nothing_readable_is_left_on_the_disk() {
    let (dir, _, d) = new();
    let secret = b"my very secret diary, page one";
    put(&d, secret);
    for f in files(&dir) {
        let raw = fs::read(&f).unwrap();
        assert!(!raw.windows(12).any(|w| w == &secret[..12]), "{f:?}");
    }
}

#[test]
fn needs_its_key() {
    let (dir, key, d) = new();
    let sha = put(&d, b"hello");
    drop(d);
    assert!(matches!(Disk::new(&dir, &Key::random()), Err(Error::WrongKey)));
    let same: Key = key.recovery_text().parse().unwrap();
    assert_eq!(read(&Disk::new(&dir, &same).unwrap(), &sha).unwrap(), b"hello");
}

/// Damage is never served, and sending the content again repairs it.
#[test]
fn repairs_what_is_damaged() {
    let damages: [fn(&Path); 3] = [
        |f| {
            let mut raw = fs::read(f).unwrap();
            let middle = raw.len() / 2;
            raw[middle] ^= 1;
            fs::write(f, raw).unwrap();
        },
        |f| fs::write(f, "he").unwrap(),
        |f| fs::remove_file(f).unwrap(),
    ];
    for damage in damages {
        let (dir, _, d) = new();
        let data = noise(3 << 20);
        let sha = put(&d, &data);
        damage(&files(&dir.join("packs"))[0]);
        assert!(read(&d, &sha).is_err());
        assert_eq!(d.has(&sha).unwrap(), None, "it would never be sent again");
        for _ in 0..9 {
            put(&d, &data);
            if read(&d, &sha).is_ok() {
                break; // each reading finds one damaged chunk
            }
        }
        assert!(read(&d, &sha).unwrap() == data);
        d.tidy().unwrap();
        assert!(read(&d, &sha).unwrap() == data);
    }
}

#[test]
fn frees_the_space() {
    let (dir, _, d) = new();
    let shared = noise(8 << 20);
    let (one, two) = ([&shared[..], &noise(20 << 20)].concat(), [&shared[..], b"the end"].concat());
    let (first, second) = (put(&d, &one), put(&d, &two));
    let full = space(&dir);
    assert_eq!(d.tidy().unwrap(), 0);
    d.delete(&first).unwrap();
    let freed = d.tidy().unwrap();
    assert_eq!(space(&dir), full - freed);
    assert!(freed > 15 << 20, "{freed}"); // most of the first pack was waste
    assert!(read(&d, &second).unwrap() == two);
    d.delete(&second).unwrap();
    d.tidy().unwrap();
    assert_eq!((space(&dir), temporary(&dir)), (0, 0));
}

/// Neither what is being read nor what an upload counts on disappears.
#[test]
fn the_cleanup_respects_what_is_in_use() {
    let (dir, _, d) = new();
    let data = noise(12 << 20);
    let sha = put(&d, &data);
    let mut reading = d.open(&sha).unwrap();
    let mut start = vec![0; 1000];
    reading.read_exact(&mut start).unwrap();
    d.delete(&sha).unwrap();
    d.tidy().unwrap();
    let mut rest = Vec::new();
    reading.read_to_end(&mut rest).unwrap();
    assert!([start, rest].concat() == data);

    let mut upload = d.upload(&sha).unwrap();
    upload.write(&data).unwrap(); // finds the chunks there
    drop(reading);
    d.tidy().unwrap();
    upload.finish().unwrap();
    assert!(read(&d, &sha).unwrap() == data);
    d.delete(&sha).unwrap();
    d.tidy().unwrap();
    assert_eq!(space(&dir), 0);
}

#[test]
fn starting_finishes_or_discards() {
    let (dir, key, d) = new();
    let sha = put(&d, b"hello");
    fs::write(temp(&dir, &"0".repeat(32)), "half").unwrap(); // it was never recorded
    // The power went out between recording the pack and taking it to its place.
    let pack = files(&dir.join("packs")).remove(0);
    fs::rename(&pack, temp(&dir, pack.file_name().unwrap().to_str().unwrap())).unwrap();
    fs::write(dir.join("tmp").join("upload-123"), "half").unwrap(); // as older versions name them
    fs::write(dir.join("tmp").join("notes.txt"), "not ours").unwrap();
    assert_eq!(read(&d, &sha).unwrap(), b"hello", "it should be found in the meantime");
    let d = Disk::new(&dir, &key).unwrap();
    assert!(pack.exists() && dir.join("tmp").join("notes.txt").exists());
    assert_eq!(read(&d, &sha).unwrap(), b"hello");
    assert_eq!(temporary(&dir), 1);
}

#[test]
fn dropping_an_upload_leaves_no_trace() {
    let (dir, _, d) = new();
    for (data, files) in [(b"hello".to_vec(), 0), (noise(4 * MAX_CHUNK), 1)] {
        let mut u = d.upload(&sum(&data)).unwrap();
        u.write(&data).unwrap();
        assert_eq!(temporary(&dir), files);
        drop(u);
        assert_eq!((temporary(&dir), d.has(&sum(&data)).unwrap()), (0, None));
    }
}

#[test]
fn converts_what_older_versions_stored() {
    let (dir, _, d) = new();
    let good = noise(5 << 20);
    let old = |data: &[u8], sha: &str| {
        fs::create_dir_all(dir.join(&sha[..2])).unwrap();
        fs::write(dir.join(&sha[..2]).join(sha), data).unwrap();
    };
    old(&good, &sum(&good));
    old(b"hel", &sum(b"hello"));
    old(b"unwanted", &sum(b"unwanted"));
    assert_eq!(d.has(&sum(&good)).unwrap(), Some(5 << 20));
    assert!(read(&d, &sum(&good)).unwrap() == good);
    d.delete(&sum(b"unwanted")).unwrap();
    for _ in 0..2 {
        d.tidy().unwrap();
        assert!(read(&d, &sum(&good)).unwrap() == good);
        assert!(!dir.join(&sum(&good)[..2]).join(sum(&good)).exists());
        assert!(dir.join(&sum(b"hello")[..2]).join(sum(b"hello")).exists(), "the only copy, even if damaged, isn't removed");
        assert_eq!(d.has(&sum(b"unwanted")).unwrap(), None);
    }
}

#[test]
fn everything_at_once() {
    let (dir, _, d) = new();
    let shared = noise(2 << 20);
    let done = AtomicBool::new(false);
    thread::scope(|s| {
        let work: Vec<_> = (0..6u8)
            .map(|i| {
                let (d, shared) = (&d, &shared);
                s.spawn(move || {
                    for round in 0..8u8 {
                        // Half of them store exactly the same thing.
                        let data = [&shared[..], &[if i < 3 { 0 } else { i }, round]].concat();
                        let sha = put(d, &data);
                        assert!(read(d, &sha).unwrap() == data);
                        if i >= 3 {
                            d.delete(&sha).unwrap();
                        }
                    }
                })
            })
            .collect();
        s.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                d.tidy().unwrap();
            }
        });
        let results: Vec<_> = work.into_iter().map(|t| t.join()).collect();
        done.store(true, Ordering::Relaxed);
        assert!(results.iter().all(|r| r.is_ok()));
    });
    for round in 0..8u8 {
        let data = [&shared[..], &[0, round]].concat();
        assert!(read(&d, &sum(&data)).unwrap() == data);
        d.delete(&sum(&data)).unwrap();
    }
    d.tidy().unwrap();
    assert_eq!((space(&dir), temporary(&dir)), (0, 0));
    assert!(d.store.index().read(&sum(b"x")).unwrap().is_none());
}

/// Cuts `data` as the store does.
fn cut(d: &Disk, data: &[u8]) -> Vec<(Name, Vec<u8>)> {
    let (mut cutting, mut chunks) = (Cutting::new(d.cutter()), Vec::new());
    let mut add = |c: &[u8]| {
        chunks.push((d.cutter().name(c), c.to_vec()));
        Ok::<_, Error>(())
    };
    cutting.push(data, &mut add).unwrap();
    cutting.finish(&mut add).unwrap();
    chunks
}

/// Sends a content in chunks, only those that `sends` chooses.
fn assemble(d: &Disk, sha: &str, chunks: &[(Name, Vec<u8>)], sends: impl Fn(usize) -> bool) -> Result<u64> {
    let list: Vec<_> = chunks.iter().enumerate().map(|(i, (name, _))| (*name, sends(i))).collect();
    let mut a = d.assemble(sha, &list, false)?;
    for (i, (_, chunk)) in chunks.iter().enumerate() {
        if sends(i) {
            a.add(chunk)?;
        }
    }
    assert_eq!(a.left(), 0);
    a.finish()
}

#[test]
fn receives_only_what_changed() {
    let (dir, _, d) = new();
    let mut data = noise(12 << 20);
    put(&d, &data);
    data[6 << 20] ^= 1;
    let (sha, chunks) = (sum(&data), cut(&d, &data));
    let names: Vec<_> = chunks.iter().map(|c| c.0).collect();
    let missing = d.missing(&names).unwrap();
    assert!((1..=2).contains(&missing.len()), "{missing:?}");
    let before = space(&dir);
    assert!(matches!(assemble(&d, &sha, &chunks, |_| false), Err(Error::Missing)));
    assert_eq!(assemble(&d, &sha, &chunks, |i| missing.contains(&i)).unwrap(), data.len() as u64);
    assert_eq!(read(&d, &sha).unwrap(), data);
    assert!(space(&dir) - before <= 9 << 20 && temporary(&dir) == 0);
    assert!(d.missing(&names).unwrap().is_empty());
    assert_eq!(assemble(&d, &sha, &chunks, |_| false).unwrap(), data.len() as u64, "sending it again does no harm");
}

#[test]
fn chunks_have_to_be_the_declared_ones() {
    let (dir, _, d) = new();
    let data = noise(3 << 20);
    let (sha, mut chunks) = (sum(&data), cut(&d, &data));
    assert!(matches!(assemble(&d, &sum(b"other"), &chunks, |_| true), Err(Error::HashMismatch)));
    chunks[0].1[5] ^= 1;
    assert!(matches!(assemble(&d, &sha, &chunks, |_| true), Err(Error::HashMismatch)));
    assert!(d.has(&sha).unwrap().is_none() && temporary(&dir) == 0);

    // Encrypted by a device, they can't be checked here.
    let name = [9; 32];
    let mut a = d.assemble(&sha, &[(name, true), (name, false), (name, true)], true).unwrap();
    assert_eq!(a.left(), 1, "a repeated chunk only comes once");
    a.add(b"who knows").unwrap();
    assert!(a.add(b"more").is_err());
    let mut a = d.assemble(&sha, &[(name, true), (name, false)], true).unwrap();
    a.add(b"who knows").unwrap();
    assert_eq!(a.finish().unwrap(), 18);
    assert_eq!(read(&d, &sha).unwrap(), b"who knowswho knows");
}

#[test]
fn an_interrupted_upload_goes_on() {
    let (dir, _, d) = new();
    let data = noise(8 << 20);
    let (sha, chunks) = (sum(&data), cut(&d, &data));
    let list: Vec<_> = chunks.iter().map(|c| (c.0, true)).collect();
    let mut a = d.assemble(&sha, &list, false).unwrap();
    for (_, chunk) in &chunks[..3] {
        a.add(chunk).unwrap();
    }
    a.salvage().unwrap();
    assert!(d.has(&sha).unwrap().is_none());
    assert_eq!(assemble(&d, &sha, &chunks, |i| i >= 3).unwrap(), data.len() as u64);
    assert_eq!(read(&d, &sha).unwrap(), data);

    // If nobody comes back for them, they go away.
    let (other, size) = (noise(3 << 20), space(&dir));
    let chunks = cut(&d, &other);
    let mut a = d.assemble(&sum(&other), &chunks.iter().map(|c| (c.0, true)).collect::<Vec<_>>(), false).unwrap();
    a.add(&chunks[0].1).unwrap();
    a.salvage().unwrap();
    assert!(space(&dir) > size);
    d.tidy().unwrap();
    assert_eq!(space(&dir), size);
}

/// What was taken for granted may turn out to be damaged: then it has to come too.
#[test]
fn damage_is_found_when_assembling() {
    let (dir, _, d) = new();
    let mut data = noise(5 << 20);
    put(&d, &data);
    let pack = files(&dir.join("packs")).remove(0);
    let mut raw = fs::read(&pack).unwrap();
    raw[100] ^= 1;
    fs::write(&pack, raw).unwrap();
    let last = data.len() - 1;
    data[last] ^= 1;
    let (sha, chunks) = (sum(&data), cut(&d, &data));
    let names: Vec<_> = chunks.iter().map(|c| c.0).collect();
    let missing = d.missing(&names).unwrap();
    assert!(matches!(assemble(&d, &sha, &chunks, |i| missing.contains(&i)), Err(Error::Missing)));
    let again = d.missing(&names).unwrap();
    assert_eq!(again, [0], "what did arrive wasn't kept");
    assemble(&d, &sha, &chunks, |i| again.contains(&i)).unwrap();
    assert_eq!(read(&d, &sha).unwrap(), data);
}

#[test]
fn hands_over_chunks() {
    let (_dir, _, d) = new();
    let data = vec![0; 9 << 20]; // the same chunk over and over
    let sha = put(&d, &data);
    let all = |mut c: Content| {
        let mut out = Vec::new();
        c.read_to_end(&mut out).unwrap();
        out
    };
    let names = d.open(&sha).unwrap().names().unwrap().unwrap();
    assert_eq!(names.len(), 3);
    let framed = |chunk: &[u8]| [&(chunk.len() as u32).to_le_bytes()[..], chunk].concat();
    let (big, small) = (framed(&data[..4 << 20]), framed(&data[..1 << 20]));
    assert!(all(d.chunks(&[names[2], names[0]]).unwrap()) == [&small[..], &big].concat());
    assert!(all(d.open(&sha).unwrap().framed(b"head".to_vec(), true)) == [b"head", &big[..], &small].concat());
    assert_eq!(all(d.open(&sha).unwrap().framed(b"head".to_vec(), false)), b"head");
    assert!(matches!(d.chunks(&[names[0], [1; 32]]), Err(Error::Missing)));
    d.delete(&sha).unwrap();
    d.tidy().unwrap();
    assert_eq!(d.stored().unwrap(), 0, "something was left pinned");
}

/// Many small contents take few files, and the cleanup treats those like any other.
#[test]
fn small_contents_share_a_file() {
    let (dir, key, d) = new();
    let small: Vec<Vec<u8>> = (0..200).map(|_| noise(2_000)).collect();
    thread::scope(|s| {
        for some in small.chunks(25) {
            s.spawn(|| some.iter().for_each(|data| drop(put(&d, data))));
        }
    });
    let all_there = |d: &Disk, of: &[Vec<u8>]| of.iter().all(|data| read(d, &sum(data)).unwrap() == *data);
    assert!(all_there(&d, &small));
    assert_eq!((files(&dir.join("packs")).len(), temporary(&dir)), (1, 0));
    drop(d);

    let d = Disk::new(&dir, &key).unwrap();
    assert!(all_there(&d, &small));
    for data in &small[..150] {
        d.delete(&sum(data)).unwrap();
    }
    assert!(d.tidy().unwrap() > 250_000);
    assert!(all_there(&d, &small[150..]));
    assert_eq!(files(&dir.join("packs")).len(), 1);
    assert_eq!(space(&dir), d.stored().unwrap());
    for data in &small[150..] {
        d.delete(&sum(data)).unwrap();
    }
    d.tidy().unwrap();
    assert_eq!(space(&dir), 0);
}

/// Versions before the shelf left a file for each content.
#[test]
fn gathers_small_packs() {
    let (dir, _, d) = new();
    let small: Vec<Vec<u8>> = (0..40).map(|_| noise(2_000)).collect();
    for data in &small {
        put(&d, data);
        d.store.clear_shelf();
    }
    assert_eq!(files(&dir.join("packs")).len(), 40);
    d.tidy().unwrap();
    assert_eq!(files(&dir.join("packs")).len(), 3);
    assert!(small.iter().all(|data| read(&d, &sum(data)).unwrap() == *data));
}

/// What a cut leaves at the end of a shared file harms nobody, and it can be removed even
/// if nothing was ever recorded in it.
#[test]
fn an_interrupted_shelf() {
    let (dir, key, d) = new();
    let sha = put(&d, b"hello");
    let mut file = OpenOptions::new().append(true).open(&files(&dir.join("packs"))[0]).unwrap();
    file.write_all(b"half a chunk").unwrap();
    drop((file, d));
    let d = Disk::new(&dir, &key).unwrap();
    assert_eq!(read(&d, &sha).unwrap(), b"hello");
    d.store.shelf().unwrap();
    drop(d);
    let d = Disk::new(&dir, &key).unwrap();
    d.delete(&sha).unwrap();
    d.tidy().unwrap();
    assert_eq!((space(&dir), files(&dir.join("packs")).len()), (0, 0));
}
