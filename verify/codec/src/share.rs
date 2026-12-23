//! Dual-build integer share-code codec. Same algorithms as
//! `crates/salt-line-sim/src/codec.rs`, written so rustc and Rattle's Rust
//! dialect can both compile it. Decode paths are total: a bad `n` or a read
//! past the end is `None` / `Err`, never a panic.
//!
//! Proof-only marks (`#[never_panics]`, `requires`, ghost fields) live in the
//! Rattle copy `verify/codec/rattle/src/codec.rt`. This file is the rustc
//! half of that pair.

/// Crockford's base32 alphabet: `0`–`9` and the letters but `I`, `L`, `O`,
/// `U`.
pub const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Ones in a row that mean "raw value follows" rather than a unary count.
pub const ESCAPE: u32 = 24;
/// Bits in a raw (escaped) Rice value.
pub const RAW_BITS: u32 = 18;

/// Why base32 text did not read as bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Base32Error {
    /// A character that is not base32 (nor a separator).
    Character,
    /// The bits past the last whole byte are not zero.
    Padding,
}

// ------------------------------------------------------------------ bits

/// Packs bits most significant first.
#[derive(Debug)]
pub struct BitWriter {
    bytes: Vec<u8>,
    used: u32,
}

impl Default for BitWriter {
    fn default() -> Self {
        BitWriter {
            bytes: Vec::new(),
            used: 0,
        }
    }
}

impl BitWriter {
    /// The low `n` bits of `v`. `n > 32` writes nothing.
    pub fn put(&mut self, v: u32, n: u32) {
        if n > 32 {
            return;
        }
        for i in (0..n).rev() {
            if i >= 32 {
                continue;
            }
            if self.used == 0 {
                self.bytes.push(0);
            }
            let bit = ((v >> i) & 1) as u8;
            if self.used < 8 {
                if let Some(last) = self.bytes.last_mut() {
                    *last |= bit << (7 - self.used);
                }
                self.used += 1;
                if self.used == 8 {
                    self.used = 0;
                }
            }
        }
    }

    /// Bits written so far.
    pub fn bits(&self) -> usize {
        let len = self.bytes.len();
        if self.used == 0 {
            len.saturating_mul(8)
        } else if len == 0 {
            0
        } else {
            (len - 1)
                .saturating_mul(8)
                .saturating_add(self.used as usize)
        }
    }

    /// The bytes, the last one padded with zero bits.
    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// Reads what [`BitWriter`] wrote.
pub struct BitReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        BitReader { bytes, pos: 0 }
    }

    /// The next `n` bits as a number; `None` past the end or if `n > 32`.
    pub fn get(&mut self, n: u32) -> Option<u32> {
        if n > 32 {
            return None;
        }
        let mut v: u32 = 0;
        let mut i = 0;
        while i < n {
            let byte = match self.bytes.get(self.pos / 8) {
                Some(b) => *b,
                None => return None,
            };
            let rem = self.pos % 8;
            if rem >= 8 {
                return None;
            }
            let bit = (byte >> (7 - rem)) & 1;
            v = (v << 1) | bit as u32;
            self.pos = self.pos.saturating_add(1);
            i += 1;
        }
        Some(v)
    }

    /// Bits not yet read.
    pub fn left(&self) -> usize {
        self.bytes.len().saturating_mul(8).saturating_sub(self.pos)
    }

    /// Whether what is left is under a byte of zero bits.
    pub fn rest_is_padding(&mut self) -> bool {
        let left = self.left();
        left < 8 && self.get(left as u32) == Some(0)
    }
}

// --------------------------------------------------------------- numbers

/// 0, −1, 1, −2, 2 … as 0, 1, 2, 3, 4 …. Inputs are within ±2^31.
pub fn zigzag(v: i64) -> u32 {
    ((v << 1) ^ (v >> 63)) as u32
}

/// The inverse of [`zigzag`].
pub fn unzigzag(z: u32) -> i64 {
    let z = z as i64;
    (z >> 1) ^ -(z & 1)
}

/// Bits [`put_rice`] spends on `z` at parameter `k`.
pub fn rice_len(z: u32, k: u32) -> u32 {
    if k >= 32 {
        return ESCAPE + RAW_BITS;
    }
    let q = z >> k;
    if q < ESCAPE {
        q + 1 + k
    } else {
        ESCAPE + RAW_BITS
    }
}

/// `z` Rice-coded at parameter `k`. `k >= 32` writes nothing.
pub fn put_rice(b: &mut BitWriter, z: u32, k: u32) {
    if k >= 32 {
        return;
    }
    let q = z >> k;
    if q < ESCAPE {
        let mut i = 0;
        while i < q {
            b.put(1, 1);
            i += 1;
        }
        b.put(0, 1);
        if k > 0 && k < 32 {
            let mask = u32::MAX >> (32 - k);
            b.put(z & mask, k);
        }
    } else {
        let mut i = 0;
        while i < ESCAPE {
            b.put(1, 1);
            i += 1;
        }
        b.put(z, RAW_BITS);
    }
}

/// Read a value written by [`put_rice`].
pub fn get_rice(r: &mut BitReader, k: u32) -> Option<u32> {
    if k >= 32 {
        return None;
    }
    let mut q = 0;
    while q < ESCAPE {
        if r.get(1)? == 0 {
            let low = if k == 0 { 0 } else { r.get(k)? };
            return Some((q << k) | low);
        }
        q += 1;
    }
    r.get(RAW_BITS)
}

/// The Rice parameter (0 to 15) that spends fewest bits on `values`, and
/// the bits.
pub fn best_k(values: &[u32]) -> (u32, u32) {
    let mut best_k = 0;
    let mut best_bits = u32::MAX;
    let mut k = 0;
    while k < 16 {
        let mut bits = 0u32;
        let mut i = 0;
        while i < values.len() {
            bits = bits.saturating_add(rice_len(values[i], k));
            i += 1;
        }
        if bits < best_bits {
            best_bits = bits;
            best_k = k;
        }
        k += 1;
    }
    if best_bits == u32::MAX {
        (0, 0)
    } else {
        (best_k, best_bits)
    }
}

/// `v` as Elias gamma of `v + 1`.
pub fn put_gamma(b: &mut BitWriter, v: u32) {
    let v = v.saturating_add(1);
    let n = 32 - v.leading_zeros();
    if n == 0 {
        return;
    }
    b.put(0, n - 1);
    b.put(v, n);
}

/// Read a value written by [`put_gamma`].
pub fn get_gamma(r: &mut BitReader) -> Option<u32> {
    let mut zeros = 0;
    while r.get(1)? == 0 {
        zeros += 1;
        if zeros > 31 {
            return None;
        }
    }
    if zeros > 31 {
        return None;
    }
    let rest = r.get(zeros)?;
    let wide = (1u64 << zeros) | rest as u64;
    wide.checked_sub(1).map(|v| v as u32)
}

/// Bits [`put_exp_golomb`] spends on `v` at parameter `k`.
pub fn exp_golomb_len(v: u32, k: u32) -> u32 {
    if k >= 32 {
        return 1u32.saturating_add(k);
    }
    let q = (v >> k).saturating_add(1);
    2 * (31 - q.leading_zeros()) + 1 + k
}

/// `v` exp-Golomb coded at parameter `k`.
pub fn put_exp_golomb(b: &mut BitWriter, v: u32, k: u32) {
    if k >= 32 {
        return;
    }
    put_gamma(b, v >> k);
    if k > 0 && k < 32 {
        let mask = u32::MAX >> (32 - k);
        b.put(v & mask, k);
    }
}

/// Read a value written by [`put_exp_golomb`].
pub fn get_exp_golomb(r: &mut BitReader, k: u32) -> Option<u32> {
    if k >= 32 {
        return None;
    }
    let q = get_gamma(r)?;
    let low = if k == 0 { 0 } else { r.get(k)? };
    let v = ((q as u64) << k) | low as u64;
    u32::try_from(v).ok()
}

/// The exp-Golomb parameter (0 to 15) that spends fewest bits on `values`,
/// and the bits.
pub fn best_exp_golomb_k(values: &[u32]) -> (u32, u32) {
    let mut best_k = 0;
    let mut best_bits = u32::MAX;
    // Gamma adds one to the quotient, so u32::MAX needs at least one low bit.
    let mut has_max = false;
    let mut idx = 0;
    while idx < values.len() {
        if values[idx] == u32::MAX {
            has_max = true;
        }
        idx += 1;
    }
    let mut k = if has_max { 1 } else { 0 };
    while k < 16 {
        let mut bits = 0u32;
        let mut i = 0;
        while i < values.len() {
            bits = bits.saturating_add(exp_golomb_len(values[i], k));
            i += 1;
        }
        if bits < best_bits {
            best_bits = bits;
            best_k = k;
        }
        k += 1;
    }
    if best_bits == u32::MAX {
        (0, 0)
    } else {
        (best_k, best_bits)
    }
}

/// `v` as its length in bits (7 bits, 0 to 64) and then those bits.
pub fn put_wide(b: &mut BitWriter, v: u64) {
    let n = 64 - v.leading_zeros();
    b.put(n, 7);
    if n > 32 {
        b.put((v >> 32) as u32, n - 32);
        b.put(v as u32, 32);
    } else if n > 0 {
        b.put(v as u32, n);
    }
}

/// Read a value written by [`put_wide`].
pub fn get_wide(r: &mut BitReader) -> Option<u64> {
    let n = r.get(7)?;
    if n > 64 {
        return None;
    }
    let v = if n > 32 {
        let hi = r.get(n - 32)? as u64;
        (hi << 32) | r.get(32)? as u64
    } else if n == 0 {
        0
    } else {
        r.get(n)? as u64
    };
    if n == 0 {
        if v == 0 {
            Some(0)
        } else {
            None
        }
    } else if 64 - v.leading_zeros() == n {
        Some(v)
    } else {
        None
    }
}

// ---------------------------------------------------------------- base32

/// Bytes as Crockford base32, most significant bit first.
pub fn base32(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        acc = (acc << 8) | bytes[i] as u32;
        bits = bits.saturating_add(8);
        while bits >= 5 {
            bits -= 5;
            if bits < 32 {
                let idx = ((acc >> bits) & 31) as usize;
                if idx < 32 {
                    out.push(ALPHABET[idx] as char);
                }
            }
        }
        i += 1;
    }
    if bits > 0 && bits < 5 {
        let idx = ((acc << (5 - bits)) & 31) as usize;
        if idx < 32 {
            out.push(ALPHABET[idx] as char);
        }
    }
    out
}

fn alphabet_index(c: u8) -> Option<u32> {
    let mut i = 0;
    while i < ALPHABET.len() {
        if ALPHABET[i] == c {
            return Some(i as u32);
        }
        i += 1;
    }
    None
}

/// Base32 back to bytes. Case-insensitive; `O` reads as `0`, `I` and `L`
/// as `1`; spaces and hyphens are skipped.
pub fn unbase32(text: &str) -> Result<Vec<u8>, Base32Error> {
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for c in text.bytes() {
        let c = match c.to_ascii_uppercase() {
            b' ' | b'-' => continue,
            b'O' => b'0',
            b'I' | b'L' => b'1',
            c => c,
        };
        let v = match alphabet_index(c) {
            Some(v) => v,
            None => return Err(Base32Error::Character),
        };
        acc = ((acc << 5) | v) & 0xFFF;
        bits = bits.saturating_add(5);
        if bits >= 8 {
            bits -= 8;
            if bits < 32 {
                out.push((acc >> bits) as u8);
            }
        }
    }
    if bits < 5 && bits < 32 && acc & ((1 << bits) - 1) == 0 {
        Ok(out)
    } else {
        Err(Base32Error::Padding)
    }
}

/// CRC-16/CCITT-FALSE (polynomial 0x1021, initial 0xFFFF).
pub fn crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    let mut i = 0;
    while i < bytes.len() {
        crc ^= (bytes[i] as u16) << 8;
        let mut b = 0;
        while b < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
            b += 1;
        }
        i += 1;
    }
    crc
}

/// `prefix`, then base32 of `bytes` and their CRC-16: a whole code.
pub fn frame(prefix: &str, mut bytes: Vec<u8>) -> String {
    let crc = crc16(&bytes);
    bytes.extend(crc.to_be_bytes());
    let mut out = String::from(prefix);
    out.push_str(&base32(&bytes));
    out
}

/// Why [`unframe`] refused text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FrameError {
    /// It does not start with the prefix.
    Prefix,
    /// Not base32.
    Base32(Base32Error),
    /// Too short to hold a format byte and a checksum.
    Short,
    /// The checksum does not match.
    Checksum,
}

/// The bytes inside a code [`frame`] made with `prefix`.
pub fn unframe(prefix: &str, text: &str) -> Result<Vec<u8>, FrameError> {
    let text = text.trim();
    let body = match text.get(..prefix.len()) {
        Some(p) if p.eq_ignore_ascii_case(prefix) => &text[prefix.len()..],
        _ => return Err(FrameError::Prefix),
    };
    let mut bytes = match unbase32(body) {
        Ok(b) => b,
        Err(e) => return Err(FrameError::Base32(e)),
    };
    if bytes.len() < 3 {
        return Err(FrameError::Short);
    }
    let crc = bytes.split_off(bytes.len() - 2);
    if crc.len() != 2 || crc16(&bytes).to_be_bytes() != [crc[0], crc[1]] {
        return Err(FrameError::Checksum);
    }
    Ok(bytes)
}

fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}'
    )
}

fn in_code(c: char) -> bool {
    (c.is_ascii_alphanumeric() && !c.eq_ignore_ascii_case(&'U')) || c == '-' || c.is_whitespace()
}

const TRAILING_WORDS: usize = 8;
const MAX_STARTS: usize = 8;

/// What might be a code with `prefix` in pasted text.
pub fn candidates(text: &str, prefix: &str, limit: usize) -> Vec<String> {
    let text: String = text.chars().filter(|&c| !invisible(c)).collect();
    let chars: Vec<char> = text.chars().collect();
    let p: Vec<char> = prefix.chars().collect();
    let mut out = Vec::new();
    let mut starts = 0usize;
    let mut i = 0usize;
    while i.saturating_add(p.len()) <= chars.len() && starts < MAX_STARTS {
        let at_word = if i == 0 {
            true
        } else {
            match chars.get(i - 1) {
                Some(c) => !c.is_alphanumeric(),
                None => false,
            }
        };
        let mut here = true;
        let mut j = 0;
        while j < p.len() {
            match (chars.get(i.saturating_add(j)), p.get(j)) {
                (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => {}
                _ => here = false,
            }
            j += 1;
        }
        if !(at_word && here) {
            i += 1;
            continue;
        }
        starts += 1;
        let mut run = String::new();
        let mut k = i.saturating_add(p.len());
        let cap = limit.saturating_add(1);
        while k < chars.len() && run.chars().count() < cap {
            match chars.get(k) {
                Some(&c) if in_code(c) => run.push(c),
                _ => break,
            }
            k += 1;
        }
        let words: Vec<&str> = run.split_whitespace().collect();
        let min_keep = words.len().saturating_sub(TRAILING_WORDS).max(1);
        let mut keep = words.len();
        while keep >= min_keep && keep > 0 {
            let mut body = String::new();
            let mut w = 0;
            while w < keep {
                if let Some(word) = words.get(w) {
                    body.push_str(word);
                }
                w += 1;
            }
            out.push(format!("{prefix}{body}"));
            if keep == 0 {
                break;
            }
            keep -= 1;
        }
        i = i.saturating_add(p.len());
    }
    out
}
