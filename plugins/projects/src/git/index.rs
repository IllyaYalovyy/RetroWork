//! Bounded snapshots of the Git index.

use std::{
    io::{self, Read},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use gix::index::State;
use retrowork_host::files::Files;

pub(crate) const MAX_INDEX_BYTES: u64 = 32 * 1024 * 1024;

fn index_limit(reason: &'static str) -> gix::Error {
    gix::Error::from_error(gix::error::resource_exhaustion(
        gix::error::ResourceExhaustionKind::AllocationLimit,
        reason,
    ))
}

pub(crate) fn invalid_index(reason: &'static str) -> gix::Error {
    gix::Error::from_error(io::Error::new(io::ErrorKind::InvalidData, reason))
}

/// The native worktree index, independent of gitoxide's private override.
pub(crate) fn native_path(repo: &gix::Repository) -> std::path::PathBuf {
    repo.git_dir().join("index")
}

/// Reads one bounded snapshot from a single descriptor. The bytes inspected
/// here are the same ones gix decodes, even if Git replaces the index meanwhile.
pub(crate) fn read(files: &Files, repo: &gix::Repository, stop: &AtomicBool) -> gix::Result<State> {
    let kind = repo.object_hash();
    let file = match files.open(&native_path(repo)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(State::new(kind)),
        Err(error) => return Err(gix::Error::from_error(error)),
    };
    let metadata = file.metadata().map_err(gix::Error::from_error)?;
    if metadata.size > MAX_INDEX_BYTES {
        return Err(index_limit("Git index exceeds the 32 MiB limit"));
    }
    let mut bytes = Vec::new();
    file.take(MAX_INDEX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(gix::Error::from_error)?;
    if bytes.len() as u64 > MAX_INDEX_BYTES {
        return Err(index_limit("Git index exceeds the 32 MiB limit"));
    }

    let hash_len = kind.len_in_bytes();
    let body_len = bytes
        .len()
        .checked_sub(hash_len)
        .filter(|len| *len >= 12)
        .ok_or_else(|| invalid_index("Git index header is truncated"))?;
    let (body, checksum) = bytes.split_at(body_len);
    if body.starts_with(b"DIRC\0\0\0\x04") {
        check_v4_paths(body, hash_len, stop)?;
    }
    let skip_hash = repo
        .config_snapshot()
        .boolean("index.skipHash")
        .unwrap_or(false);
    if !skip_hash && checksum.iter().any(|byte| *byte != 0) {
        let mut input = body;
        let actual = gix::hash::bytes(
            &mut input,
            body_len as u64,
            kind,
            &mut gix::progress::Discard,
            stop,
        )?;
        if actual.as_bytes() != checksum {
            return Err(invalid_index("Git index checksum mismatch"));
        }
    }
    let (index, _) = State::from_bytes(
        &bytes,
        SystemTime::from(metadata.modified).into(),
        kind,
        gix::index::decode::Options {
            thread_limit: Some(1),
            alloc_limit_bytes: Some(MAX_INDEX_BYTES as usize),
            ..Default::default()
        },
    )?;
    if index.link().is_some() {
        return Err(index_limit("Git split-index merging cannot be bounded"));
    }
    Ok(index)
}

/// Counts the expanded path bytes without allocating the repeated directory
/// prefixes stored by a version 4 index.
fn check_v4_paths(body: &[u8], hash_len: usize, stop: &AtomicBool) -> gix::Result<()> {
    let truncated = || invalid_index("Invalid Git version 4 index entry");
    let count = u32::from_be_bytes(body[8..12].try_into().expect("index header"));
    let mut remaining = &body[12..];
    let mut previous = 0usize;
    let mut total = 0usize;
    for _ in 0..count {
        if stop.load(Ordering::Relaxed) {
            return Err(index_limit("Git index scan deadline reached"));
        }
        // Ten 32-bit stat fields, the object ID, and 16-bit entry flags.
        let (stat, next) = remaining
            .split_at_checked(40 + hash_len + 2)
            .ok_or_else(truncated)?;
        let flags = u16::from_be_bytes(stat[stat.len() - 2..].try_into().expect("entry flags"));
        let path = next
            .get(if flags & 0x4000 != 0 { 2.. } else { 0.. })
            .ok_or_else(truncated)?;
        let (strip, consumed) =
            gix::utils::decode::leb64_from_read(path).map_err(gix::Error::from_error)?;
        let suffix = &path[consumed..];
        let len = suffix
            .iter()
            .position(|byte| *byte == 0)
            .ok_or_else(truncated)?;
        let strip = usize::try_from(strip).map_err(|_| truncated())?;
        previous = previous.checked_sub(strip).ok_or_else(truncated)? + len;
        total += previous;
        if total > MAX_INDEX_BYTES as usize {
            return Err(index_limit(
                "Expanded Git index paths exceed the 32 MiB limit",
            ));
        }
        remaining = &suffix[len + 1..];
    }
    Ok(())
}
