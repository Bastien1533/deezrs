//! Pure-Rust Blowfish `BF_CBC_STRIPE` decryption for Deezer CDN streams.
//!
//! Deezer encrypts audio files in 2048-byte stripes:
//! - Key derivation: `key[i] = md5_hex[i] ^ md5_hex[i + 16] ^ b"g4el58wc0zvf9na1"[i]`
//!   where `md5_hex` is the 32-byte lowercase hexadecimal MD5 digest of `track_id`.
//! - Every full 2048-byte chunk with `chunk_index % 3 == 0` is encrypted with
//!   Blowfish-CBC using the fixed IV `[0, 1, 2, 3, 4, 5, 6, 7]` reset per chunk.
//! - All other chunks (`chunk_index % 3 != 0`) and any trailing partial chunk
//!   (`< 2048` bytes) pass through unmodified.

use blowfish::Blowfish;
use blowfish::cipher::{
    BlockModeDecrypt, BlockModeEncrypt, InnerIvInit, KeyInit, array::Array, consts::U8,
};
use md5::{Digest, Md5};

use crate::error::{DeezerError, Result};

/// Size in bytes of each Deezer stripe chunk.
pub const CHUNK_SIZE: usize = 2048;

/// Fixed 16-byte key-derivation secret used by Deezer's `BF_CBC_STRIPE` scheme.
pub const STRIPE_SECRET: &[u8; 16] = b"g4el58wc0zvf9na1";

/// Fixed 8-byte Blowfish-CBC IV reset at the start of every encrypted chunk.
pub const STRIPE_IV: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

/// Derive the 16-byte per-track Blowfish key from `track_id`:
/// `key[i] = md5_hex[i] ^ md5_hex[i + 16] ^ b"g4el58wc0zvf9na1"[i]`.
pub fn blowfish_key(track_id: &str) -> [u8; 16] {
    let digest = Md5::digest(track_id.as_bytes());
    let hex_str = hex::encode(digest);
    let h = hex_str.as_bytes();
    let mut key = [0u8; 16];
    for i in 0..16 {
        key[i] = h[i] ^ h[i + 16] ^ STRIPE_SECRET[i];
    }
    key
}

/// Streaming `BF_CBC_STRIPE` decryptor accepting arbitrary-sized ciphertext pieces.
///
/// Tracks [`Self::consumed_bytes`] so a dropped CDN transfer can be resumed cleanly
/// with `Range: bytes=<consumed_bytes>-` and fed directly into the same decryptor.
pub struct StripeDecryptor {
    cipher: Blowfish,
    buf: Vec<u8>,
    chunk_index: u64,
}

impl StripeDecryptor {
    /// Create a decryptor keyed for `track_id`.
    pub fn new(track_id: &str) -> Result<Self> {
        let key = blowfish_key(track_id);
        let cipher = Blowfish::new_from_slice(&key)
            .map_err(|e| DeezerError::Crypto(format!("blowfish key init: {e}")))?;
        Ok(Self {
            cipher,
            buf: Vec::with_capacity(CHUNK_SIZE),
            chunk_index: 0,
        })
    }

    /// Feed ciphertext bytes and append resulting plaintext bytes to `out`.
    pub fn feed(&mut self, data: &[u8], out: &mut Vec<u8>) {
        let mut offset = 0;
        while offset < data.len() {
            let need = CHUNK_SIZE - self.buf.len();
            let take = need.min(data.len() - offset);
            self.buf.extend_from_slice(&data[offset..offset + take]);
            offset += take;

            if self.buf.len() == CHUNK_SIZE {
                if self.chunk_index.is_multiple_of(3) {
                    let decrypted = decrypt_chunk(&self.cipher, &self.buf);
                    out.extend_from_slice(&decrypted);
                } else {
                    out.extend_from_slice(&self.buf);
                }
                self.chunk_index += 1;
                self.buf.clear();
            }
        }
    }

    /// Total number of raw ciphertext bytes fed into this decryptor so far
    /// (full chunks already emitted plus any buffered partial chunk).
    ///
    /// Because `BF_CBC_STRIPE` is strictly 1:1 in byte length, this is the exact
    /// byte offset to send in `Range: bytes=<offset>-` when resuming a dropped
    /// CDN transfer.
    pub fn consumed_bytes(&self) -> u64 {
        self.chunk_index * (CHUNK_SIZE as u64) + (self.buf.len() as u64)
    }

    /// Number of full 2048-byte chunks processed so far.
    pub fn chunk_index(&self) -> u64 {
        self.chunk_index
    }

    /// Flush the trailing partial chunk (`< 2048` bytes), which is always unencrypted.
    pub fn finish(&mut self, out: &mut Vec<u8>) {
        if !self.buf.is_empty() {
            out.extend_from_slice(&self.buf);
            self.buf.clear();
        }
    }

    /// Decrypt one aligned 2048-byte stripe at `chunk_index` in place if
    /// `chunk_index % 3 == 0` (non-encrypted stripes and partial tails are left unchanged).
    pub fn decrypt_chunk_in_place(&self, chunk_index: u64, buf: &mut [u8]) {
        if buf.len() == CHUNK_SIZE && chunk_index.is_multiple_of(3) {
            let dec = decrypt_chunk(&self.cipher, buf);
            buf.copy_from_slice(&dec);
        }
    }
}

fn decrypt_chunk(cipher: &Blowfish, chunk: &[u8]) -> [u8; CHUNK_SIZE] {
    debug_assert_eq!(chunk.len(), CHUNK_SIZE);
    let mut blocks = [Array::<u8, U8>::default(); CHUNK_SIZE / 8];
    for (i, block) in blocks.iter_mut().enumerate() {
        block.copy_from_slice(&chunk[i * 8..(i + 1) * 8]);
    }
    let iv = Array::<u8, U8>::from(STRIPE_IV);
    let mut dec = cbc::Decryptor::inner_iv_init(cipher.clone(), &iv);
    dec.decrypt_blocks(&mut blocks);

    let mut out = [0u8; CHUNK_SIZE];
    for (i, block) in blocks.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(block.as_slice());
    }
    out
}

fn encrypt_chunk(cipher: &Blowfish, chunk: &[u8]) -> [u8; CHUNK_SIZE] {
    debug_assert_eq!(chunk.len(), CHUNK_SIZE);
    let mut blocks = [Array::<u8, U8>::default(); CHUNK_SIZE / 8];
    for (i, block) in blocks.iter_mut().enumerate() {
        block.copy_from_slice(&chunk[i * 8..(i + 1) * 8]);
    }
    let iv = Array::<u8, U8>::from(STRIPE_IV);
    let mut enc = cbc::Encryptor::inner_iv_init(cipher.clone(), &iv);
    enc.encrypt_blocks(&mut blocks);

    let mut out = [0u8; CHUNK_SIZE];
    for (i, block) in blocks.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(block.as_slice());
    }
    out
}

/// Decrypt an entire in-memory `BF_CBC_STRIPE` buffer for `track_id`.
pub fn decrypt_track(track_id: &str, data: &[u8]) -> Result<Vec<u8>> {
    let mut dec = StripeDecryptor::new(track_id)?;
    let mut out = Vec::with_capacity(data.len());
    dec.feed(data, &mut out);
    dec.finish(&mut out);
    Ok(out)
}

/// Encrypt an entire in-memory plaintext buffer using `BF_CBC_STRIPE` for `track_id`.
///
/// Inverse of [`decrypt_track`]; useful for deterministic tests and local fixtures.
pub fn encrypt_track(track_id: &str, plaintext: &[u8]) -> Result<Vec<u8>> {
    let key = blowfish_key(track_id);
    let cipher = Blowfish::new_from_slice(&key)
        .map_err(|e| DeezerError::Crypto(format!("blowfish key init: {e}")))?;
    let mut out = Vec::with_capacity(plaintext.len());
    let mut chunk_index: u64 = 0;
    let mut offset = 0;
    while offset + CHUNK_SIZE <= plaintext.len() {
        let slice = &plaintext[offset..offset + CHUNK_SIZE];
        if chunk_index.is_multiple_of(3) {
            let encrypted = encrypt_chunk(&cipher, slice);
            out.extend_from_slice(&encrypted);
        } else {
            out.extend_from_slice(slice);
        }
        chunk_index += 1;
        offset += CHUNK_SIZE;
    }
    if offset < plaintext.len() {
        out.extend_from_slice(&plaintext[offset..]);
    }
    Ok(out)
}
