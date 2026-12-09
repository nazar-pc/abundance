#!/usr/bin/env bash
# Generates WOTS+C test vectors of `tests/vectors/sphincsplusc.txt` with the SPHINCS+C reference
# implementation (SHAKE, "simple" tweakable hash), which only needs Git and a C compiler

set -euo pipefail

REPOSITORY=https://github.com/eyalr0/sphincsplusc
COMMIT=f36a76b208f872aa498ae1e542047276bd7139ec
CC="${CC:-cc}"

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
output="${script_dir}/../tests/vectors/sphincsplusc.txt"
work_dir="$(mktemp -d)"
trap 'rm -rf "${work_dir}"' EXIT

git clone --quiet "${REPOSITORY}" "${work_dir}/sphincsplusc"
git -C "${work_dir}/sphincsplusc" checkout --quiet "${COMMIT}"
ref="${work_dir}/sphincsplusc/ref"

: > "${output}"
for parameter_set in 128s 128f 192s 192f 256s 256f; do
    "${CC}" -std=c99 -O2 -DPARAMS="sphincs-shake-${parameter_set}" -I "${ref}" \
        -o "${work_dir}/harness-${parameter_set}" \
        "${script_dir}/harness.c" \
        "${ref}/address.c" \
        "${ref}/fips202.c" \
        "${ref}/hash_shake.c" \
        "${ref}/merkle.c" \
        "${ref}/thash_shake_simple.c" \
        "${ref}/utils.c" \
        "${ref}/utilsx1.c" \
        "${ref}/wots.c" \
        "${ref}/wotsx1.c"
    "${work_dir}/harness-${parameter_set}" "${parameter_set}" >> "${output}"
done
