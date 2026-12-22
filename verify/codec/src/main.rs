//! rustc half of the dual-build: production codec and the dialect twin
//! must agree with the shared vectors, then print the dialect transcript.

#[allow(dead_code)]
#[path = "../../../crates/salt-line-sim/src/codec.rs"]
mod production;
mod share;
mod vectors;

fn check_production_matches_dialect() {
    assert_eq!(production::crc16(b"123456789"), share::crc16(b"123456789"));
    for v in [
        0i64,
        -1,
        1,
        -2,
        131_070,
        -131_070,
        i32::MAX as i64,
        i32::MIN as i64,
    ] {
        assert_eq!(production::zigzag(v), share::zigzag(v), "zigzag {v}");
        let z = share::zigzag(v);
        assert_eq!(production::unzigzag(z), share::unzigzag(z), "unzigzag {z}");
        assert_eq!(share::unzigzag(z), v, "round-trip {v}");
    }
    for k in [0u32, 3, 15] {
        for z in [0u32, 1, 23, (1 << share::RAW_BITS) - 1] {
            let mut a = production::BitWriter::default();
            let mut b = share::BitWriter::default();
            production::put_rice(&mut a, z, k);
            share::put_rice(&mut b, z, k);
            assert_eq!(a.bits(), b.bits(), "rice bits {k} {z}");
            let ab = a.finish();
            let bb = b.finish();
            assert_eq!(ab, bb, "rice bytes {k} {z}");
            assert_eq!(
                production::get_rice(&mut production::BitReader::new(&ab), k),
                share::get_rice(&mut share::BitReader::new(&bb), k)
            );
        }
    }
    for v in [0u32, 1, 2, 3, 6, 7, 1000, u32::MAX - 1] {
        let mut a = production::BitWriter::default();
        let mut b = share::BitWriter::default();
        production::put_gamma(&mut a, v);
        share::put_gamma(&mut b, v);
        assert_eq!(a.finish(), b.finish(), "gamma {v}");
    }
    for v in [0u64, 1, 2, 20_734, 1 << 32, (1 << 33) + 5, u64::MAX] {
        let mut a = production::BitWriter::default();
        let mut b = share::BitWriter::default();
        production::put_wide(&mut a, v);
        share::put_wide(&mut b, v);
        assert_eq!(a.finish(), b.finish(), "wide {v}");
    }
    for k in [0u32, 1, 4, 15] {
        for v in [0u32, 1, 2, 7, 8, 120, 3600, 262_143, u32::MAX >> 1] {
            let mut a = production::BitWriter::default();
            let mut b = share::BitWriter::default();
            production::put_exp_golomb(&mut a, v, k);
            share::put_exp_golomb(&mut b, v, k);
            assert_eq!(a.finish(), b.finish(), "golomb {k} {v}");
        }
    }
    assert_eq!(
        production::best_k(&[0, 0, 0, 120]),
        share::best_k(&[0, 0, 0, 120])
    );
    assert_eq!(
        production::best_exp_golomb_k(&[40, 50, 60, 70]),
        share::best_exp_golomb_k(&[40, 50, 60, 70])
    );
    assert_eq!(
        production::best_exp_golomb_k(&[0, 0, 0, u32::MAX]),
        share::best_exp_golomb_k(&[0, 0, 0, u32::MAX])
    );
    for len in 0..12 {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + 11) as u8).collect();
        assert_eq!(
            production::base32(&bytes),
            share::base32(&bytes),
            "base32 {len}"
        );
        let text = share::base32(&bytes);
        assert_eq!(
            format!("{:?}", production::unbase32(&text)),
            format!("{:?}", share::unbase32(&text))
        );
    }
    let code_a = production::frame("SR", vec![1, 2, 3]);
    let code_b = share::frame("SR", vec![1, 2, 3]);
    assert_eq!(code_a, code_b);
    assert_eq!(
        format!("{:?}", production::unframe("SR", &code_a)),
        format!("{:?}", share::unframe("SR", &code_b))
    );
    assert_eq!(
        production::candidates(&code_a, "SR", 100),
        share::candidates(&code_b, "SR", 100)
    );
}

fn main() {
    check_production_matches_dialect();
    print!("{}", vectors::transcript());
}
