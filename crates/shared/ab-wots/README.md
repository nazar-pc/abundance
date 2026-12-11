# ab-wots

Generic high-performance WOTS+ and WOTS+C hash-based one-time signatures. See documentation for
details.

Both schemes are generic over the hash output length, the Winternitz parameter and the hash
function. Hash functions are plugged in by implementing a small trait, hashers that hash many inputs
at once with SIMD get all of their lanes filled with chain steps.

Optional feature `sha2` provides WOTS+ of FIPS 205 (SLH-DSA) and `shake` provides WOTS+ of FIPS 205
and WOTS+C of SPHINCS+C, without them the crate doesn't depend on any hash function implementation.

These are one-time signatures: every key must only ever sign one message, keys must have unique
addresses, and signing messages that attackers can influence needs care. See the security sections
of the documentation before using them.

`examples/blake3` shows how to implement a SIMD-accelerated hasher with BLAKE3 and use it to sign
and verify, run it with `cargo run --example blake3`.
