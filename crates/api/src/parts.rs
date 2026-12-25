//! How contents travel in chunks: first the list of all of them, then only those that the
//! other side lacks, each one with its size in front. Numbers are little-endian.

/// What a chunk is called.
pub type Name = [u8; 32];

/// The most chunks a content can have. With the usual sizes, that's around 2 TB.
pub const MAX_COUNT: usize = 1 << 21;
/// The largest chunk that is accepted. Encrypted ones are a bit larger than what they hold.
pub const MAX_CHUNK: usize = (4 << 20) + (64 << 10);
/// The most chunks that are asked for at once.
pub const MAX_ASK: usize = 1024;

/// The head of an upload: every chunk and whether it comes after the list.
pub fn encode_list(list: &[(Name, bool)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 33 * list.len());
    out.extend_from_slice(&(list.len() as u32).to_le_bytes());
    for (name, comes) in list {
        out.extend_from_slice(name);
        out.push(u8::from(*comes));
    }
    out
}

/// The head of a download: every chunk. They come next, without repeating any.
pub fn encode_names(names: &[Name]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + 32 * names.len());
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    out.extend(names.iter().flatten());
    out
}

/// Names one after the other, without a count. `None` if one is incomplete.
pub fn decode_names(data: &[u8]) -> Option<Vec<Name>> {
    let (names, rest) = data.as_chunks::<32>();
    rest.is_empty().then(|| names.to_vec())
}
