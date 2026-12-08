//! Pure-Rust parsers for Elden Ring's archive and container formats (no file I/O policy and no
//! image decoding; see [`crate::icons`] and [`crate::names`] for the consumers):
//! - RSA-encrypted `Data0.bhd` / `Data0.bdt` (BHD5) using the public keys already present
//!   in `eldenring.exe` (zero copyrighted keys bundled in this repository)
//! - `00_solo.tpfbhd` / `00_solo.tpfbdt` (BHF4) `MENU_Knowledge_XXXXX.tpf.dcx` index
//! - `DCX` (`DFLT` zlib, or `KRAK` through a caller-supplied Oodle decompressor) and the `TPF`
//!   texture container
//! - `BND4` binders and `FMG` string tables (`item.msgbnd`: `GoodsName`, `WeaponName`).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Seek, SeekFrom};

use aes::Aes128;
use aes::cipher::{BlockDecrypt, KeyInit};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use flate2::read::ZlibDecoder;
use num_bigint::BigUint;

const PEM_BEGIN: &[u8] = b"-----BEGIN RSA PUBLIC KEY-----";
const PEM_END: &[u8] = b"-----END RSA PUBLIC KEY-----";
/// Largest archive entry (a `Data0` file or a `00_solo` icon) read into memory in one piece.
pub const MAX_ENTRY_BYTES: usize = 16 * 1024 * 1024;
const MAX_DCX_UNCOMPRESSED_BYTES: usize = 16 * 1024 * 1024;
/// `Data0.bhd` is RSA-encrypted in blocks the size of the 2048-bit modulus.
const RSA_BLOCK_BYTES: usize = 256;
/// A decrypted block without its leading zero byte.
const RSA_PLAIN_BYTES: usize = RSA_BLOCK_BYTES - 1;
/// Size of one file header in a BHD5 bucket.
const BHD5_FILE_HEADER_BYTES: usize = 40;
/// A `DCX` header up to and including the `DCA` section header.
const DCX_HEADER_BYTES: usize = 76;
/// Upper bound on the ids one FMG group spans; bounds the loop over a group's strings.
const MAX_FMG_GROUP_SPAN: usize = 1_000_000;

// Binder (`BND4` / `BHF4`) format flags, in the bit order after un-reversing the format byte.
const BINDER_HAS_IDS: u8 = 0x02;
/// Either of the two name flags means each entry has a name offset.
const BINDER_HAS_NAMES: u8 = 0x0C;
const BINDER_LONG_OFFSETS: u8 = 0x10;
const BINDER_HAS_UNCOMPRESSED_SIZE: u8 = 0x20;

/// Textbook RSA public key extracted from `eldenring.exe` for `Data0.bhd` header decryption.
#[derive(Debug, Clone)]
pub struct RsaPublicKey {
    n: BigUint,
    e: BigUint,
}

/// Entry metadata inside a decrypted BHD5 archive header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bhd5Entry {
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
    pub name: String,
    pub data: &'a [u8],
}

/// One row of a binder's entry table: where its data is (in the binder itself for `BND4`, in
/// the paired data file for `BHF4`).
struct BinderEntry {
    name: String,
    data_offset: usize,
    size: usize,
}

/// Parsed DCX wrapper payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DcxPayload<'a> {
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
fn bhd5_hash64(path: &str) -> u64 {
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
fn parse_rsa_pkcs1_pem(body: &[u8]) -> Result<RsaPublicKey, String> {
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
    let Some((first_block, rest)) = raw.as_chunks::<RSA_BLOCK_BYTES>().0.split_first() else {
        return Err("BHD5 file too short".to_string());
    };

    let matched = keys.iter().find_map(|key| {
        let dec = decrypt_rsa_block(first_block, key).ok()?;
        dec.starts_with(b"BHD5").then_some((key, dec))
    });
    let (key, first_dec) =
        matched.ok_or_else(|| format!("none of {} RSA keys decrypted BHD5 header", keys.len()))?;

    let mut out = Vec::with_capacity((1 + rest.len()) * RSA_PLAIN_BYTES);
    out.extend_from_slice(&first_dec);
    for block in rest {
        out.extend_from_slice(&decrypt_rsa_block(block, key)?);
    }
    Ok(out)
}

fn decrypt_rsa_block(
    block: &[u8; RSA_BLOCK_BYTES],
    key: &RsaPublicKey,
) -> Result<[u8; RSA_PLAIN_BYTES], String> {
    let bytes = BigUint::from_bytes_be(block)
        .modpow(&key.e, &key.n)
        .to_bytes_be();
    if bytes.len() > RSA_BLOCK_BYTES {
        return Err(format!(
            "RSA decrypted block exceeded {RSA_BLOCK_BYTES} bytes"
        ));
    }
    let mut full = [0u8; RSA_BLOCK_BYTES];
    full[RSA_BLOCK_BYTES - bytes.len()..].copy_from_slice(&bytes);
    let mut out = [0u8; RSA_PLAIN_BYTES];
    out.copy_from_slice(&full[1..]);
    Ok(out)
}

impl Bhd5Archive {
    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        if data.len() < 28 || &data[..4] != b"BHD5" {
            return Err("invalid BHD5 magic or header size".to_string());
        }
        let bucket_count = u32_le(&data, 16)?;
        let buckets_offset = u32_le(&data, 20)? as usize;
        if buckets_offset + bucket_count as usize * 8 > data.len() {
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
        self.search_bucket((target % self.bucket_count as u64) as u32, target)
    }

    fn search_bucket(&self, bucket: u32, target_hash: u64) -> Option<Bhd5Entry> {
        let boff = self.buckets_offset + (bucket as usize) * 8;
        let count = u32_le(&self.data, boff).ok()? as usize;
        let headers_off = u32_le(&self.data, boff + 4).ok()? as usize;
        for i in 0..count {
            let hoff = headers_off + i * BHD5_FILE_HEADER_BYTES;
            if u64_le(&self.data, hoff).ok()? == target_hash {
                return Some(Bhd5Entry {
                    padded_size: u32_le(&self.data, hoff + 8).ok()?,
                    unpadded_size: u32_le(&self.data, hoff + 12).ok()?,
                    file_offset: u64_le(&self.data, hoff + 16).ok()?,
                    aes_offset: u64_le(&self.data, hoff + 32).ok()?,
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
        if padded > MAX_ENTRY_BYTES {
            return Err(format!(
                "BHD5 entry too large to buffer ({padded} bytes > {MAX_ENTRY_BYTES})"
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
            let cipher = Aes128::new(&bytes_at::<16>(&self.data, aes_off)?.into());
            let range_count = u32_le(&self.data, aes_off + 16)? as usize;

            for r in 0..range_count {
                let roff = aes_off + 20 + r * 16;
                let start = i64_le(&self.data, roff)?;
                let end = i64_le(&self.data, roff + 8)?;
                if start < 0 || end <= start {
                    continue;
                }
                let s = start as usize;
                let e = end as usize;
                if e > buf.len() || !(e - s).is_multiple_of(16) {
                    return Err(format!(
                        "invalid AES range [{s}..{e}) for {padded}-byte entry"
                    ));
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
    Ok(parse_binder_entries(bhf4, b"BHF4")?
        .into_iter()
        .filter_map(|entry| {
            let solo = SoloEntry {
                data_offset: entry.data_offset as u64,
                size: entry.size,
            };
            Some((parse_knowledge_icon_id(&entry.name)?, solo))
        })
        .collect())
}

/// Parses a FromSoftware `BND4` container (such as `item.msgbnd` after outer DCX decompression)
/// into its embedded entries with `(name, data)`.
pub fn parse_bnd4(data: &[u8]) -> Result<Vec<Bnd4Entry<'_>>, String> {
    parse_binder_entries(data, b"BND4")?
        .into_iter()
        .map(|entry| {
            let slice = data
                .get(entry.data_offset..)
                .and_then(|rest| rest.get(..entry.size))
                .ok_or_else(|| "BND4 entry data out of bounds".to_string())?;
            Ok(Bnd4Entry {
                name: entry.name,
                data: slice,
            })
        })
        .collect()
}

/// Parses the header and entry table that `BND4` binders and `BHF4` binder headers share.
fn parse_binder_entries(data: &[u8], magic: &[u8; 4]) -> Result<Vec<BinderEntry>, String> {
    let kind = String::from_utf8_lossy(magic);
    if data.len() < 64 || !data.starts_with(magic) {
        return Err(format!("invalid {kind} header"));
    }
    if data[9] != 0 {
        return Err(format!("big-endian {kind} is not supported"));
    }
    // Stored inverted: 1 (as in Elden Ring's files) means the format byte is bit-reversed.
    let bit_big_endian = data[10] == 0;
    let file_count = u32_le(data, 12)? as usize;
    let header_size = u64_le(data, 16)? as usize;
    let entry_size = u64_le(data, 32)? as usize;
    let unicode = data[48] != 0;
    let raw_format = data[49];

    // An entry is flags (4), -1 (4), compressed size (8), [uncompressed size (8)], data offset
    // (4 or 8), [id (4)], [name offset (4)]. Returns the data offset's position and width, the
    // name offset's position, and the entry size.
    let layout = |format: u8| {
        let has = |flag: u8| format & flag != 0;
        let offset_at = if has(BINDER_HAS_UNCOMPRESSED_SIZE) {
            24
        } else {
            16
        };
        let long_offsets = has(BINDER_LONG_OFFSETS);
        let name_at =
            offset_at + if long_offsets { 8 } else { 4 } + 4 * usize::from(has(BINDER_HAS_IDS));
        let names = has(BINDER_HAS_NAMES);
        (
            offset_at,
            long_offsets,
            names.then_some(name_at),
            name_at + 4 * usize::from(names),
        )
    };
    let primary_fmt = if bit_big_endian {
        raw_format
    } else {
        raw_format.reverse_bits()
    };
    let (offset_at, long_offsets, name_at, _) = [primary_fmt, primary_fmt.reverse_bits()]
        .into_iter()
        .map(layout)
        .find(|&(.., size)| size == entry_size)
        .ok_or_else(|| {
            format!("unsupported {kind} entry size {entry_size} for format 0x{raw_format:02x}")
        })?;

    // Bounds the entry loop and the allocation by the bytes actually present.
    let table = data
        .get(header_size..)
        .and_then(|rest| rest.get(..file_count * entry_size))
        .ok_or_else(|| format!("{kind} entry table truncated"))?;

    let mut out = Vec::with_capacity(file_count);
    for entry in table.chunks_exact(entry_size) {
        let data_offset = if long_offsets {
            u64_le(entry, offset_at)? as usize
        } else {
            u32_le(entry, offset_at)? as usize
        };
        let name = match name_at {
            Some(at) => read_nul_terminated_string(data, u32_le(entry, at)? as usize, unicode),
            None => String::new(),
        };
        out.push(BinderEntry {
            name,
            data_offset,
            size: u64_le(entry, 8)? as usize,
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
    let group_count = i32_le(data, 12)?;
    if group_count < 0 {
        return Err("negative FMG group count".to_string());
    }
    let string_offsets_off = if wide {
        u64_le(data, 24)? as usize
    } else {
        u32_le(data, 20)? as usize
    };
    // Out of bounds reads as empty, so the first group that needs a string offset fails.
    let string_offsets = data.get(string_offsets_off..).unwrap_or_default();
    let group_entry_size = if wide { 16 } else { 12 };
    let offset_entry_size = if wide { 8 } else { 4 };

    let mut map = BTreeMap::new();
    for g in 0..group_count as usize {
        let goff = min_header + g * group_entry_size;
        let offset_index = i32_le(data, goff)?;
        let first_id = i32_le(data, goff + 4)?;
        let last_id = i32_le(data, goff + 8)?;
        if offset_index < 0 || last_id < first_id {
            continue;
        }
        let span = (last_id as i64 - first_id as i64 + 1) as usize;
        if span > MAX_FMG_GROUP_SPAN {
            return Err("FMG group span out of bounds".to_string());
        }

        for j in 0..span {
            let soff_pos = (offset_index as usize + j) * offset_entry_size;
            let str_off = if wide {
                u64_le(string_offsets, soff_pos)? as usize
            } else {
                u32_le(string_offsets, soff_pos)? as usize
            };
            if str_off == 0 {
                continue;
            }
            let raw_text = read_nul_terminated_string(data, str_off, true);
            let text = raw_text.trim();
            if !text.is_empty() && !text.eq_ignore_ascii_case("%null%") {
                map.insert(first_id + j as i32, text.to_string());
            }
        }
    }

    Ok(map)
}

/// Extracts the numeric `icon_id` from a `00_Solo\MENU_Knowledge_XXXXX.tpf.dcx` entry name.
fn parse_knowledge_icon_id(name: &str) -> Option<u16> {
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

/// Reads a NUL-terminated UTF-16LE (`utf16`) or UTF-8 string at `offset`, up to the end of
/// `buf` if unterminated; empty when `offset` is past the end.
fn read_nul_terminated_string(buf: &[u8], offset: usize, utf16: bool) -> String {
    let bytes = buf.get(offset..).unwrap_or_default();
    if utf16 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&unit| u16::from_le_bytes(unit))
            .take_while(|&unit| unit != 0)
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }
}

/// Parses FromSoftware `DCX` framing into either a raw buffer, `DFLT` zlib slice, or `KRAK` Oodle slice.
fn parse_dcx(data: &[u8]) -> Result<DcxPayload<'_>, String> {
    if !data.starts_with(b"DCX\0") {
        return Ok(DcxPayload::Raw(data));
    }
    if data.len() < DCX_HEADER_BYTES {
        return Err("DCX buffer too short".to_string());
    }
    let dcs_off = u32_be(data, 8)? as usize;
    let dcp_off = u32_be(data, 12)? as usize;
    let dca_off = u32_be(data, 16)? as usize;

    if bytes_at(data, dcs_off) != Ok(*b"DCS\0")
        || bytes_at(data, dcp_off) != Ok(*b"DCP\0")
        || bytes_at(data, dca_off) != Ok(*b"DCA\0")
    {
        return Err("invalid DCX section tags".to_string());
    }

    let uncompressed_size = u32_be(data, dcs_off + 4)? as usize;
    let compressed_size = u32_be(data, dcs_off + 8)? as usize;
    if uncompressed_size == 0 || uncompressed_size > MAX_DCX_UNCOMPRESSED_BYTES {
        return Err(format!(
            "DCX uncompressed size out of bounds ({uncompressed_size})"
        ));
    }

    let codec = bytes_at::<4>(data, dcp_off + 4)?;
    let payload_start = dca_off + u32_be(data, dca_off + 4)? as usize;
    let compressed = data
        .get(payload_start..payload_start + compressed_size)
        .ok_or_else(|| "DCX compressed payload out of bounds".to_string())?;

    match &codec {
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
fn decompress_dcx_deflate(compressed: &[u8], expected_size: usize) -> Result<Vec<u8>, String> {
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

/// Unwraps a `DCX` container: input without `DCX` framing is returned as is, `DFLT` is inflated
/// here, and a `KRAK` payload is handed to `kraken(compressed, uncompressed_size)`.
pub fn decompress_dcx<'a>(
    raw: &'a [u8],
    kraken: impl FnOnce(&[u8], usize) -> Result<Vec<u8>, String>,
) -> Result<Cow<'a, [u8]>, String> {
    Ok(match parse_dcx(raw)? {
        DcxPayload::Raw(slice) => Cow::Borrowed(slice),
        DcxPayload::Deflate {
            uncompressed_size,
            compressed,
        } => Cow::Owned(decompress_dcx_deflate(compressed, uncompressed_size)?),
        DcxPayload::Kraken {
            uncompressed_size,
            compressed,
        } => Cow::Owned(kraken(compressed, uncompressed_size)?),
    })
}

/// Extracts the primary DDS payload from an uncompressed PC `TPF\0` texture package.
pub fn extract_tpf_dds(tpf: &[u8]) -> Result<&[u8], String> {
    if tpf.len() < 36 || &tpf[..4] != b"TPF\0" {
        return Err("invalid TPF header".to_string());
    }
    let tex_count = u32_le(tpf, 8)?;
    let platform = tpf[12];
    if tex_count == 0 {
        return Err("TPF contains no textures".to_string());
    }
    if platform != 0 {
        return Err(format!("unsupported non-PC TPF platform {platform}"));
    }

    let file_offset = u32_le(tpf, 16)? as usize;
    let file_size = u32_le(tpf, 20)? as usize;
    let slice = tpf
        .get(file_offset..file_offset + file_size)
        .ok_or_else(|| "TPF texture slice out of bounds".to_string())?;
    if slice.len() < 128 || &slice[..4] != b"DDS " {
        return Err("TPF payload does not start with DDS magic".to_string());
    }
    Ok(slice)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The `N` bytes at `off`, or an error when they are not all inside `buf`.
fn bytes_at<const N: usize>(buf: &[u8], off: usize) -> Result<[u8; N], String> {
    buf.get(off..)
        .and_then(|rest| rest.first_chunk::<N>())
        .copied()
        .ok_or_else(|| format!("{N}-byte read out of bounds at {off}"))
}

fn i32_le(buf: &[u8], off: usize) -> Result<i32, String> {
    bytes_at(buf, off).map(i32::from_le_bytes)
}

fn u32_le(buf: &[u8], off: usize) -> Result<u32, String> {
    bytes_at(buf, off).map(u32::from_le_bytes)
}

fn u64_le(buf: &[u8], off: usize) -> Result<u64, String> {
    bytes_at(buf, off).map(u64::from_le_bytes)
}

fn i64_le(buf: &[u8], off: usize) -> Result<i64, String> {
    bytes_at(buf, off).map(i64::from_le_bytes)
}

fn u32_be(buf: &[u8], off: usize) -> Result<u32, String> {
    bytes_at(buf, off).map(u32::from_be_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncrypt;
    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use std::io::{Cursor, Write};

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
    fn bhd5_hash64_matches_hashes_in_the_game_archive() {
        // Both hashes were found in the bucket table of a decrypted Elden Ring `Data0.bhd`,
        // looked up with an independent implementation of the hash.
        assert_eq!(
            bhd5_hash64("/menu/low/00_solo.tpfbhd"),
            0xd690_e7d4_eca7_9e3a
        );
        assert_eq!(
            bhd5_hash64("/msg/engus/item.msgbnd.dcx"),
            0xe76f_70e7_b171_07af
        );
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn bhd5_find_entry_searches_the_bucket_of_the_hash() {
        // With 7 buckets these land in buckets 0, 2, 3, 2 and 4: one bucket holds two entries
        // and some are empty, as in the game's index.
        const BUCKETS: usize = 7;
        let paths = [
            "/menu/low/00_solo.tpfbhd",
            "/menu/low/00_solo.tpfbdt",
            "/msg/engus/item.msgbnd.dcx",
            "/msg/engus/item_dlc01.msgbnd.dcx",
            "/msg/engus/item_dlc02.msgbnd.dcx",
        ];
        let mut buckets = vec![Vec::new(); BUCKETS];
        for (i, path) in paths.iter().enumerate() {
            buckets[(bhd5_hash64(path) % BUCKETS as u64) as usize].push(i);
        }
        assert_eq!(buckets.iter().filter(|b| !b.is_empty()).count(), 4);

        // Header, bucket table, then each bucket's 40-byte entry headers in bucket order.
        let buckets_off = 32usize;
        let mut bhd = vec![0u8; buckets_off];
        bhd[0..4].copy_from_slice(b"BHD5");
        bhd[16..20].copy_from_slice(&(BUCKETS as u32).to_le_bytes());
        bhd[20..24].copy_from_slice(&(buckets_off as u32).to_le_bytes());
        let mut headers_off = buckets_off + BUCKETS * 8;
        for bucket in &buckets {
            bhd.extend_from_slice(&(bucket.len() as u32).to_le_bytes());
            bhd.extend_from_slice(&(headers_off as u32).to_le_bytes());
            headers_off += bucket.len() * 40;
        }
        for &i in buckets.iter().flatten() {
            let mut header = [0u8; 40];
            header[0..8].copy_from_slice(&bhd5_hash64(paths[i]).to_le_bytes());
            header[8..12].copy_from_slice(&(16 * (i as u32 + 1)).to_le_bytes());
            header[16..24].copy_from_slice(&(1000 * i as u64).to_le_bytes());
            bhd.extend_from_slice(&header);
        }

        let archive = Bhd5Archive::parse(bhd).expect("BHD5 should parse");
        for (i, path) in paths.iter().enumerate() {
            let entry = archive.find_entry(path).expect("entry should be found");
            assert_eq!(entry.file_offset, 1000 * i as u64, "{path}");
            assert_eq!(entry.padded_size, 16 * (i as u32 + 1), "{path}");
        }
        assert_eq!(archive.find_entry("/menu/hi/00_solo.tpfbhd"), None);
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
        // The header bytes of the game's `00_solo.tpfbhd`: format byte stored bit-reversed,
        // 0x74 -> 0x2E (uncompressed size, 32-bit offsets, ids, names).
        bhf4[10] = 1;
        bhf4[48] = 1; // unicode = true
        bhf4[49] = 0x74;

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
        e0[28..32].copy_from_slice(&7i32.to_le_bytes()); // id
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
        bhd[headers_off + 32..headers_off + 40].copy_from_slice(&(aes_off as u64).to_le_bytes());
        // AES table
        bhd[aes_off..aes_off + 16].copy_from_slice(&aes_key);
        bhd[aes_off + 16..aes_off + 20].copy_from_slice(&1u32.to_le_bytes());
        bhd[aes_off + 20..aes_off + 28].copy_from_slice(&0i64.to_le_bytes());
        bhd[aes_off + 28..aes_off + 36].copy_from_slice(&32i64.to_le_bytes());

        // An AES range table cut short is an error, not a partial decryption.
        let truncated =
            Bhd5Archive::parse(bhd[..bhd.len() - 4].to_vec()).expect("BHD5 should parse");
        let entry = truncated
            .find_entry(target_path)
            .expect("entry should be found");
        assert!(
            truncated
                .read_entry(&mut Cursor::new(encrypted_bdt.clone()), &entry)
                .is_err()
        );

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
    fn extract_rsa_keys_finds_the_matching_key_and_decrypts_every_block() {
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

        fn pem(n: &BigUint, e: &BigUint) -> String {
            let n_der = der_int(&n.to_bytes_be());
            let e_der = der_int(&e.to_bytes_be());
            let mut seq = vec![0x30];
            seq.extend_from_slice(&der_len(n_der.len() + e_der.len()));
            seq.extend_from_slice(&n_der);
            seq.extend_from_slice(&e_der);
            format!(
                "-----BEGIN RSA PUBLIC KEY-----\n{}\n-----END RSA PUBLIC KEY-----",
                BASE64.encode(&seq)
            )
        }

        // A real keypair from two test-only 1024-bit primes (`openssl prime -generate`): the
        // 2048-bit modulus makes each 256-byte ciphertext block a 255-byte plaintext block.
        let p = BigUint::parse_bytes(
            b"FF62A069196AAD94DD0806F8E0003BA0FF30C6789EDF3CFB52BB3C64C6C0A738\
              B328A11CF2680803793589A839C3DDC2F5AFBB5BEF3673422492533D6C37D1BE\
              D9B3174BBE6528F2255AAC963E82275F66B43703496290F5ADFE0F72CBB3367F\
              98C14327C4CFF3B9077956FA00DD7ED2DF250C5F85315FCE44E9BC4204778CE9",
            16,
        )
        .expect("p");
        let q = BigUint::parse_bytes(
            b"D5811DE781EA8D44E806A3F8FED8195896B05E75CA0869CA69E6DCF988E9FBFC\
              A7AA229978B28DFB5CB435199016A855CF497CDE6D721615E01C7C0EBB98A381\
              84446E51C233E5D5AA1E76D82B573098A934A92616810F8589A84E585776CF8C\
              803296503F20AAB782393E523F210F3ACF59BEF40AB497D966AD8031DF5EA933",
            16,
        )
        .expect("q");
        let n = &p * &q;
        let e = BigUint::from(65537u32);
        let d = e
            .modinv(&((&p - 1u32) * (&q - 1u32)))
            .expect("e is coprime to (p-1)(q-1)");

        // Two plaintext blocks, signed with the private exponent as FromSoftware does. The second
        // starts with zero bytes, so its decrypted integer is shorter than a block.
        let mut plaintext: Vec<u8> = (0..2 * 255).map(|i| (i * 7 + 3) as u8).collect();
        plaintext[..4].copy_from_slice(b"BHD5");
        plaintext[255..258].fill(0);
        let mut ciphertext = Vec::new();
        for block in plaintext.chunks(255) {
            let c = BigUint::from_bytes_be(block).modpow(&d, &n).to_bytes_be();
            ciphertext.resize(ciphertext.len() + 256 - c.len(), 0);
            ciphertext.extend_from_slice(&c);
        }

        // A key that does not decrypt the header comes first; the right one straddles the
        // 256 KiB streaming read boundary.
        let mut stream = pem(&n, &BigUint::from(3u32)).into_bytes();
        stream.resize(256 * 1024 - 16, 0);
        stream.extend_from_slice(pem(&n, &e).as_bytes());
        stream.extend_from_slice(&[0u8; 64]);

        let keys =
            extract_rsa_keys_from_reader(Cursor::new(stream)).expect("PEM scan should succeed");
        assert_eq!(keys.len(), 2);
        let decrypted = decrypt_bhd5(&ciphertext, &keys).expect("BHD5 should decrypt");
        assert_eq!(decrypted, plaintext);
        assert!(decrypt_bhd5(&ciphertext, &keys[..1]).is_err());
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
        assert!(er_entries[0].name.ends_with("GoodsName.fmg"));
        assert_eq!(
            parse_fmg(er_entries[0].data).expect("nested FMG"),
            parsed_fmg
        );

        // Truncated/corrupt inputs return Err cleanly instead of panicking.
        assert!(parse_bnd4(&bnd4[..20]).is_err());
        assert!(parse_fmg(&fmg[..10]).is_err());
        // Past the header: an entry table cut short, an entry size no format flags describe, a
        // data range past the end, and a string offset table past the end.
        assert!(parse_bnd4(&bnd4[..header_size + entry_size - 1]).is_err());
        let mut odd_size = bnd4.clone();
        odd_size[32..40].copy_from_slice(&33u64.to_le_bytes());
        assert!(parse_bnd4(&odd_size).is_err());
        assert!(parse_bnd4(&bnd4[..bnd4.len() - 1]).is_err());
        let mut bad_offsets = fmg.clone();
        bad_offsets[24..32].copy_from_slice(&(fmg.len() as u64).to_le_bytes());
        assert!(parse_fmg(&bad_offsets).is_err());
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn read_nul_terminated_string_reads_utf16_and_utf8_to_the_terminator_or_end() {
        let buf = b"xx\x41\x00\x42\x00\x00\x00ab\0cd";
        assert_eq!(read_nul_terminated_string(buf, 2, true), "AB");
        assert_eq!(read_nul_terminated_string(buf, 8, false), "ab");
        assert_eq!(read_nul_terminated_string(buf, 11, false), "cd");
        // An odd trailing byte is not half a UTF-16 unit.
        assert_eq!(read_nul_terminated_string(b"\x41\x00\x42", 0, true), "A");
        assert_eq!(read_nul_terminated_string(buf, buf.len(), false), "");
        assert_eq!(read_nul_terminated_string(buf, buf.len() + 5, true), "");
    }

    /// Wraps `payload` in `DCX` framing with the given codec tag and declared uncompressed size.
    fn build_dcx(codec: &[u8; 4], uncompressed_size: usize, payload: &[u8]) -> Vec<u8> {
        let mut dcx = vec![0u8; 76];
        dcx[0..4].copy_from_slice(b"DCX\0");
        dcx[8..12].copy_from_slice(&24u32.to_be_bytes());
        dcx[12..16].copy_from_slice(&36u32.to_be_bytes());
        dcx[16..20].copy_from_slice(&68u32.to_be_bytes());
        dcx[24..28].copy_from_slice(b"DCS\0");
        dcx[28..32].copy_from_slice(&(uncompressed_size as u32).to_be_bytes());
        dcx[32..36].copy_from_slice(&(payload.len() as u32).to_be_bytes());
        dcx[36..40].copy_from_slice(b"DCP\0");
        dcx[40..44].copy_from_slice(codec);
        dcx[68..72].copy_from_slice(b"DCA\0");
        dcx[72..76].copy_from_slice(&8u32.to_be_bytes());
        dcx.extend_from_slice(payload);
        dcx
    }

    // Bugs caught: 0, False positives: 0
    #[test]
    fn decompress_dcx_borrows_raw_inflates_dflt_and_delegates_krak() {
        let no_kraken = |_: &[u8], _: usize| -> Result<Vec<u8>, String> {
            panic!("Kraken decompressor must only run for KRAK payloads")
        };
        let plain = b"BND4 payload without DCX framing";

        // Input without DCX framing is passed through without a copy.
        let raw = decompress_dcx(plain, no_kraken).expect("raw passthrough");
        assert!(matches!(raw, Cow::Borrowed(_)));
        assert_eq!(&*raw, plain);

        // DFLT is inflated without touching the Kraken decompressor.
        let mut zenc = ZlibEncoder::new(Vec::new(), Compression::fast());
        zenc.write_all(plain).expect("zlib write");
        let deflated = zenc.finish().expect("zlib finish");
        let dflt = build_dcx(b"DFLT", plain.len(), &deflated);
        assert_eq!(&*decompress_dcx(&dflt, no_kraken).expect("DFLT"), plain);

        // KRAK hands the compressed slice and the declared size to the supplied decompressor.
        let krak = build_dcx(b"KRAK", plain.len(), b"kraken-bytes");
        let mut seen = None;
        let out = decompress_dcx(&krak, |compressed, uncompressed_size| {
            seen = Some((compressed.to_vec(), uncompressed_size));
            Ok(plain.to_vec())
        })
        .expect("KRAK");
        assert_eq!(&*out, plain);
        assert_eq!(seen, Some((b"kraken-bytes".to_vec(), plain.len())));

        // A decompressor failure and a malformed container both surface as errors.
        let failed = decompress_dcx(&krak, |_, _| Err("no Oodle".to_string()));
        assert_eq!(failed.unwrap_err(), "no Oodle");
        assert!(decompress_dcx(&krak[..40], no_kraken).is_err());
        assert!(decompress_dcx(&build_dcx(b"ZSTD", 4, b"zzzz"), no_kraken).is_err());
    }
}
