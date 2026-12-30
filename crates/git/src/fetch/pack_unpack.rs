//! Git pack v2 reader for `gix`.

use std::collections::BTreeMap;

use ctl_git::gix::{
    self, ObjectId,
    hash::{self, Kind as HashKind},
    objs::{Kind as ObjKind, Write as _, compute_hash},
};
use flate2::{Decompress, FlushDecompress, Status as InflateStatus};

use crate::error::GitError;

const PACK_HEADER_LEN: usize = 12;
const SHA1_LEN: usize = 20;
const MAX_PACK_OBJECT_BYTES: usize = 256 * 1024 * 1024;
const INITIAL_INFLATE_CAP: usize = 64 * 1024;

const OBJ_COMMIT: u8 = 1;
const OBJ_TREE: u8 = 2;
const OBJ_BLOB: u8 = 3;
const OBJ_TAG: u8 = 4;
const OBJ_OFS_DELTA: u8 = 6;
const OBJ_REF_DELTA: u8 = 7;

struct DecodedObject {
    category: ObjKind,
    payload: Vec<u8>,
}

struct PackDecoder<'a> {
    repo: &'a gix::Repository,
    pack: &'a [u8],
    content_end: usize,
    pos: usize,
    by_offset: BTreeMap<usize, ObjectId>,
    staged: BTreeMap<ObjectId, DecodedObject>,
}

/// Unpacks a Git pack v2 into `repo`.
pub(super) fn unpack_pack_into_repo(
    repo: &gix::Repository,
    pack: &[u8],
) -> Result<usize, GitError> {
    if pack.is_empty() {
        return Ok(0);
    }
    let object_count = verify_pack_header_and_checksum(pack)?;
    let mut decoder = PackDecoder {
        repo,
        pack,
        content_end: pack.len().saturating_sub(SHA1_LEN),
        pos: PACK_HEADER_LEN,
        by_offset: BTreeMap::new(),
        staged: BTreeMap::new(),
    };

    for _ in 0..object_count {
        let entry_offset = decoder.pos;
        let (obj_type, expected_len) =
            read_entry_header(decoder.pack, decoder.content_end, &mut decoder.pos)?;
        let entry = decoder.decode_entry(entry_offset, obj_type, expected_len)?;
        let oid = compute_hash(HashKind::Sha1, entry.category, &entry.payload).map_err(|err| {
            GitError::Object {
                oid: format!("pack@{entry_offset}"),
                reason: format!("hash unpacked object: {err}"),
            }
        })?;
        decoder.by_offset.insert(entry_offset, oid);
        decoder.staged.insert(oid, entry);
    }

    flush_staged_objects(repo, &decoder.staged)
}

fn flush_staged_objects(
    repo: &gix::Repository,
    staged: &BTreeMap<ObjectId, DecodedObject>,
) -> Result<usize, GitError> {
    let mut written = 0_usize;
    for target_kind in [ObjKind::Blob, ObjKind::Tree, ObjKind::Commit, ObjKind::Tag] {
        for (&oid, entry) in staged {
            if entry.category != target_kind {
                continue;
            }
            let _ = repo
                .objects
                .write_buf(entry.category, &entry.payload)
                .map_err(|err| GitError::Object {
                    oid: oid.to_string(),
                    reason: format!("write unpacked object: {err}"),
                })?;
            written += 1;
        }
    }
    Ok(written)
}

impl PackDecoder<'_> {
    fn decode_entry(
        &mut self,
        entry_offset: usize,
        obj_type: u8,
        expected_len: usize,
    ) -> Result<DecodedObject, GitError> {
        match obj_type {
            OBJ_COMMIT | OBJ_TREE | OBJ_BLOB | OBJ_TAG => {
                let category = match obj_type {
                    OBJ_COMMIT => ObjKind::Commit,
                    OBJ_TREE => ObjKind::Tree,
                    OBJ_BLOB => ObjKind::Blob,
                    _ => ObjKind::Tag,
                };
                let payload =
                    inflate_entry(self.pack, self.content_end, &mut self.pos, expected_len)?;
                Ok(DecodedObject { category, payload })
            }
            OBJ_OFS_DELTA => self.decode_ofs_delta(entry_offset, expected_len),
            OBJ_REF_DELTA => self.decode_ref_delta(expected_len),
            other => Err(GitError::Protocol {
                message: format!("unknown PACK object type {other}"),
            }),
        }
    }

    fn decode_ofs_delta(
        &mut self,
        entry_offset: usize,
        expected_len: usize,
    ) -> Result<DecodedObject, GitError> {
        let delta_dist = read_ofs_delta_distance(self.pack, self.content_end, &mut self.pos)?;
        let base_offset =
            entry_offset
                .checked_sub(delta_dist)
                .ok_or_else(|| GitError::Protocol {
                    message: "OFS_DELTA negative base offset underflow".to_owned(),
                })?;
        let delta = inflate_entry(self.pack, self.content_end, &mut self.pos, expected_len)?;
        let base_oid =
            self.by_offset
                .get(&base_offset)
                .copied()
                .ok_or_else(|| GitError::Protocol {
                    message: format!("OFS_DELTA base offset {base_offset} not found"),
                })?;
        let (category, base_bytes) = self.load_base_object(base_oid)?;
        let payload = apply_git_delta(&base_bytes, &delta)?;
        Ok(DecodedObject { category, payload })
    }

    fn decode_ref_delta(&mut self, expected_len: usize) -> Result<DecodedObject, GitError> {
        let oid_end = self.pos + SHA1_LEN;
        let oid_slice = self
            .pack
            .get(self.pos..oid_end)
            .filter(|_| oid_end <= self.content_end)
            .ok_or_else(|| GitError::Protocol {
                message: "truncated REF_DELTA base OID".to_owned(),
            })?;
        self.pos = oid_end;
        let base_oid = ObjectId::try_from(oid_slice).map_err(|err| GitError::Protocol {
            message: format!("invalid REF_DELTA base OID: {err}"),
        })?;
        let delta = inflate_entry(self.pack, self.content_end, &mut self.pos, expected_len)?;
        let (category, base_bytes) = self.load_base_object(base_oid)?;
        let payload = apply_git_delta(&base_bytes, &delta)?;
        Ok(DecodedObject { category, payload })
    }

    fn load_base_object(&self, base_oid: ObjectId) -> Result<(ObjKind, Vec<u8>), GitError> {
        if let Some(staged) = self.staged.get(&base_oid) {
            return Ok((staged.category, staged.payload.clone()));
        }
        let obj = self
            .repo
            .find_object(base_oid)
            .map_err(|err| GitError::Object {
                oid: base_oid.to_string(),
                reason: format!("missing delta base object: {err}"),
            })?;
        Ok((obj.kind, obj.data.clone()))
    }
}

fn verify_pack_header_and_checksum(pack: &[u8]) -> Result<u32, GitError> {
    let split_at = pack
        .len()
        .checked_sub(SHA1_LEN)
        .filter(|&len| len >= PACK_HEADER_LEN)
        .ok_or_else(|| GitError::Protocol {
            message: format!("pack buffer too short ({} bytes)", pack.len()),
        })?;
    let version = (pack.get(0..4) == Some(b"PACK"))
        .then(|| read_be_u32(pack, 4))
        .transpose()?
        .ok_or_else(|| GitError::Protocol {
            message: "missing PACK magic header".to_owned(),
        })?;
    if version != 2 {
        return Err(GitError::Protocol {
            message: format!("unsupported PACK version {version}"),
        });
    }
    let (body, trailer) = pack
        .split_at_checked(split_at)
        .ok_or_else(|| GitError::Protocol {
            message: "invalid PACK checksum offset".to_owned(),
        })?;
    let mut hasher = hash::hasher(HashKind::Sha1);
    hasher.update(body);
    let digest = hasher.try_finalize().map_err(|err| GitError::Protocol {
        message: format!("hash pack checksum: {err}"),
    })?;
    (digest.as_bytes() == trailer)
        .then(|| read_be_u32(pack, 8))
        .transpose()?
        .ok_or_else(|| GitError::Protocol {
            message: "PACK checksum mismatch".to_owned(),
        })
}

fn read_be_u32(buf: &[u8], offset: usize) -> Result<u32, GitError> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or_else(|| GitError::Protocol {
            message: "truncated PACK u32 field".to_owned(),
        })?;
    let bytes: [u8; 4] = slice.try_into().map_err(|err| GitError::Protocol {
        message: format!("invalid PACK u32 slice: {err}"),
    })?;
    Ok(u32::from_be_bytes(bytes))
}

fn read_entry_header(pack: &[u8], end: usize, pos: &mut usize) -> Result<(u8, usize), GitError> {
    let first = next_byte(pack, end, pos)?;
    let obj_type = (first >> 4) & 0x07;
    let mut size = usize::from(first & 0x0f);
    let mut shift = 4_u32;
    let mut cont = (first & 0x80) != 0;
    while cont {
        let byte = next_byte(pack, end, pos)?;
        let part =
            usize::from(byte & 0x7f)
                .checked_shl(shift)
                .ok_or_else(|| GitError::Protocol {
                    message: "PACK entry size overflow".to_owned(),
                })?;
        size |= part;
        shift += 7;
        cont = (byte & 0x80) != 0;
    }
    Ok((obj_type, size))
}

fn read_ofs_delta_distance(pack: &[u8], end: usize, pos: &mut usize) -> Result<usize, GitError> {
    let mut byte = next_byte(pack, end, pos)?;
    let mut dist = usize::from(byte & 0x7f);
    while (byte & 0x80) != 0 {
        byte = next_byte(pack, end, pos)?;
        dist = dist
            .checked_add(1)
            .and_then(|val| val.checked_shl(7))
            .map(|val| val | usize::from(byte & 0x7f))
            .ok_or_else(|| GitError::Protocol {
                message: "OFS_DELTA offset overflow".to_owned(),
            })?;
    }
    Ok(dist)
}

fn inflate_entry(
    pack: &[u8],
    content_end: usize,
    pos: &mut usize,
    expected_len: usize,
) -> Result<Vec<u8>, GitError> {
    if expected_len > MAX_PACK_OBJECT_BYTES {
        return Err(GitError::Protocol {
            message: format!("PACK object too large: {expected_len} bytes"),
        });
    }
    let input = pack
        .get(*pos..content_end)
        .ok_or_else(|| GitError::Protocol {
            message: "pack inflate position out of bounds".to_owned(),
        })?;
    let mut decompressor = Decompress::new(true);
    let mut out = vec![0_u8; expected_len.clamp(64, INITIAL_INFLATE_CAP)];
    let mut total_out = 0_usize;

    loop {
        let done = inflate_step(
            &mut decompressor,
            input,
            &mut out,
            &mut total_out,
            expected_len,
        )?;
        if done {
            break;
        }
    }

    let consumed = usize::try_from(decompressor.total_in()).map_err(|err| GitError::Protocol {
        message: format!("inflate consumed length overflow: {err}"),
    })?;
    *pos += consumed;
    out.truncate(total_out);
    (out.len() == expected_len)
        .then_some(out)
        .ok_or_else(|| GitError::Protocol {
            message: format!("PACK object length mismatch: expected {expected_len}"),
        })
}

fn inflate_step(
    decompressor: &mut Decompress,
    input: &[u8],
    out: &mut Vec<u8>,
    total_out: &mut usize,
    expected_len: usize,
) -> Result<bool, GitError> {
    let in_pos = usize::try_from(decompressor.total_in()).map_err(|err| GitError::Protocol {
        message: format!("inflate input offset overflow: {err}"),
    })?;
    let remaining_in = input.get(in_pos..).unwrap_or(&[]);
    if *total_out == out.len() {
        let next_cap = out
            .len()
            .saturating_add(INITIAL_INFLATE_CAP)
            .min(expected_len.saturating_add(64));
        if next_cap <= out.len() {
            return Err(GitError::Protocol {
                message: format!("inflated object exceeds declared length {expected_len}"),
            });
        }
        out.resize(next_cap, 0);
    }
    let target_slice = out
        .get_mut(*total_out..)
        .ok_or_else(|| GitError::Protocol {
            message: "inflate output slice out of bounds".to_owned(),
        })?;
    let status = decompressor
        .decompress(remaining_in, target_slice, FlushDecompress::None)
        .map_err(|err| GitError::Protocol {
            message: format!("zlib inflate failed: {err}"),
        })?;
    *total_out = usize::try_from(decompressor.total_out()).map_err(|err| GitError::Protocol {
        message: format!("inflate output length overflow: {err}"),
    })?;
    match status {
        InflateStatus::StreamEnd => Ok(true),
        InflateStatus::Ok | InflateStatus::BufError if remaining_in.is_empty() => {
            Err(GitError::Protocol {
                message: "truncated zlib stream in PACK".to_owned(),
            })
        }
        InflateStatus::Ok | InflateStatus::BufError => Ok(false),
    }
}

fn apply_git_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, GitError> {
    let mut pos = 0_usize;
    let base_len = read_delta_varint(delta, &mut pos)?;
    if base_len != base.len() {
        return Err(GitError::Protocol {
            message: format!(
                "delta base size mismatch: expected {base_len}, got {}",
                base.len()
            ),
        });
    }
    let result_len = read_delta_varint(delta, &mut pos)?;
    if result_len > MAX_PACK_OBJECT_BYTES {
        return Err(GitError::Protocol {
            message: format!("delta result too large: {result_len} bytes"),
        });
    }
    let mut out = Vec::with_capacity(result_len.min(INITIAL_INFLATE_CAP));

    while pos < delta.len() {
        let cmd = next_byte(delta, delta.len(), &mut pos)?;
        apply_delta_opcode(base, delta, &mut pos, cmd, &mut out, result_len)?;
    }
    (out.len() == result_len)
        .then_some(out)
        .ok_or_else(|| GitError::Protocol {
            message: format!("delta result size mismatch: expected {result_len}"),
        })
}

fn apply_delta_opcode(
    base: &[u8],
    delta: &[u8],
    pos: &mut usize,
    cmd: u8,
    out: &mut Vec<u8>,
    result_len: usize,
) -> Result<(), GitError> {
    if (cmd & 0x80) != 0 {
        let (copy_offset, copy_size) = read_delta_copy_params(delta, pos, cmd)?;
        let copy_end = copy_offset
            .checked_add(copy_size)
            .ok_or_else(|| GitError::Protocol {
                message: "delta copy range overflow".to_owned(),
            })?;
        let slice = base
            .get(copy_offset..copy_end)
            .ok_or_else(|| GitError::Protocol {
                message: "delta copy range out of base bounds".to_owned(),
            })?;
        append_bounded(out, slice, result_len)
    } else if cmd > 0 {
        let len = usize::from(cmd);
        let literal_end = pos.checked_add(len).ok_or_else(|| GitError::Protocol {
            message: "delta literal range overflow".to_owned(),
        })?;
        let literal = delta
            .get(*pos..literal_end)
            .ok_or_else(|| GitError::Protocol {
                message: "delta literal range out of bounds".to_owned(),
            })?;
        *pos = literal_end;
        append_bounded(out, literal, result_len)
    } else {
        Err(GitError::Protocol {
            message: "invalid 0x00 delta opcode".to_owned(),
        })
    }
}

fn append_bounded(out: &mut Vec<u8>, chunk: &[u8], max_len: usize) -> Result<(), GitError> {
    let next_len = out
        .len()
        .checked_add(chunk.len())
        .filter(|&len| len <= max_len)
        .ok_or_else(|| GitError::Protocol {
            message: format!("delta output exceeded declared size {max_len}"),
        })?;
    let _ = next_len;
    out.extend_from_slice(chunk);
    Ok(())
}

fn read_delta_varint(buf: &[u8], pos: &mut usize) -> Result<usize, GitError> {
    let mut size = 0_usize;
    let mut shift = 0_u32;
    loop {
        let byte = next_byte(buf, buf.len(), pos)?;
        let part =
            usize::from(byte & 0x7f)
                .checked_shl(shift)
                .ok_or_else(|| GitError::Protocol {
                    message: "delta varint overflow".to_owned(),
                })?;
        size |= part;
        if (byte & 0x80) == 0 {
            return Ok(size);
        }
        shift += 7;
    }
}

fn read_delta_copy_params(
    buf: &[u8],
    pos: &mut usize,
    cmd: u8,
) -> Result<(usize, usize), GitError> {
    let mut offset = 0_usize;
    for bit in 0_u32..4 {
        if (cmd & (1 << bit)) != 0 {
            let b = next_byte(buf, buf.len(), pos)?;
            offset |= usize::from(b) << (bit * 8);
        }
    }
    let mut size = 0_usize;
    for bit in 0_u32..3 {
        if (cmd & (1 << (bit + 4))) != 0 {
            let b = next_byte(buf, buf.len(), pos)?;
            size |= usize::from(b) << (bit * 8);
        }
    }
    if size == 0 {
        size = 0x10000;
    }
    Ok((offset, size))
}

fn next_byte(buf: &[u8], end: usize, pos: &mut usize) -> Result<u8, GitError> {
    let byte = (*pos < end)
        .then(|| buf.get(*pos).copied())
        .flatten()
        .ok_or_else(|| GitError::Protocol {
            message: "unexpected end of PACK buffer".to_owned(),
        })?;
    *pos += 1;
    Ok(byte)
}
