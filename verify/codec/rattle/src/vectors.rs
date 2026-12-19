//! Deterministic share-code vectors. rustc and proved Rattle both run this
//! file and must print the same lines and the same digest.

use crate::codec::{
    base32, best_exp_golomb_k, best_k, candidates, crc16, frame, get_exp_golomb, get_gamma,
    get_rice, get_wide, put_exp_golomb, put_gamma, put_rice, put_wide, unbase32, unframe, unzigzag,
    zigzag, Base32Error, BitReader, BitWriter, FrameError, ESCAPE, RAW_BITS,
};

/// FNV-1a 64-bit, the digest both builds print.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    let mut i = 0;
    while i < bytes.len() {
        h ^= bytes[i] as u64;
        h = h.wrapping_mul(0x100000001b3);
        i += 1;
    }
    h
}

fn push_u64(out: &mut Vec<u8>, v: u64) {
    out.extend(v.to_le_bytes());
}

fn push_bytes(out: &mut Vec<u8>, b: &[u8]) {
    push_u64(out, b.len() as u64);
    out.extend(b);
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    push_bytes(out, s.as_bytes());
}

/// Run every vector. Returns the transcript both compilers print.
pub fn transcript() -> String {
    let mut blob = Vec::new();
    let mut lines = String::new();

    let crc = crc16(b"123456789");
    lines.push_str(&format!("crc16 {crc:04X}\n"));
    push_u64(&mut blob, crc as u64);

    for (v, _z) in [
        (0i64, 0u32),
        (-1, 1),
        (1, 2),
        (-2, 3),
        (131_070, 262_140),
        (-131_070, 262_139),
    ] {
        let got = zigzag(v);
        let back = unzigzag(got);
        assert_eq!(back, v, "zigzag round-trip");
        lines.push_str(&format!("zigzag {v} {got} {back}\n"));
        push_u64(&mut blob, got as u64);
        push_u64(&mut blob, back as u64);
    }

    for k in [0u32, 3, 15] {
        for z in [
            0u32,
            1,
            23,
            (24 << k).min((1 << RAW_BITS) - 1),
            (1 << RAW_BITS) - 1,
        ] {
            let mut b = BitWriter::default();
            put_rice(&mut b, z, k);
            let nbits = b.bits();
            let bytes = b.finish();
            let got = get_rice(&mut BitReader::new(&bytes), k);
            assert_eq!(got, Some(z), "rice round-trip");
            lines.push_str(&format!("rice {k} {z} {nbits} {got:?}\n"));
            push_u64(&mut blob, nbits as u64);
            push_u64(&mut blob, got.unwrap_or(u32::MAX) as u64);
            let _ = ESCAPE;
        }
    }

    let mut packed = BitWriter::default();
    let small = [0u32, 1, 2, 3, 6, 7, 1000, u32::MAX - 1];
    let wide = [0u64, 1, 2, 20_734, 1 << 32, (1 << 33) + 5, u64::MAX];
    for &v in &small {
        put_gamma(&mut packed, v);
    }
    for &v in &wide {
        put_wide(&mut packed, v);
    }
    let packed_bytes = packed.finish();
    let mut r = BitReader::new(&packed_bytes);
    for &v in &small {
        let got = get_gamma(&mut r);
        lines.push_str(&format!("gamma {v} {got:?}\n"));
        push_u64(&mut blob, got.unwrap_or(u32::MAX) as u64);
    }
    for &v in &wide {
        let got = get_wide(&mut r);
        lines.push_str(&format!("wide {v} {got:?}\n"));
        push_u64(&mut blob, got.unwrap_or(u64::MAX));
    }
    lines.push_str(&format!("padding {}\n", r.rest_is_padding()));

    for k in [0u32, 1, 4, 15] {
        for v in [0u32, 1, 2, 7, 8, 120, 3600, 262_143, u32::MAX >> 1] {
            let mut b = BitWriter::default();
            put_exp_golomb(&mut b, v, k);
            let nbits = b.bits();
            let bytes = b.finish();
            let got = get_exp_golomb(&mut BitReader::new(&bytes), k);
            lines.push_str(&format!("golomb {k} {v} {nbits} {got:?}\n"));
            push_u64(&mut blob, nbits as u64);
            push_u64(&mut blob, got.unwrap_or(u32::MAX) as u64);
        }
    }
    let (k, bits) = best_k(&[0, 0, 0, 120]);
    lines.push_str(&format!("best_k {k} {bits}\n"));
    push_u64(&mut blob, k as u64);
    push_u64(&mut blob, bits as u64);
    let (k, bits) = best_exp_golomb_k(&[40, 50, 60, 70]);
    lines.push_str(&format!("best_golomb {k} {bits}\n"));
    push_u64(&mut blob, k as u64);
    push_u64(&mut blob, bits as u64);

    for len in 0..12 {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        let text = base32(&bytes);
        let back = unbase32(&text);
        assert_eq!(back.as_ref().ok(), Some(&bytes), "base32 round-trip");
        let lower = unbase32(&text.to_ascii_lowercase());
        lines.push_str(&format!("base32 {len} {text} {back:?}\n"));
        push_str(&mut blob, &text);
        match back {
            Ok(ref b) => push_bytes(&mut blob, b),
            Err(_) => push_u64(&mut blob, 0xffff),
        }
        match lower {
            Ok(ref b) => push_bytes(&mut blob, b),
            Err(_) => push_u64(&mut blob, 0xffff),
        }
    }
    lines.push_str(&format!("alias O0 {:?}\n", unbase32("O0")));
    lines.push_str(&format!("alias il00 {:?}\n", unbase32("il00")));
    lines.push_str(&format!("sep {:?}\n", unbase32("00-0 0")));
    lines.push_str(&format!("bad U {:?}\n", unbase32("U")));
    lines.push_str(&format!("pad 01 {:?}\n", unbase32("01")));
    match unbase32("U") {
        Err(Base32Error::Character) => push_u64(&mut blob, 1),
        _ => push_u64(&mut blob, 0),
    }

    let code = frame("SR", vec![1, 2, 3]);
    lines.push_str(&format!("frame {code}\n"));
    push_str(&mut blob, &code);
    match unframe("SR", &code) {
        Ok(b) => {
            assert_eq!(b, vec![1, 2, 3], "frame round-trip");
            lines.push_str(&format!("unframe {b:?}\n"));
            push_bytes(&mut blob, &b);
        }
        Err(e) => lines.push_str(&format!("unframe err {e:?}\n")),
    }
    match unframe("SR", &code.to_ascii_lowercase()) {
        Ok(b) => push_bytes(&mut blob, &b),
        Err(_) => push_u64(&mut blob, 0xfffe),
    }
    match unframe("SL", &code) {
        Err(FrameError::Prefix) => push_u64(&mut blob, 2),
        _ => push_u64(&mut blob, 0),
    }
    match unframe("SR", "SR") {
        Err(FrameError::Short) => push_u64(&mut blob, 3),
        _ => push_u64(&mut blob, 0),
    }

    // Untrusted decode: never panics, even on junk.
    for junk in ["", "!!!!", "SR", "SR0", "SR@@@", "not a code", "SR01"] {
        let got = unframe("SR", junk);
        lines.push_str(&format!("junk {junk:?} {got:?}\n"));
        match got {
            Ok(b) => push_bytes(&mut blob, &b),
            Err(_) => push_u64(&mut blob, 0xfffd),
        }
    }

    let found = candidates(&code, "SR", 100);
    lines.push_str(&format!("candidates {}\n", found.len()));
    for c in &found {
        push_str(&mut blob, c);
    }
    let wrapped = {
        let (a, b) = code.split_at(5);
        format!("\u{FEFF}look at this: {a}\u{200B}\n{b} thanks!")
    };
    let found = candidates(&wrapped, "SR", 100);
    lines.push_str(&format!("pasted {}\n", found.len()));
    for c in &found {
        push_str(&mut blob, c);
    }

    let digest = fnv1a(&blob);
    lines.push_str(&format!("digest {digest:016x}\n"));
    lines
}
