//! Pure-Rust parsers and decoders for Elden Ring's native spell icon archives:
//! - RSA-encrypted `Data0.bhd` / `Data0.bdt` (BHD5) using the public keys already present
//!   in `eldenring.exe` (zero copyrighted keys bundled in this repository)
//! - `00_solo.tpfbhd` / `00_solo.tpfbdt` (BHF4) `MENU_Knowledge_XXXXX.tpf.dcx` index
//! - `DCX` (`DFLT` zlib / `KRAK` Oodle framing), `TPF` container, `DDS` (BC1–BC7/RGBA),
//!   and optional loose `PNG` overrides
//! - Premultiplied-alpha area-average downscaling to icon display resolution.
//! - `BND4` binders and `FMG` string tables (`item.msgbnd` / `GoodsName`).

use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Seek, SeekFrom};

use aes::Aes128;
use aes::cipher::{BlockDecrypt, KeyInit};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::read::ZlibDecoder;
use num_bigint::BigUint;

const PEM_BEGIN: &[u8] = b"-----BEGIN RSA PUBLIC KEY-----";
const PEM_END: &[u8] = b"-----END RSA PUBLIC KEY-----";
const MAX_BHD_ENTRY_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_DCX_UNCOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
const MAX_TEXTURE_DIM: u32 = 4096;

/// Decoded tightly packed `RGBA8` (`width * height * 4`) icon image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedRgba {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Textbook RSA public key extracted from `eldenring.exe` for `Data0.bhd` header decryption.
#[derive(Debug, Clone)]
pub struct RsaPublicKey {
    pub n: BigUint,
    pub e: BigUint,
}

/// Entry metadata inside a decrypted BHD5 archive header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bhd5Entry {
    pub hash: u64,
    pub padded_size: u32,
    pub unpadded_size: u32,
    pub file_offset: u64,
    pub aes_offset: u64,
}

/// Parsed decrypted BHD5 index.
#[derive(Debug, Clone)]
pub struct Bhd5Archive {
    data: Vec<u8>,
    bucket_count: u32,
    buckets_offset: usize,
}

/// Byte slice location of a single `MENU_Knowledge_XXXXX.tpf.dcx` entry inside `00_solo.tpfbdt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoloEntry {
    pub data_offset: u64,
    pub size: usize,
}

/// A single embedded file extracted from a FromSoftware `BND4` archive (e.g. `item.msgbnd`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bnd4Entry<'a> {
    pub id: i32,
    pub name: String,
    pub data: &'a [u8],
}

/// Parsed DCX wrapper payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DcxPayload<'a> {
    Raw(&'a [u8]),
    Deflate {
        uncompressed_size: usize,
        compressed: &'a [u8],
    },
    Kraken {
        uncompressed_size: usize,
        compressed: &'a [u8],
    },
}

/// Computes FromSoftware's 64-bit BHD5 virtual path hash (prime `0x85`).
pub fn bhd5_hash64(path: &str) -> u64 {
    let mut normalized = path.trim().replace('\\', "/").to_ascii_lowercase();
    if !normalized.starts_with('/') {
        normalized.insert(0, '/');
    }
    let mut hash: u64 = 0;
    for b in normalized.bytes() {
        hash = hash.wrapping_mul(0x85).wrapping_add(b as u64);
    }
    hash
}

/// Streams a reader (e.g., `eldenring.exe`) and extracts all PKCS#1 RSA public keys.
pub fn extract_rsa_keys_from_reader<R: Read>(mut reader: R) -> Result<Vec<RsaPublicKey>, String> {
    const CHUNK_SIZE: usize = 256 * 1024;
    const OVERLAP: usize = 2048;

    let mut keys = Vec::new();
    let mut buf = Vec::with_capacity(CHUNK_SIZE + OVERLAP);
    let mut chunk = vec![0u8; CHUNK_SIZE];

    loop {
        let n = reader
            .read(&mut chunk)
            .map_err(|e| format!("failed reading executable for BHD keys: {e}"))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);

        let mut cursor = 0usize;
        while let Some(rel_start) = find_subslice(&buf[cursor..], PEM_BEGIN) {
            let start = cursor + rel_start;
            let after_begin = start + PEM_BEGIN.len();
            if let Some(rel_end) = find_subslice(&buf[after_begin..], PEM_END) {
                let end = after_begin + rel_end;
                if let Ok(key) = parse_rsa_pkcs1_pem(&buf[after_begin..end]) {
                    keys.push(key);
                }
                cursor = end + PEM_END.len();
            } else if buf.len() - after_begin > OVERLAP {
                // Unterminated marker; advance past it so buffer stays bounded.
                cursor = after_begin;
            } else {
                // Keep tail starting at `start` for the next chunk read.
                cursor = start;
                break;
            }
        }

        if cursor == 0 && buf.len() > OVERLAP {
            let drain_to = buf.len() - OVERLAP;
            buf.drain(..drain_to);
        } else if cursor > 0 {
            buf.drain(..cursor);
        }
    }

    Ok(keys)
}

/// Parses the base64 body of a PKCS#1 `RSA PUBLIC KEY` PEM block.
pub fn parse_rsa_pkcs1_pem(body: &[u8]) -> Result<RsaPublicKey, String> {
    let cleaned: Vec<u8> = body
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let der = BASE64
        .decode(&cleaned)
        .map_err(|e| format!("invalid RSA PEM base64: {e}"))?;
    parse_rsa_pkcs1_der(&der)
}

fn parse_rsa_pkcs1_der(der: &[u8]) -> Result<RsaPublicKey, String> {
    let (seq, _) = read_der_tlv(der, 0x30)?;
    let (n_bytes, rest) = read_der_tlv(seq, 0x02)?;
    let (e_bytes, _) = read_der_tlv(rest, 0x02)?;
    let n = BigUint::from_bytes_be(n_bytes);
    let e = BigUint::from_bytes_be(e_bytes);
    if n.bits() < 256 || e == BigUint::ZERO {
        return Err("invalid RSA key parameters".to_string());
    }
    Ok(RsaPublicKey { n, e })
}

fn read_der_tlv(input: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8]), String> {
    let (&tag, rest) = input
        .split_first()
        .ok_or_else(|| "truncated DER element".to_string())?;
    if tag != expected_tag {
        return Err(format!(
            "unexpected DER tag 0x{tag:02x} (expected 0x{expected_tag:02x})"
        ));
    }
    let (&len_byte, mut rest) = rest
        .split_first()
        .ok_or_else(|| "truncated DER length".to_string())?;
    let len = if len_byte < 0x80 {
        len_byte as usize
    } else {
        let nbytes = (len_byte & 0x7f) as usize;
        if nbytes == 0 || nbytes > 4 || rest.len() < nbytes {
            return Err("invalid DER length encoding".to_string());
        }
        let mut v = 0usize;
        for &b in &rest[..nbytes] {
            v = (v << 8) | (b as usize);
        }
        rest = &rest[nbytes..];
        v
    };
    if rest.len() < len {
        return Err("truncated DER payload".to_string());
    }
    Ok((&rest[..len], &rest[len..]))
}

/// Decrypts a BHD5 header file using whichever candidate RSA key produces a `BHD5` magic header.
pub fn decrypt_bhd5(raw: &[u8], keys: &[RsaPublicKey]) -> Result<Vec<u8>, String> {
    if raw.starts_with(b"BHD5") {
        return Ok(raw.to_vec());
    }
    if raw.len() < 256 {
        return Err("BHD5 file too short".to_string());
    }

    let first_block = &raw[..256];
    let matched = keys.iter().find_map(|key| {
        let dec = decrypt_rsa_block_255(first_block, key).ok()?;
        dec.starts_with(b"BHD5").then_some((key, dec))
    });
    let (key, first_dec) = matched
        .ok_or_else(|| format!("none of {} RSA keys decrypted BHD5 header", keys.len()))?;

    let block_count = raw.len() / 256;
    let mut out = Vec::with_capacity(block_count * 255);
    out.extend_from_slice(&first_dec);
    for chunk in raw[256..block_count * 256].as_chunks::<256>().0 {
        let dec = decrypt_rsa_block_255(chunk, key)?;
        out.extend_from_slice(&dec);
    }
    Ok(out)
}

fn decrypt_rsa_block_255(chunk: &[u8], key: &RsaPublicKey) -> Result<[u8; 255], String> {
    let m = BigUint::from_bytes_be(chunk).modpow(&key.e, &key.n);
    let bytes = m.to_bytes_be();
    if bytes.len() > 256 {
        return Err("RSA decrypted block exceeded 256 bytes".to_string());
    }
    let mut full = [0u8; 256];
    full[256 - bytes.len()..].copy_from_slice(&bytes);
    let mut out = [0u8; 255];
    out.copy_from_slice(&full[1..]);
    Ok(out)
}

impl Bhd5Archive {
    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        if data.len() < 28 || &data[..4] != b"BHD5" {
            return Err("invalid BHD5 magic or header size".to_string());
        }
        let bucket_count = read_u32_le(&data, 16)?;
        let buckets_offset = read_u32_le(&data, 20)? as usize;
        let table_bytes = (bucket_count as usize)
            .checked_mul(8)
            .ok_or_else(|| "BHD5 bucket table overflow".to_string())?;
        if buckets_offset
            .checked_add(table_bytes)
            .is_none_or(|end| end > data.len())
        {
            return Err("BHD5 bucket table out of bounds".to_string());
        }
        Ok(Self {
            data,
            bucket_count,
            buckets_offset,
        })
    }

    pub fn find_entry(&self, virtual_path: &str) -> Option<Bhd5Entry> {
        if self.bucket_count == 0 {
            return None;
        }
        let target = bhd5_hash64(virtual_path);
        let primary_bucket = (target % self.bucket_count as u64) as u32;
        if let Some(hit) = self.search_bucket(primary_bucket, target) {
            return Some(hit);
        }
        // Fallback scan in case a modded BHD5 uses non-standard bucket placement.
        for b in 0..self.bucket_count {
            if b == primary_bucket {
                continue;
            }
            if let Some(hit) = self.search_bucket(b, target) {
                return Some(hit);
            }
        }
        None
    }

    fn search_bucket(&self, bucket: u32, target_hash: u64) -> Option<Bhd5Entry> {
        let boff = self.buckets_offset + (bucket as usize) * 8;
        let count = read_u32_le(&self.data, boff).ok()? as usize;
        let headers_off = read_u32_le(&self.data, boff + 4).ok()? as usize;
        for i in 0..count {
            let hoff = headers_off.checked_add(i.checked_mul(40)?)?;
            if hoff.checked_add(40)? > self.data.len() {
                return None;
            }
            let hash = read_u64_le(&self.data, hoff).ok()?;
            if hash == target_hash {
                return Some(Bhd5Entry {
                    hash,
                    padded_size: read_u32_le(&self.data, hoff + 8).ok()?,
                    unpadded_size: read_u32_le(&self.data, hoff + 12).ok()?,
                    file_offset: read_u64_le(&self.data, hoff + 16).ok()?,
                    aes_offset: read_u64_le(&self.data, hoff + 32).ok()?,
                });
            }
        }
        None
    }

    /// Reads and (if needed) AES-128-ECB decrypts a bounded entry from the paired `.bdt` stream.
    pub fn read_entry<R: Read + Seek>(
        &self,
        bdt: &mut R,
        entry: &Bhd5Entry,
    ) -> Result<Vec<u8>, String> {
        let padded = entry.padded_size as usize;
        if padded > MAX_BHD_ENTRY_BYTES {
            return Err(format!(
                "BHD5 entry too large to buffer ({padded} bytes > {MAX_BHD_ENTRY_BYTES})"
            ));
        }
        bdt.seek(SeekFrom::Start(entry.file_offset))
            .map_err(|e| format!("BDT seek failed: {e}"))?;
        let mut buf = vec![0u8; padded];
        bdt.read_exact(&mut buf)
            .map_err(|e| format!("BDT read failed: {e}"))?;

        if entry.aes_offset != 0 {
            let aes_off = usize::try_from(entry.aes_offset)
                .map_err(|_| "AES table offset overflow".to_string())?;
            if aes_off
                .checked_add(20)
                .is_none_or(|end| end > self.data.len())
            {
                return Err("AES key table out of bounds".to_string());
            }
            let mut key = [0u8; 16];
            key.copy_from_slice(&self.data[aes_off..aes_off + 16]);
            let range_count = read_u32_le(&self.data, aes_off + 16)? as usize;
            let cipher = Aes128::new(&key.into());

            for r in 0..range_count {
                let roff = aes_off + 20 + r * 16;
                if roff.checked_add(16).is_none_or(|end| end > self.data.len()) {
                    return Err("AES range entry out of bounds".to_string());
                }
                let start = read_i64_le(&self.data, roff)?;
                let end = read_i64_le(&self.data, roff + 8)?;
                if start < 0 || end <= start {
                    continue;
                }
                let s = start as usize;
                let e = end as usize;
                if e > buf.len() || !(e - s).is_multiple_of(16) {
                    return Err(format!("invalid AES range [{s}..{e}) for {padded}-byte entry"));
                }
                for block in buf[s..e].as_chunks_mut::<16>().0 {
                    cipher.decrypt_block(block.into());
                }
            }
        }

        let unpadded = entry.unpadded_size as usize;
        if unpadded > 0 && unpadded < buf.len() {
            buf.truncate(unpadded);
        }
        Ok(buf)
    }
}

/// Parses a `00_solo.tpfbhd` (`BHF4`) header into a map of `icon_id -> SoloEntry`
/// for all `MENU_Knowledge_XXXXX.tpf[.dcx]` spell/item icon entries.
pub fn parse_bhf4_knowledge_index(bhf4: &[u8]) -> Result<HashMap<u16, SoloEntry>, String> {
    if bhf4.len() < 64 || &bhf4[..4] != b"BHF4" {
        return Err("invalid BHF4 header".to_string());
    }
    let file_count = read_u32_le(bhf4, 12)? as usize;
    let header_size = read_u64_le(bhf4, 16)? as usize;
    let entry_size = read_u64_le(bhf4, 32)? as usize;
    let unicode = bhf4[48] != 0;

    if entry_size != 36 {
        return Err(format!("unsupported BHF4 entry size {entry_size}"));
    }

    let mut index = HashMap::new();
    for i in 0..file_count {
        let eoff = header_size
            .checked_add(
                i.checked_mul(entry_size)
                    .ok_or_else(|| "BHF4 offset overflow".to_string())?,
            )
            .ok_or_else(|| "BHF4 offset overflow".to_string())?;
        if eoff.checked_add(36).is_none_or(|end| end > bhf4.len()) {
            return Err("BHF4 entry table truncated".to_string());
        }
        let comp_size = read_u64_le(bhf4, eoff + 8)? as usize;
        let data_offset = read_u32_le(bhf4, eoff + 24)? as u64;
        let name_offset = read_u32_le(bhf4, eoff + 32)? as usize;

        if let Some(name) = read_bhf4_string(bhf4, name_offset, unicode)
            && let Some(icon_id) = parse_knowledge_icon_id(&name)
        {
            index.insert(
                icon_id,
                SoloEntry {
                    data_offset,
                    size: comp_size,
                },
            );
        }
    }

    Ok(index)
}

/// Parses a FromSoftware `BND4` container (such as `item.msgbnd` after outer DCX decompression)
/// into its embedded entries with `(id, name, data)`.
pub fn parse_bnd4(data: &[u8]) -> Result<Vec<Bnd4Entry<'_>>, String> {
    if data.len() < 64 || &data[..4] != b"BND4" {
        return Err("invalid BND4 header".to_string());
    }
    let big_endian = data[9] != 0;
    if big_endian {
        return Err("big-endian BND4 is not supported".to_string());
    }
    // Stored inverted: 1 (as in Elden Ring's files) means the format byte is bit-reversed.
    let bit_big_endian = data[10] == 0;
    let file_count = read_u32_le(data, 12)? as usize;
    let header_size = read_u64_le(data, 16)? as usize;
    let entry_size = read_u64_le(data, 32)? as usize;
    let unicode = data[48] != 0;
    let raw_format = data[49];

    let compute_entry_size = |fmt: u8| -> usize {
        let mut sz = 16usize; // flags (4) + neg1 (4) + compressed_size (8)
        if (fmt & 0x20) != 0 {
            sz += 8; // uncompressed_size
        }
        sz += if (fmt & 0x10) != 0 { 8 } else { 4 }; // data_offset
        if (fmt & 0x02) != 0 {
            sz += 4; // id
        }
        if (fmt & 0x0C) != 0 {
            sz += 4; // name_offset
        }
        sz
    };

    let primary_fmt = if bit_big_endian {
        raw_format
    } else {
        raw_format.reverse_bits()
    };
    let alt_fmt = primary_fmt.reverse_bits();
    let format = if compute_entry_size(primary_fmt) == entry_size {
        primary_fmt
    } else if compute_entry_size(alt_fmt) == entry_size {
        alt_fmt
    } else {
        return Err(format!(
            "unsupported BND4 entry size {entry_size} for format 0x{raw_format:02x}"
        ));
    };

    let has_ids = (format & 0x02) != 0;
    let has_names = (format & 0x0C) != 0;
    let has_long_offsets = (format & 0x10) != 0;
    let has_compression = (format & 0x20) != 0;

    let mut out = Vec::with_capacity(file_count.min(256));
    for i in 0..file_count {
        let mut pos = header_size
            .checked_add(
                i.checked_mul(entry_size)
                    .ok_or_else(|| "BND4 entry offset overflow".to_string())?,
            )
            .ok_or_else(|| "BND4 entry offset overflow".to_string())?;
        if pos
            .checked_add(entry_size)
            .is_none_or(|end| end > data.len())
        {
            return Err("BND4 entry table truncated".to_string());
        }

        // flags (4 bytes) + neg1 (4 bytes)
        pos += 8;
        let comp_size = read_u64_le(data, pos)? as usize;
        pos += 8;
        if has_compression {
            // uncompressed_size (8 bytes)
            pos += 8;
        }
        let data_offset = if has_long_offsets {
            let off = read_u64_le(data, pos)? as usize;
            pos += 8;
            off
        } else {
            let off = read_u32_le(data, pos)? as usize;
            pos += 4;
            off
        };
        let id = if has_ids {
            let v = read_i32_le(data, pos)?;
            pos += 4;
            v
        } else {
            i as i32
        };
        let name = if has_names {
            let name_off = read_u32_le(data, pos)? as usize;
            read_bhf4_string(data, name_off, unicode).unwrap_or_default()
        } else {
            String::new()
        };

        let slice_end = data_offset
            .checked_add(comp_size)
            .ok_or_else(|| "BND4 entry slice overflow".to_string())?;
        let slice = data
            .get(data_offset..slice_end)
            .ok_or_else(|| "BND4 entry data out of bounds".to_string())?;
        out.push(Bnd4Entry {
            id,
            name,
            data: slice,
        });
    }

    Ok(out)
}

/// Parses a FromSoftware `FMG` localization table (v1 32-bit or v2 64-bit little-endian,
/// UTF-16LE strings) into a sorted `id -> text` map, skipping empty and `%null%` placeholders.
pub fn parse_fmg(data: &[u8]) -> Result<BTreeMap<i32, String>, String> {
    if data.len() < 28 {
        return Err("FMG buffer too short".to_string());
    }
    if data[0] != 0 || data[3] != 0 {
        return Err("invalid FMG header markers".to_string());
    }
    let big_endian = data[1] != 0;
    if big_endian {
        return Err("big-endian FMG is not supported".to_string());
    }
    let version = data[2];
    let wide = match version {
        1 => false,
        2 => true,
        other => return Err(format!("unsupported FMG version {other}")),
    };

    let min_header = if wide { 40 } else { 28 };
    if data.len() < min_header {
        return Err("FMG header truncated".to_string());
    }
    let group_count = read_i32_le(data, 12)?;
    let string_count = read_i32_le(data, 16)?;
    if group_count < 0 || string_count < 0 {
        return Err("negative FMG group/string count".to_string());
    }
    let group_count = group_count as usize;
    let string_offsets_off = if wide {
        read_u64_le(data, 24)? as usize
    } else {
        read_u32_le(data, 20)? as usize
    };
    let group_entry_size = if wide { 16usize } else { 12usize };
    let offset_entry_size = if wide { 8usize } else { 4usize };

    let mut map = BTreeMap::new();
    for g in 0..group_count {
        let goff = min_header
            .checked_add(
                g.checked_mul(group_entry_size)
                    .ok_or_else(|| "FMG group offset overflow".to_string())?,
            )
            .ok_or_else(|| "FMG group offset overflow".to_string())?;
        if goff
            .checked_add(group_entry_size)
            .is_none_or(|end| end > data.len())
        {
            return Err("FMG group table truncated".to_string());
        }

        let offset_index = read_i32_le(data, goff)?;
        let first_id = read_i32_le(data, goff + 4)?;
        let last_id = read_i32_le(data, goff + 8)?;
        if offset_index < 0 || last_id < first_id {
            continue;
        }
        let span = (last_id as i64 - first_id as i64 + 1) as usize;
        let base_idx = offset_index as usize;
        let last_off_end = base_idx
            .checked_add(span)
            .and_then(|end| end.checked_mul(offset_entry_size))
            .and_then(|bytes| string_offsets_off.checked_add(bytes));
        if span > 1_000_000 || last_off_end.is_none_or(|end| end > data.len()) {
            return Err("FMG group span out of bounds".to_string());
        }

        for j in 0..span {
            let soff_pos = string_offsets_off
                .checked_add(
                    (base_idx + j)
                        .checked_mul(offset_entry_size)
                        .ok_or_else(|| "FMG string offset index overflow".to_string())?,
                )
                .ok_or_else(|| "FMG string offset position overflow".to_string())?;
            let str_off = if wide {
                read_u64_le(data, soff_pos)? as usize
            } else {
                read_u32_le(data, soff_pos)? as usize
            };
            if str_off == 0 {
                continue;
            }
            if let Some(raw_text) = read_bhf4_string(data, str_off, true) {
                let text = raw_text.trim();
                if !text.is_empty() && !text.eq_ignore_ascii_case("%null%") {
                    map.insert(first_id + j as i32, text.to_string());
                }
            }
        }
    }

    Ok(map)
}

/// Extracts the numeric `icon_id` from a `00_Solo\MENU_Knowledge_XXXXX.tpf.dcx` entry name.
pub fn parse_knowledge_icon_id(name: &str) -> Option<u16> {
    let lower = name.to_ascii_lowercase();
    let idx = lower.find("menu_knowledge_")?;
    let rest = &name[idx + "menu_knowledge_".len()..];
    let digits_len = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits_len == 0 {
        return None;
    }
    let after = &rest[digits_len..];
    if !after.is_empty() && !after.starts_with('.') {
        return None;
    }
    rest[..digits_len].parse::<u16>().ok()
}

fn read_bhf4_string(buf: &[u8], offset: usize, unicode: bool) -> Option<String> {
    if offset >= buf.len() {
        return None;
    }
    if unicode {
        let mut units = Vec::new();
        let mut pos = offset;
        while pos + 1 < buf.len() {
            let u = u16::from_le_bytes([buf[pos], buf[pos + 1]]);
            if u == 0 {
                break;
            }
            units.push(u);
            pos += 2;
        }
        Some(String::from_utf16_lossy(&units))
    } else {
        let end = buf[offset..]
            .iter()
            .position(|&b| b == 0)
            .map(|p| offset + p)
            .unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[offset..end]).into_owned())
    }
}

/// Parses FromSoftware `DCX` framing into either a raw buffer, `DFLT` zlib slice, or `KRAK` Oodle slice.
pub fn parse_dcx(data: &[u8]) -> Result<DcxPayload<'_>, String> {
    if !data.starts_with(b"DCX\0") {
        return Ok(DcxPayload::Raw(data));
    }
    if data.len() < 76 {
        return Err("DCX buffer too short".to_string());
    }
    let dcs_off = read_u32_be(data, 8)? as usize;
    let dcp_off = read_u32_be(data, 12)? as usize;
    let dca_off = read_u32_be(data, 16)? as usize;

    if data.get(dcs_off..dcs_off + 4) != Some(b"DCS\0")
        || data.get(dcp_off..dcp_off + 4) != Some(b"DCP\0")
        || data.get(dca_off..dca_off + 4) != Some(b"DCA\0")
    {
        return Err("invalid DCX section tags".to_string());
    }

    let uncompressed_size = read_u32_be(data, dcs_off + 4)? as usize;
    let compressed_size = read_u32_be(data, dcs_off + 8)? as usize;
    if uncompressed_size == 0 || uncompressed_size > MAX_DCX_UNCOMPRESSED_BYTES {
        return Err(format!(
            "DCX uncompressed size out of bounds ({uncompressed_size})"
        ));
    }

    let codec = data
        .get(dcp_off + 4..dcp_off + 8)
        .ok_or_else(|| "truncated DCX codec".to_string())?;
    let dca_size = read_u32_be(data, dca_off + 4)? as usize;
    let payload_start = dca_off
        .checked_add(dca_size)
        .ok_or_else(|| "DCX payload offset overflow".to_string())?;
    let payload_end = payload_start
        .checked_add(compressed_size)
        .ok_or_else(|| "DCX payload end overflow".to_string())?;
    let compressed = data
        .get(payload_start..payload_end)
        .ok_or_else(|| "DCX compressed payload out of bounds".to_string())?;

    match codec {
        b"DFLT" => Ok(DcxPayload::Deflate {
            uncompressed_size,
            compressed,
        }),
        b"KRAK" => Ok(DcxPayload::Kraken {
            uncompressed_size,
            compressed,
        }),
        other => Err(format!(
            "unsupported DCX codec {:?}",
            String::from_utf8_lossy(other)
        )),
    }
}

/// Decompresses a `DFLT` zlib DCX payload.
pub fn decompress_dcx_deflate(compressed: &[u8], expected_size: usize) -> Result<Vec<u8>, String> {
    let decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::with_capacity(expected_size.min(MAX_DCX_UNCOMPRESSED_BYTES));
    decoder
        .take((MAX_DCX_UNCOMPRESSED_BYTES + 1) as u64)
        .read_to_end(&mut out)
        .map_err(|e| format!("DCX DFLT zlib decode failed: {e}"))?;
    if out.len() > MAX_DCX_UNCOMPRESSED_BYTES {
        return Err("DCX DFLT output exceeded size limit".to_string());
    }
    Ok(out)
}

/// Extracts the primary DDS payload from an uncompressed PC `TPF\0` texture package.
pub fn extract_tpf_dds(tpf: &[u8]) -> Result<&[u8], String> {
    if tpf.len() < 36 || &tpf[..4] != b"TPF\0" {
        return Err("invalid TPF header".to_string());
    }
    let tex_count = read_u32_le(tpf, 8)?;
    let platform = tpf[12];
    if tex_count == 0 {
        return Err("TPF contains no textures".to_string());
    }
    if platform != 0 {
        return Err(format!("unsupported non-PC TPF platform {platform}"));
    }

    let file_offset = read_u32_le(tpf, 16)? as usize;
    let file_size = read_u32_le(tpf, 20)? as usize;
    let end = file_offset
        .checked_add(file_size)
        .ok_or_else(|| "TPF texture slice overflow".to_string())?;
    let slice = tpf
        .get(file_offset..end)
        .ok_or_else(|| "TPF texture slice out of bounds".to_string())?;
    if slice.len() < 128 || &slice[..4] != b"DDS " {
        return Err("TPF payload does not start with DDS magic".to_string());
    }
    Ok(slice)
}

/// Decodes a DDS texture (`BC1`–`BC7`, `RGBA8`, `BGRA8`, etc.) to `RGBA8` and downscales to `max_dim`.
pub fn decode_dds_rgba(dds_bytes: &[u8], max_dim: u32) -> Result<DecodedRgba, String> {
    let mut decoder = dds::Decoder::new(Cursor::new(dds_bytes))
        .map_err(|e| format!("DDS header parse failed: {e}"))?;
    let size = decoder.main_size();
    if size.width == 0
        || size.height == 0
        || size.width > MAX_TEXTURE_DIM
        || size.height > MAX_TEXTURE_DIM
    {
        return Err(format!(
            "DDS dimensions {}x{} out of bounds",
            size.width, size.height
        ));
    }
    let byte_len = (size.width as usize)
        .checked_mul(size.height as usize)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| "DDS pixel buffer overflow".to_string())?;
    let mut rgba = vec![0u8; byte_len];
    let view = dds::ImageViewMut::new(&mut rgba, size, dds::ColorFormat::RGBA_U8)
        .ok_or_else(|| "failed creating DDS image view".to_string())?;
    decoder
        .read_surface(view)
        .map_err(|e| format!("DDS surface decode failed: {e}"))?;
    Ok(downscale_rgba(rgba, size.width, size.height, max_dim))
}

/// Decodes a PNG override image into `RGBA8` and downscales to `max_dim`.
pub fn decode_png_rgba(png_bytes: &[u8], max_dim: u32) -> Result<DecodedRgba, String> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header decode failed: {e}"))?;
    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > MAX_TEXTURE_DIM
        || info.height > MAX_TEXTURE_DIM
    {
        return Err(format!(
            "PNG dimensions {}x{} out of bounds",
            info.width, info.height
        ));
    }
    let mut raw = vec![0u8; reader.output_buffer_size()];
    let out_info = reader
        .next_frame(&mut raw)
        .map_err(|e| format!("PNG frame decode failed: {e}"))?;
    let pixels = &raw[..out_info.buffer_size()];

    let rgba = match out_info.color_type {
        png::ColorType::Rgba => pixels.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((out_info.width * out_info.height * 4) as usize);
            for rgb in pixels.as_chunks::<3>().0 {
                out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((out_info.width * out_info.height * 4) as usize);
            for ga in pixels.as_chunks::<2>().0 {
                out.extend_from_slice(&[ga[0], ga[0], ga[0], ga[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((out_info.width * out_info.height * 4) as usize);
            for &g in pixels {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        other => return Err(format!("unsupported PNG color type {other:?}")),
    };

    Ok(downscale_rgba(rgba, out_info.width, out_info.height, max_dim))
}

/// Area-average downscales an RGBA8 image in premultiplied-alpha space to prevent dark edge fringes.
pub fn downscale_rgba(src: Vec<u8>, src_w: u32, src_h: u32, max_dim: u32) -> DecodedRgba {
    if max_dim == 0 || (src_w <= max_dim && src_h <= max_dim) {
        return DecodedRgba {
            width: src_w,
            height: src_h,
            rgba: src,
        };
    }

    let (dst_w, dst_h) = if src_w >= src_h {
        let h = ((src_h as u64 * max_dim as u64) / src_w as u64).max(1) as u32;
        (max_dim, h)
    } else {
        let w = ((src_w as u64 * max_dim as u64) / src_h as u64).max(1) as u32;
        (w, max_dim)
    };

    let mut dst = vec![0u8; (dst_w * dst_h * 4) as usize];
    for dy in 0..dst_h {
        let y0 = (dy as u64 * src_h as u64 / dst_h as u64) as u32;
        let y1 = (((dy + 1) as u64 * src_h as u64).div_ceil(dst_h as u64) as u32)
            .min(src_h)
            .max(y0 + 1);
        for dx in 0..dst_w {
            let x0 = (dx as u64 * src_w as u64 / dst_w as u64) as u32;
            let x1 = (((dx + 1) as u64 * src_w as u64).div_ceil(dst_w as u64) as u32)
                .min(src_w)
                .max(x0 + 1);

            let mut sum_r: u64 = 0;
            let mut sum_g: u64 = 0;
            let mut sum_b: u64 = 0;
            let mut sum_a: u64 = 0;
            let mut count: u64 = 0;

            for sy in y0..y1 {
                let row = (sy * src_w) as usize;
                for sx in x0..x1 {
                    let i = (row + sx as usize) * 4;
                    let a = src[i + 3] as u64;
                    sum_r += src[i] as u64 * a;
                    sum_g += src[i + 1] as u64 * a;
                    sum_b += src[i + 2] as u64 * a;
                    sum_a += a;
                    count += 1;
                }
            }

            let out_i = ((dy * dst_w + dx) * 4) as usize;
            let avg_a = ((sum_a + count / 2) / count).min(255) as u8;
            if let Some(r) = (sum_r + sum_a / 2).checked_div(sum_a) {
                dst[out_i] = r.min(255) as u8;
                dst[out_i + 1] = ((sum_g + sum_a / 2) / sum_a).min(255) as u8;
                dst[out_i + 2] = ((sum_b + sum_a / 2) / sum_a).min(255) as u8;
                dst[out_i + 3] = avg_a;
            } else {
                dst[out_i..out_i + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }

    DecodedRgba {
        width: dst_w,
        height: dst_h,
        rgba: dst,
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn read_i32_le(buf: &[u8], off: usize) -> Result<i32, String> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("i32_le out of bounds at {off}"))?
        .try_into()
        .map_err(|_| "slice conversion failed".to_string())?;
    Ok(i32::from_le_bytes(bytes))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("u32_le out of bounds at {off}"))?
        .try_into()
        .map_err(|_| "slice conversion failed".to_string())?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, String> {
    let bytes: [u8; 8] = buf
        .get(off..off + 8)
        .ok_or_else(|| format!("u64_le out of bounds at {off}"))?
        .try_into()
        .map_err(|_| "slice conversion failed".to_string())?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_i64_le(buf: &[u8], off: usize) -> Result<i64, String> {
    let bytes: [u8; 8] = buf
        .get(off..off + 8)
        .ok_or_else(|| format!("i64_le out of bounds at {off}"))?
        .try_into()
        .map_err(|_| "slice conversion failed".to_string())?;
    Ok(i64::from_le_bytes(bytes))
}

fn read_u32_be(buf: &[u8], off: usize) -> Result<u32, String> {
    let bytes: [u8; 4] = buf
        .get(off..off + 4)
        .ok_or_else(|| format!("u32_be out of bounds at {off}"))?
        .try_into()
        .map_err(|_| "slice conversion failed".to_string())?;
    Ok(u32::from_be_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::Write;

    // Bugs caught: 0, False positives: 0
    #[test]
    fn bhd5_hash64_normalizes_slashes_case_and_leading_slash() {
        let expected = bhd5_hash64("/menu/low/00_solo.tpfbhd");
        assert_eq!(expected, bhd5_hash64("menu\\LOW\\00_solo.tpfbhd"));
        assert_eq!(expected, bhd5_hash64("  /MENU/Low/00_Solo.TPFBHD "));
        assert_ne!(expected, bhd5_hash64("/menu/hi/00_solo.tpfbhd"));
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parse_knowledge_icon_id_extracts_valid_ids_and_rejects_other_entries() {
        assert_eq!(
            parse_knowledge_icon_id(r"00_Solo\MENU_Knowledge_06000.tpf.dcx"),
            Some(6000)
        );
        assert_eq!(
            parse_knowledge_icon_id("menu_knowledge_18939.tpf"),
            Some(18939)
        );
        assert_eq!(
            parse_knowledge_icon_id(r"00_Solo\MENU_Load_00001.tpf.dcx"),
            None
        );
        assert_eq!(
            parse_knowledge_icon_id(r"00_Solo\MENU_Knowledge_06000_alt.tpf.dcx"),
            None
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn bhf4_index_parses_utf16_entries_and_filters_knowledge_icons() {
        let mut bhf4 = vec![0u8; 64];
        bhf4[0..4].copy_from_slice(b"BHF4");
        bhf4[12..16].copy_from_slice(&2u32.to_le_bytes()); // file_count = 2
        bhf4[16..24].copy_from_slice(&64u64.to_le_bytes()); // header_size = 64
        bhf4[32..40].copy_from_slice(&36u64.to_le_bytes()); // entry_size = 36
        bhf4[48] = 1; // unicode = true

        let names_base = 64 + 2 * 36;
        let name0: Vec<u8> = "00_Solo\\MENU_Knowledge_06042.tpf.dcx\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let name1: Vec<u8> = "00_Solo\\MENU_Load_00001.tpf.dcx\0"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();

        // Entry 0 (spell icon)
        let mut e0 = [0u8; 36];
        e0[8..16].copy_from_slice(&12345u64.to_le_bytes());
        e0[24..28].copy_from_slice(&98765u32.to_le_bytes());
        e0[32..36].copy_from_slice(&(names_base as u32).to_le_bytes());
        bhf4.extend_from_slice(&e0);

        // Entry 1 (non-icon loading screen)
        let mut e1 = [0u8; 36];
        e1[8..16].copy_from_slice(&555u64.to_le_bytes());
        e1[24..28].copy_from_slice(&111u32.to_le_bytes());
        e1[32..36].copy_from_slice(&((names_base + name0.len()) as u32).to_le_bytes());
        bhf4.extend_from_slice(&e1);

        bhf4.extend_from_slice(&name0);
        bhf4.extend_from_slice(&name1);

        let index = parse_bhf4_knowledge_index(&bhf4).expect("BHF4 should parse");
        assert_eq!(index.len(), 1);
        assert_eq!(
            index.get(&6042),
            Some(&SoloEntry {
                data_offset: 98765,
                size: 12345,
            })
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn bhd5_find_and_aes_decrypt_entry_round_trips() {
        let target_path = "/menu/low/00_solo.tpfbhd";
        let target_hash = bhd5_hash64(target_path);

        let aes_key = [0x11u8; 16];
        let plaintext = b"BHF4_TEST_PAYLOAD_32_BYTES_EXACT"; // 32 bytes
        let mut encrypted_bdt = plaintext.to_vec();
        let cipher = Aes128::new(&aes_key.into());
        for blk in encrypted_bdt.as_chunks_mut::<16>().0 {
            cipher.encrypt_block(blk.into());
        }

        // Build minimal decrypted BHD5 with 1 bucket, 1 entry, 1 AES range [0..32).
        let buckets_off = 32usize;
        let headers_off = buckets_off + 8;
        let aes_off = headers_off + 40;
        let mut bhd = vec![0u8; aes_off + 16 + 4 + 16];
        bhd[0..4].copy_from_slice(b"BHD5");
        bhd[16..20].copy_from_slice(&1u32.to_le_bytes()); // bucket_count = 1
        bhd[20..24].copy_from_slice(&(buckets_off as u32).to_le_bytes());
        // Bucket 0: count=1, headers_off
        bhd[buckets_off..buckets_off + 4].copy_from_slice(&1u32.to_le_bytes());
        bhd[buckets_off + 4..buckets_off + 8].copy_from_slice(&(headers_off as u32).to_le_bytes());
        // Entry 0 (40 bytes)
        bhd[headers_off..headers_off + 8].copy_from_slice(&target_hash.to_le_bytes());
        bhd[headers_off + 8..headers_off + 12].copy_from_slice(&32u32.to_le_bytes()); // padded
        bhd[headers_off + 12..headers_off + 16].copy_from_slice(&28u32.to_le_bytes()); // unpadded
        bhd[headers_off + 16..headers_off + 24].copy_from_slice(&0u64.to_le_bytes()); // file_off
        bhd[headers_off + 32..headers_off + 40]
            .copy_from_slice(&(aes_off as u64).to_le_bytes());
        // AES table
        bhd[aes_off..aes_off + 16].copy_from_slice(&aes_key);
        bhd[aes_off + 16..aes_off + 20].copy_from_slice(&1u32.to_le_bytes());
        bhd[aes_off + 20..aes_off + 28].copy_from_slice(&0i64.to_le_bytes());
        bhd[aes_off + 28..aes_off + 36].copy_from_slice(&32i64.to_le_bytes());

        let archive = Bhd5Archive::parse(bhd).expect("BHD5 should parse");
        let entry = archive
            .find_entry(target_path)
            .expect("entry should be found");
        let decoded = archive
            .read_entry(&mut Cursor::new(encrypted_bdt), &entry)
            .expect("entry should decrypt");
        assert_eq!(decoded, &plaintext[..28]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn dcx_dflt_tpf_and_dds_pipeline_round_trips_with_downscale() {
        // Synthesize a 4x4 RGBA8 DDS texture (2x2 quadrants of solid colors).
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4 {
            for x in 0..4 {
                if x < 2 && y < 2 {
                    pixels.extend_from_slice(&[200, 100, 50, 255]);
                } else {
                    pixels.extend_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        let mut dds_buf = Vec::new();
        let format = dds::Format::R8G8B8A8_UNORM;
        let header = dds::header::Header::new_image(4, 4, format);
        let mut encoder =
            dds::Encoder::new(&mut dds_buf, format, &header).expect("DDS encoder init");
        let view = dds::ImageView::new(&pixels, dds::Size::new(4, 4), dds::ColorFormat::RGBA_U8)
            .expect("valid view");
        encoder.write_surface(view).expect("write DDS");
        encoder.finish().expect("finish DDS");

        // Wrap DDS in a minimal PC TPF container.
        let data_offset = 48u32;
        let mut tpf = vec![0u8; data_offset as usize];
        tpf[0..4].copy_from_slice(b"TPF\0");
        tpf[4..8].copy_from_slice(&(dds_buf.len() as u32).to_le_bytes());
        tpf[8..12].copy_from_slice(&1u32.to_le_bytes());
        tpf[12] = 0; // PC
        tpf[16..20].copy_from_slice(&data_offset.to_le_bytes());
        tpf[20..24].copy_from_slice(&(dds_buf.len() as u32).to_le_bytes());
        tpf.extend_from_slice(&dds_buf);

        // Wrap TPF in DCX DFLT.
        let mut zenc = ZlibEncoder::new(Vec::new(), Compression::fast());
        zenc.write_all(&tpf).expect("zlib write");
        let compressed = zenc.finish().expect("zlib finish");

        let mut dcx = vec![0u8; 76];
        dcx[0..4].copy_from_slice(b"DCX\0");
        dcx[8..12].copy_from_slice(&24u32.to_be_bytes());
        dcx[12..16].copy_from_slice(&36u32.to_be_bytes());
        dcx[16..20].copy_from_slice(&68u32.to_be_bytes());
        dcx[24..28].copy_from_slice(b"DCS\0");
        dcx[28..32].copy_from_slice(&(tpf.len() as u32).to_be_bytes());
        dcx[32..36].copy_from_slice(&(compressed.len() as u32).to_be_bytes());
        dcx[36..40].copy_from_slice(b"DCP\0");
        dcx[40..44].copy_from_slice(b"DFLT");
        dcx[68..72].copy_from_slice(b"DCA\0");
        dcx[72..76].copy_from_slice(&8u32.to_be_bytes());
        dcx.extend_from_slice(&compressed);

        let payload = parse_dcx(&dcx).expect("DCX parse");
        let uncompressed = match payload {
            DcxPayload::Deflate {
                uncompressed_size,
                compressed,
            } => decompress_dcx_deflate(compressed, uncompressed_size).expect("DFLT decompress"),
            other => panic!("expected Deflate, got {other:?}"),
        };
        let extracted_dds = extract_tpf_dds(&uncompressed).expect("TPF extract");
        let decoded = decode_dds_rgba(extracted_dds, 2).expect("DDS decode + downscale");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        // Top-left 2x2 was opaque (200,100,50,255); other quadrants were transparent (0,0,0,0).
        assert_eq!(&decoded.rgba[0..4], &[200, 100, 50, 255]);
        assert_eq!(&decoded.rgba[4..8], &[0, 0, 0, 0]);
        assert_eq!(&decoded.rgba[8..12], &[0, 0, 0, 0]);
        assert_eq!(&decoded.rgba[12..16], &[0, 0, 0, 0]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn extract_rsa_keys_handles_chunk_boundary_and_decrypts_bhd5_block() {
        fn der_len(len: usize) -> Vec<u8> {
            if len < 0x80 {
                vec![len as u8]
            } else if len <= 0xff {
                vec![0x81, len as u8]
            } else {
                vec![0x82, (len >> 8) as u8, (len & 0xff) as u8]
            }
        }
        fn der_int(bytes: &[u8]) -> Vec<u8> {
            let mut v = Vec::new();
            let needs_zero = bytes.first().is_some_and(|&b| b & 0x80 != 0);
            let total = bytes.len() + usize::from(needs_zero);
            v.push(0x02);
            v.extend_from_slice(&der_len(total));
            if needs_zero {
                v.push(0x00);
            }
            v.extend_from_slice(bytes);
            v
        }

        // Build a synthetic 2048-bit modulus n with e = 1 so textbook modpow is identity on < n,
        // exercising DER encoding, chunk-boundary PEM scanning, and 256->255 byte block stripping.
        let mut n_bytes = vec![0x80u8];
        n_bytes.resize(256, 0xff);
        let n_der = der_int(&n_bytes);
        let e_der = der_int(&[0x01]);
        let mut seq = vec![0x30];
        seq.extend_from_slice(&der_len(n_der.len() + e_der.len()));
        seq.extend_from_slice(&n_der);
        seq.extend_from_slice(&e_der);
        let pem = format!(
            "-----BEGIN RSA PUBLIC KEY-----\n{}\n-----END RSA PUBLIC KEY-----",
            BASE64.encode(&seq)
        );

        // Place PEM straddling the 256 KiB streaming read boundary.
        let mut stream = vec![0u8; 256 * 1024 - 16];
        stream.extend_from_slice(pem.as_bytes());
        stream.extend_from_slice(&[0u8; 64]);

        let keys = extract_rsa_keys_from_reader(Cursor::new(stream)).expect("PEM scan should succeed");
        assert_eq!(keys.len(), 1);

        let mut cipher_block = [0u8; 256];
        cipher_block[1..5].copy_from_slice(b"BHD5");
        cipher_block[5] = 0x42;
        let decrypted = decrypt_bhd5(&cipher_block, &keys).expect("BHD5 block should decrypt");
        assert_eq!(decrypted.len(), 255);
        assert_eq!(&decrypted[0..5], b"BHD5\x42");
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn decode_png_rgba_converts_rgb_and_grayscale_alpha_with_downscale() {
        let mut rgb_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut rgb_png, 2, 2);
            enc.set_color(png::ColorType::Rgb);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().expect("png header");
            w.write_image_data(&[
                10, 20, 30, 10, 20, 30,
                10, 20, 30, 10, 20, 30,
            ])
            .expect("png data");
        }
        let dec = decode_png_rgba(&rgb_png, 1).expect("RGB PNG should decode");
        assert_eq!((dec.width, dec.height), (1, 1));
        assert_eq!(dec.rgba, vec![10, 20, 30, 255]);

        let mut ga_png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut ga_png, 1, 1);
            enc.set_color(png::ColorType::GrayscaleAlpha);
            enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().expect("png header");
            w.write_image_data(&[180, 128]).expect("png data");
        }
        let dec_ga = decode_png_rgba(&ga_png, 128).expect("GA PNG should decode");
        assert_eq!((dec_ga.width, dec_ga.height), (1, 1));
        assert_eq!(dec_ga.rgba, vec![180, 180, 180, 128]);
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn parse_bnd4_and_fmg_v2_extract_utf16_names_and_skip_placeholders() {
        // Build a valid FMG v2 (64-bit offsets, little-endian) with 2 groups:
        // Group 0: IDs 1000..=1001 -> "Flask of Crimson Tears", "%null%" (skipped)
        // Group 1: IDs 250..=251  -> "Flask of Wondrous Physick", null offset (skipped)
        let utf16 = |s: &str| -> Vec<u8> {
            s.encode_utf16()
                .chain(std::iter::once(0u16))
                .flat_map(u16::to_le_bytes)
                .collect()
        };
        let s0 = utf16("Flask of Crimson Tears");
        let s1 = utf16("%null%");
        let s2 = utf16("Flask of Wondrous Physick");

        let groups_off = 40usize;
        let offsets_off = groups_off + 2 * 16; // 72
        let strings_off = offsets_off + 4 * 8; // 104
        let s0_off = strings_off;
        let s1_off = s0_off + s0.len();
        let s2_off = s1_off + s1.len();
        let fmg_len = s2_off + s2.len();

        let mut fmg = vec![0u8; offsets_off];
        fmg[2] = 2; // version 2 (wide)
        fmg[4..8].copy_from_slice(&(fmg_len as i32).to_le_bytes());
        fmg[8] = 1;
        fmg[12..16].copy_from_slice(&2i32.to_le_bytes()); // group_count = 2
        fmg[16..20].copy_from_slice(&4i32.to_le_bytes()); // string_count = 4
        fmg[20..24].copy_from_slice(&0xFFi32.to_le_bytes());
        fmg[24..32].copy_from_slice(&(offsets_off as u64).to_le_bytes());

        // Group 0
        fmg[40..44].copy_from_slice(&0i32.to_le_bytes()); // offset_index = 0
        fmg[44..48].copy_from_slice(&1000i32.to_le_bytes()); // first_id = 1000
        fmg[48..52].copy_from_slice(&1001i32.to_le_bytes()); // last_id = 1001
        // Group 1
        fmg[56..60].copy_from_slice(&2i32.to_le_bytes()); // offset_index = 2
        fmg[60..64].copy_from_slice(&250i32.to_le_bytes()); // first_id = 250
        fmg[64..68].copy_from_slice(&251i32.to_le_bytes()); // last_id = 251

        for off in [s0_off as u64, s1_off as u64, s2_off as u64, 0u64] {
            fmg.extend_from_slice(&off.to_le_bytes());
        }
        fmg.extend_from_slice(&s0);
        fmg.extend_from_slice(&s1);
        fmg.extend_from_slice(&s2);

        let parsed_fmg = parse_fmg(&fmg).expect("FMG v2 should parse");
        assert_eq!(parsed_fmg.len(), 2);
        assert_eq!(
            parsed_fmg.get(&1000).map(String::as_str),
            Some("Flask of Crimson Tears")
        );
        assert_eq!(
            parsed_fmg.get(&250).map(String::as_str),
            Some("Flask of Wondrous Physick")
        );
        assert!(!parsed_fmg.contains_key(&1001));
        assert!(!parsed_fmg.contains_key(&251));

        // Wrap that FMG inside a synthetic BND4 container (HasIDs | HasNames1 | HasLongOffsets = 0x16, entry_size = 32).
        let name_bytes = utf16("N:\\GR\\data\\INTERROOT_win64\\msg\\engUS\\GoodsName.fmg");
        let header_size = 64usize;
        let entry_size = 32usize;
        let name_off = header_size + entry_size;
        let data_off = name_off + name_bytes.len();

        let mut bnd4 = vec![0u8; header_size];
        bnd4[0..4].copy_from_slice(b"BND4");
        bnd4[10] = 0; // bit_big_endian = true (header byte is stored inverted)
        bnd4[12..16].copy_from_slice(&1u32.to_le_bytes()); // file_count = 1
        bnd4[16..24].copy_from_slice(&(header_size as u64).to_le_bytes());
        bnd4[32..40].copy_from_slice(&(entry_size as u64).to_le_bytes());
        bnd4[48] = 1; // unicode = true
        bnd4[49] = 0x16; // HasIDs | HasNames1 | HasLongOffsets

        let mut entry = [0u8; 32];
        entry[0] = 0x40;
        entry[4..8].copy_from_slice(&(-1i32).to_le_bytes());
        entry[8..16].copy_from_slice(&(fmg.len() as u64).to_le_bytes());
        entry[16..24].copy_from_slice(&(data_off as u64).to_le_bytes());
        entry[24..28].copy_from_slice(&10i32.to_le_bytes()); // id = 10
        entry[28..32].copy_from_slice(&(name_off as u32).to_le_bytes());
        bnd4.extend_from_slice(&entry);
        bnd4.extend_from_slice(&name_bytes);
        bnd4.extend_from_slice(&fmg);

        let entries = parse_bnd4(&bnd4).expect("BND4 should parse");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, 10);
        assert!(entries[0].name.ends_with("GoodsName.fmg"));
        assert_eq!(parse_fmg(entries[0].data).expect("nested FMG"), parsed_fmg);

        // Also test Elden Ring's real-world BND4 layout: data[10] = 1 (bit_big_endian = false),
        // raw_format = 0x74 -> bit-reversed 0x2E (HasIDs | HasNames1 | HasNames2 | HasCompression),
        // 36-byte entries where u32 data_offset sits at +24, i32 id at +28, u32 name_offset at +32.
        let er_entry_size = 36usize;
        let er_name_off = header_size + er_entry_size;
        let er_data_off = er_name_off + name_bytes.len();
        let mut er_bnd4 = vec![0u8; header_size];
        er_bnd4[0..4].copy_from_slice(b"BND4");
        er_bnd4[10] = 1; // stored inverted -> bit_big_endian = false
        er_bnd4[12..16].copy_from_slice(&1u32.to_le_bytes());
        er_bnd4[16..24].copy_from_slice(&(header_size as u64).to_le_bytes());
        er_bnd4[32..40].copy_from_slice(&(er_entry_size as u64).to_le_bytes());
        er_bnd4[48] = 1; // unicode = true
        er_bnd4[49] = 0x74; // reverse_bits() == 0x2E (36-byte entry, 32-bit offsets + IDs + names + compression)

        let mut er_entry = [0u8; 36];
        er_entry[0] = 0x40;
        er_entry[4..8].copy_from_slice(&(-1i32).to_le_bytes());
        er_entry[8..16].copy_from_slice(&(fmg.len() as u64).to_le_bytes());
        er_entry[16..24].copy_from_slice(&(fmg.len() as u64).to_le_bytes());
        er_entry[24..28].copy_from_slice(&(er_data_off as u32).to_le_bytes());
        er_entry[28..32].copy_from_slice(&10i32.to_le_bytes()); // non-zero file ID (would corrupt u64 offset if unreversed!)
        er_entry[32..36].copy_from_slice(&(er_name_off as u32).to_le_bytes());
        er_bnd4.extend_from_slice(&er_entry);
        er_bnd4.extend_from_slice(&name_bytes);
        er_bnd4.extend_from_slice(&fmg);

        let er_entries = parse_bnd4(&er_bnd4).expect("Elden Ring 0x74 BND4 should parse");
        assert_eq!(er_entries.len(), 1);
        assert_eq!(er_entries[0].id, 10);
        assert!(er_entries[0].name.ends_with("GoodsName.fmg"));
        assert_eq!(parse_fmg(er_entries[0].data).expect("nested FMG"), parsed_fmg);

        // Truncated/corrupt inputs return Err cleanly instead of panicking.
        assert!(parse_bnd4(&bnd4[..20]).is_err());
        assert!(parse_fmg(&fmg[..10]).is_err());
    }
}
