use super::*;

fn random(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut value = *state;
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[test]
#[ignore = "selected by the deterministic simulation campaign"]
fn seeded_wal_frames() {
    let parse = |name, default| {
        std::env::var(name)
            .map(|value| value.parse::<u64>().unwrap())
            .unwrap_or(default)
    };
    let first = parse("DST_FUZZ_FIRST", 0);
    let count = parse("DST_FUZZ_COUNT", 128);
    assert!(count > 0);
    let mut sentinel = Vec::new();
    assert!(encode_fragment(&mut sentinel, 0, 4, &[0]));
    let (sentinel_body, sentinel_rest) =
        decode_frame(&sentinel, FRAGMENT_PREFIX_BYTES + 1).expect("valid sentinel frame");
    assert!(sentinel_rest.is_empty());
    assert_eq!(decode_fragment(sentinel_body), Some((0, 4, [0u8].as_slice())));
    assert!(decode_fragment(&sentinel_body[..FRAGMENT_PREFIX_BYTES]).is_none());
    assert!(decode_fragment(&sentinel_body[..FRAGMENT_PREFIX_BYTES - 1]).is_none());

    for seed in first..first.checked_add(count).unwrap() {
        let mut state = seed;
        let mut encoded = Vec::new();
        let mut expected = Vec::new();
        for _ in 0..4 {
            let stream = u128::from(random(&mut state)) << 64 | u128::from(random(&mut state));
            let flags = (random(&mut state) % 4) as u8;
            let len = [1, 15, 16, 17, 127, 128, 4095, 4096][(random(&mut state) % 8) as usize];
            let payload: Vec<u8> = (0..len).map(|_| random(&mut state) as u8).collect();
            let start = encoded.len();
            assert!(encode_fragment(&mut encoded, stream, flags, &payload));
            expected.push((start, encoded.len(), stream, flags, payload));
        }
        let max = 4096 + FRAGMENT_PREFIX_BYTES;
        let mut remaining = encoded.as_slice();
        for (start, end, stream, flags, payload) in expected {
            let (body, rest) =
                decode_frame(remaining, max).expect("a full production frame must decode");
            assert_eq!(
                decode_fragment(body),
                Some((stream, flags, payload.as_slice())),
                "seed {seed}"
            );
            assert_eq!(rest, &encoded[end..], "seed {seed} consumed a neighboring frame");
            let frame = &encoded[start..end];
            let incomplete = (random(&mut state) % frame.len() as u64) as usize;
            assert!(
                decode_frame(&frame[..incomplete], max).is_none(),
                "seed {seed} accepted a torn frame"
            );
            assert!(
                decode_frame(frame, body.len() - 1).is_none(),
                "seed {seed} ignored the body limit"
            );
            let mut corrupted_body = frame.to_vec();
            let target = FRAME_HEADER_BYTES + (random(&mut state) % body.len() as u64) as usize;
            corrupted_body[target] ^= 1 << (random(&mut state) % 8);
            assert!(
                decode_frame(&corrupted_body, max).is_none(),
                "seed {seed} accepted a corrupt WAL payload"
            );
            let mut corrupted_crc = frame.to_vec();
            let crc_byte = 4 + (random(&mut state) % 4) as usize;
            corrupted_crc[crc_byte] ^= 1 << (random(&mut state) % 8);
            assert!(
                decode_frame(&corrupted_crc, max).is_none(),
                "seed {seed} accepted a corrupt WAL header checksum"
            );

            let mut invalid_flags = body.to_vec();
            invalid_flags[16] = 5 + (random(&mut state) % 250) as u8;
            assert!(
                decode_fragment(&invalid_flags).is_none(),
                "seed {seed} accepted out-of-range fragment flags"
            );
            let mut invalid_sentinel = body.to_vec();
            invalid_sentinel[16] = 4;
            if stream != 0 || payload.as_slice() != [0] {
                assert!(
                    decode_fragment(&invalid_sentinel).is_none(),
                    "seed {seed} accepted a malformed sentinel fragment"
                );
            }

            let mut field = Vec::new();
            assert!(encode_field(&mut field, &payload));
            assert_eq!(
                decode_field(&field),
                Some((payload.as_slice(), [].as_slice())),
                "seed {seed} field round-trip"
            );
            let short = (random(&mut state) % field.len() as u64) as usize;
            assert!(
                decode_field(&field[..short]).is_none(),
                "seed {seed} accepted a truncated field"
            );
            remaining = rest;
        }
        assert!(remaining.is_empty());
    }
    println!(
        r#"DST_RESULT {{"schema_version":1,"suite":"logkeeper-wal-fuzz","status":"passed","seed_first":{first},"seed_count":{count},"execution_scope":"wal_codec_fuzz"}}"#
    );
}
