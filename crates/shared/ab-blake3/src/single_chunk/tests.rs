use crate::platform::{le_bytes_from_words_32, words_from_le_bytes_64};
use crate::{
    BLOCK_LEN, CHUNK_LEN, CVBytes, single_chunk_derive_key, single_chunk_hash,
    single_chunk_hash_portable_words, single_chunk_keyed_hash,
};
use blake3::{derive_key, hash, keyed_hash};

// Interesting input lengths to run tests on.
const TEST_CASES: &[usize] = &[
    0,
    1,
    2,
    3,
    4,
    5,
    6,
    7,
    8,
    BLOCK_LEN - 1,
    BLOCK_LEN,
    BLOCK_LEN + 1,
    2 * BLOCK_LEN - 1,
    2 * BLOCK_LEN,
    2 * BLOCK_LEN + 1,
    CHUNK_LEN - 1,
    CHUNK_LEN,
];

// There's a test to make sure these two are equal below.
const TEST_KEY: CVBytes = *b"whats the Elvish word for friend";

#[test]
fn test_compare_with_upstream() {
    let mut input_buf = [0; CHUNK_LEN];

    // Paint the input with a repeating byte pattern. We use a cycle length of 251,
    // because that's the largest prime number less than 256. This makes it
    // unlikely to swapping any two adjacent input blocks or chunks will give the
    // same answer.
    for (i, b) in input_buf.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }

    for &case in TEST_CASES {
        let input = &input_buf[..case];

        // regular
        assert_eq!(
            hash(input).as_bytes(),
            &single_chunk_hash(input).unwrap(),
            "{case}"
        );

        // keyed
        assert_eq!(
            keyed_hash(&TEST_KEY, input).as_bytes(),
            &single_chunk_keyed_hash(&TEST_KEY, input).unwrap(),
            "{case}"
        );

        // derive_key
        let context = "BLAKE3 2019-12-27 16:13:59 example context (not the test vector one)";
        assert_eq!(
            derive_key(context, input),
            single_chunk_derive_key(context, input).unwrap(),
            "{case}"
        );
    }

    test_compare_portable_words_with_upstream::<1>(&input_buf);
    test_compare_portable_words_with_upstream::<2>(&input_buf);
    test_compare_portable_words_with_upstream::<3>(&input_buf);
    test_compare_portable_words_with_upstream::<16>(&input_buf);
}

fn test_compare_portable_words_with_upstream<const NUM_BLOCKS: usize>(input_buf: &[u8]) {
    for &case in TEST_CASES {
        if case.div_ceil(BLOCK_LEN).max(1) != NUM_BLOCKS {
            continue;
        }

        let input = &input_buf[..case];
        let mut blocks = [[0; BLOCK_LEN]; NUM_BLOCKS];
        blocks.as_flattened_mut()[..case].copy_from_slice(input);

        assert_eq!(
            hash(input).as_bytes(),
            le_bytes_from_words_32(&single_chunk_hash_portable_words(
                &blocks.each_ref().map(words_from_le_bytes_64),
                case as u32
            )),
            "NUM_BLOCKS={NUM_BLOCKS} {case}"
        );
    }
}
