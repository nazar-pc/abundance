/*
 * Prints WOTS+C test vectors of the SPHINCS+C reference implementation, see `generate.sh`.
 *
 * Each line is a parameter set name, layer, tree and key pair indices, then hex-encoded public seed,
 * secret seed, message, counter (4 bytes), signature chains and the public key.
 */

#include <stdint.h>
#include <stdio.h>
#include <string.h>

#include "address.h"
#include "context.h"
#include "hash.h"
#include "merkle.h"
#include "params.h"
#include "thash.h"
#include "utils.h"
#include "wots.h"

static void print_hex(const unsigned char *bytes, size_t len)
{
    printf(" ");
    for (size_t i = 0; i < len; i++) {
        printf("%02x", bytes[i]);
    }
}

int main(int argc, char **argv)
{
    if (argc != 2) {
        fprintf(stderr, "Usage: %s <parameter set name>\n", argv[0]);
        return 1;
    }

    const uint32_t layers[] = {0, 3};
    const uint64_t trees[] = {0, 0x0123456789abcdef};
    const uint32_t key_pairs[] = {0, 5};

    for (unsigned int vector = 0; vector < 2; vector++) {
        spx_ctx ctx;
        unsigned char message[SPX_N];
        for (unsigned int i = 0; i < SPX_N; i++) {
            ctx.pub_seed[i] = (unsigned char)(vector * 3 + i);
            ctx.sk_seed[i] = (unsigned char)(vector * 5 + i + 0x80);
            message[i] = (unsigned char)(vector * 7 + i * 13);
        }
        initialize_hash_function(&ctx);

        /* Same as in `crypto_sign_signature()` of `sign.c` */
        uint32_t wots_addr[8] = {0};
        uint32_t tree_addr[8] = {0};
        set_type(wots_addr, SPX_ADDR_TYPE_WOTS);
        set_type(tree_addr, SPX_ADDR_TYPE_HASHTREE);
        set_layer_addr(tree_addr, layers[vector]);
        set_tree_addr(tree_addr, trees[vector]);
        copy_subtree_addr(wots_addr, tree_addr);
        set_keypair_addr(wots_addr, key_pairs[vector]);

        unsigned char signature[SPX_WOTS_BYTES + SPX_TREE_HEIGHT * SPX_N];
        unsigned char root[SPX_N];
        memcpy(root, message, SPX_N);
        uint32_t counter = 0;
        merkle_sign(signature, root, &ctx, wots_addr, tree_addr, key_pairs[vector], &counter);
        if (counter == 0) {
            fprintf(stderr, "Counter search failed\n");
            return 1;
        }

        /* Same as in `crypto_sign_verify()` of `sign.c` */
        uint32_t wots_pk_addr[8] = {0};
        set_type(wots_pk_addr, SPX_ADDR_TYPE_WOTSPK);
        copy_keypair_addr(wots_pk_addr, wots_addr);
        unsigned char chain_ends[SPX_WOTS_BYTES];
        wots_pk_from_sig(chain_ends, signature, message, &ctx, wots_addr, counter);
        unsigned char public_key[SPX_N];
        thash(public_key, chain_ends, SPX_WOTS_LEN, &ctx, wots_pk_addr);

        unsigned char counter_bytes[4];
        ull_to_bytes(counter_bytes, sizeof(counter_bytes), counter);

        printf("%s %u %llu %u", argv[1], layers[vector], (unsigned long long)trees[vector],
               key_pairs[vector]);
        print_hex(ctx.pub_seed, SPX_N);
        print_hex(ctx.sk_seed, SPX_N);
        print_hex(message, SPX_N);
        print_hex(counter_bytes, sizeof(counter_bytes));
        print_hex(signature, SPX_WOTS_BYTES);
        print_hex(public_key, SPX_N);
        printf("\n");
    }

    return 0;
}
