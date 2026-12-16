# Blowfish `BF_CBC_STRIPE` Crypto

**File:** `crates/deezer-core/src/crypto.rs`

Pure-Rust decryption of Deezer CDN audio streams using `blowfish 0.10`, `cbc 0.2`, and `md-5 0.11`.

## Algorithm

1. **Key derivation (`blowfish_key(track_id)`):**
   - Compute lowercase 32-char hex MD5 of `track_id`.
   - `key[i] = md5_hex[i] ^ md5_hex[i + 16] ^ b"g4el58wc0zvf9na1"[i]` for `i in 0..16`.
2. **Stripe layout (`CHUNK_SIZE = 2048`):**
   - Every full 2048-byte chunk where `chunk_index % 3 == 0` is Blowfish-CBC decrypted using fixed IV `[0, 1, 2, 3, 4, 5, 6, 7]` reset per chunk.
   - Chunks `chunk_index % 3 != 0` and any trailing `< 2048`-byte tail pass through verbatim.

## Streaming & Range Resume

- `StripeDecryptor::new(track_id)` expands the Blowfish key schedule once and buffers arbitrary incoming network slices via `feed(data, &mut out)` and `finish(&mut out)`.
- `consumed_bytes() -> u64` returns `chunk_index * 2048 + buffered_len`. Because encryption is 1:1 in length, re-issuing a dropped CDN request with `Range: bytes=<consumed_bytes>-` and continuing to `feed` the same decryptor produces output identical to an uninterrupted stream.
- `decrypt_track` / `encrypt_track` provide full-buffer helpers for tests.
