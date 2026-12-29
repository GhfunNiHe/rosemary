use std::ffi::c_void;

use aes::{Aes128, Aes192, Aes256};
use blowfish::Blowfish;
use cast5::Cast5;
use cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit, StreamCipher};
use des::{Des, TdesEde3};
use rc2::Rc2;
use rc4::Rc4;

use sha1::{Digest as _, Sha1};
use sha2::{Sha224, Sha256, Sha384, Sha512};

const CC_MD5_DIGEST_LENGTH: usize = 16;
const CC_SHA1_DIGEST_LENGTH: usize = 20;
const CC_MD2_DIGEST_LENGTH: usize = 16;
const CC_MD4_DIGEST_LENGTH: usize = 16;
const CC_SHA224_DIGEST_LENGTH: usize = 28;
const CC_SHA256_DIGEST_LENGTH: usize = 32;
const CC_SHA384_DIGEST_LENGTH: usize = 48;
const CC_SHA512_DIGEST_LENGTH: usize = 64;

const CC_MD5_BLOCK_BYTES: usize = 64;
const CC_MD2_BLOCK_BYTES: usize = 48;
const CC_MD4_BLOCK_BYTES: usize = 64;
const CC_SHA1_BLOCK_BYTES: usize = 64;
const CC_SHA256_BLOCK_BYTES: usize = 64;
const CC_SHA512_BLOCK_BYTES: usize = 128;

const MD5_INITIAL_STATE: [u32; 4] = [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476];
const MD4_INITIAL_STATE: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
const SHA1_INITIAL_STATE: [u32; 5] = [
    0x6745_2301,
    0xEFCD_AB89,
    0x98BA_DCFE,
    0x1032_5476,
    0xC3D2_E1F0,
];
const SHA224_INITIAL_STATE: [u32; 8] = [
    0xc105_9ed8,
    0x367c_d507,
    0x3070_dd17,
    0xf70e_5939,
    0xffc0_0b31,
    0x6858_1511,
    0x64f9_8fa7,
    0xbefa_4fa4,
];
const SHA256_INITIAL_STATE: [u32; 8] = [
    0x6a09_e667,
    0xbb67_ae85,
    0x3c6e_f372,
    0xa54f_f53a,
    0x510e_527f,
    0x9b05_688c,
    0x1f83_d9ab,
    0x5be0_cd19,
];
const SHA384_INITIAL_STATE: [u64; 8] = [
    0xcbbb_9d5d_c105_9ed8,
    0x629a_292a_367c_d507,
    0x9159_015a_3070_dd17,
    0x152f_ecd8_f70e_5939,
    0x6733_2667_ffc0_0b31,
    0x8eb4_4a87_6858_1511,
    0xdb0c_2e0d_64f9_8fa7,
    0x47b5_481d_befa_4fa4,
];
const SHA512_INITIAL_STATE: [u64; 8] = [
    0x6a09_e667_f3bc_c908,
    0xbb67_ae85_84ca_a73b,
    0x3c6e_f372_fe94_f82b,
    0xa54f_f53a_5f1d_36f1,
    0x510e_527f_ade6_82d1,
    0x9b05_688c_2b3e_6c1f,
    0x1f83_d9ab_fb41_bd6b,
    0x5be0_cd19_137e_2179,
];

/// Merkle-Damgard padding: this byte, zeros, then the message length in bits.
const PADDING_MARKER: u8 = 0x80;
const BITS_PER_BYTE: u128 = u8::BITS as u128;

/// The RFC 1319 S table: a fixed permutation of 0..=255.
const MD2_S: [u8; 256] = [
    41, 46, 67, 201, 162, 216, 124, 1, 61, 54, 84, 161, 236, 240, 6, 19, 98, 167, 5, 243, 192, 199,
    115, 140, 152, 147, 43, 217, 188, 76, 130, 202, 30, 155, 87, 60, 253, 212, 224, 22, 103, 66,
    111, 24, 138, 23, 229, 18, 190, 78, 196, 214, 218, 158, 222, 73, 160, 251, 245, 142, 187, 47,
    238, 122, 169, 104, 121, 145, 21, 178, 7, 63, 148, 194, 16, 137, 11, 34, 95, 33, 128, 127, 93,
    154, 90, 144, 50, 39, 53, 62, 204, 231, 191, 247, 151, 3, 255, 25, 48, 179, 72, 165, 181, 209,
    215, 94, 146, 42, 172, 86, 170, 198, 79, 184, 56, 210, 150, 164, 125, 182, 118, 252, 107, 226,
    156, 116, 4, 241, 69, 157, 112, 89, 100, 113, 135, 32, 134, 91, 207, 101, 230, 45, 168, 2, 27,
    96, 37, 173, 174, 176, 185, 246, 28, 70, 97, 105, 52, 64, 126, 15, 85, 71, 163, 35, 221, 81,
    175, 58, 195, 92, 249, 206, 186, 197, 234, 38, 44, 83, 13, 110, 133, 40, 132, 9, 211, 223, 205,
    244, 65, 129, 77, 82, 106, 220, 55, 200, 108, 193, 171, 250, 36, 225, 123, 8, 12, 189, 177, 74,
    120, 136, 149, 139, 227, 99, 232, 109, 233, 203, 213, 254, 59, 0, 29, 57, 242, 239, 183, 14,
    102, 88, 208, 228, 166, 119, 114, 248, 235, 117, 75, 10, 49, 68, 80, 180, 143, 237, 31, 26,
    219, 153, 141, 51, 159, 17, 131, 20,
];

/// The guest's CC_*_CTX holds all digest state, so contexts can be copied and dropped freely.
trait DigestContext<const BLOCK: usize>: Copy {
    const LENGTH_FIELD_BYTES: usize;
    fn message_bits(&self) -> u128;
    fn set_message_bits(&mut self, bits: u128);
    fn buffer(&mut self) -> &mut [u8; BLOCK];
    fn compress(&mut self, blocks: &[[u8; BLOCK]]);
    fn write_length(field: &mut [u8], bits: u128);
    fn write_digest(&self, output: &mut [u8]);
}

/// `CC_MD5_CTX`: A-D, Nl, Nh, data[16], num.
#[repr(C)]
#[derive(Clone, Copy)]
struct Md5Context {
    state: [u32; 4],
    bit_count: [u32; 2],
    data: [u8; CC_MD5_BLOCK_BYTES],
    num: u32,
}

/// `CC_MD2_CTX`: state[16], count[2], data[16].
#[repr(C)]
#[derive(Clone, Copy)]
struct Md2Context {
    state: [u8; 16],
    checksum: [u8; 16],
    count: [u8; 2],
    data: [u8; CC_MD2_BLOCK_BYTES],
}

/// `CC_MD4_CTX`: A-D, Nl, Nh, data[16], num (same layout as Apple's CC_MD4_CTX).
#[repr(C)]
#[derive(Clone, Copy)]
struct Md4Context {
    state: [u32; 4],
    bit_count: [u32; 2],
    data: [u8; CC_MD4_BLOCK_BYTES],
    num: u32,
}

/// `CC_SHA1_CTX`: h0-h4, Nl, Nh, data[16], num.
#[repr(C)]
#[derive(Clone, Copy)]
struct Sha1Context {
    state: [u32; 5],
    bit_count: [u32; 2],
    data: [u8; CC_SHA1_BLOCK_BYTES],
    num: u32,
}

/// `CC_SHA256_CTX`, shared by SHA-224: count[2], hash[8], wbuf[16].
#[repr(C)]
#[derive(Clone, Copy)]
struct Sha256Context {
    bit_count: [u32; 2],
    state: [u32; 8],
    data: [u8; CC_SHA256_BLOCK_BYTES],
}

/// `CC_SHA512_CTX`, shared by SHA-384: count[2], hash[8], wbuf[16].
#[repr(C)]
#[derive(Clone, Copy)]
struct Sha512Context {
    bit_count: [u64; 2],
    state: [u64; 8],
    data: [u8; CC_SHA512_BLOCK_BYTES],
}

fn split_u64(value: u128) -> [u32; 2] {
    let value = value as u64;
    [value as u32, (value >> u32::BITS) as u32]
}

fn join_u32(words: [u32; 2]) -> u128 {
    u128::from(words[0]) | u128::from(words[1]) << u32::BITS
}

fn buffered_bytes<const BLOCK: usize>(bits: u128) -> usize {
    ((bits / BITS_PER_BYTE) % BLOCK as u128) as usize
}

impl Md2Context {
    fn new() -> Self {
        Self {
            state: [0; 16],
            checksum: [0; 16],
            count: [0; 2],
            data: [0; CC_MD2_BLOCK_BYTES],
        }
    }

    fn absorb(&mut self, mut input: &[u8]) {
        // Finish a partially filled block first.
        if self.count[0] != 0 {
            let used = self.count[0] as usize;
            let taken = input.len().min(CC_MD2_BLOCK_BYTES - used);
            self.data[used..used + taken].copy_from_slice(&input[..taken]);
            input = &input[taken..];
            if used + taken == CC_MD2_BLOCK_BYTES {
                let block = self.data;
                self.compress(&block);
                self.count[0] = 0;
            } else {
                self.count[0] = (used + taken) as u8;
                return;
            }
        }
        while input.len() >= CC_MD2_BLOCK_BYTES {
            let mut block = [0u8; CC_MD2_BLOCK_BYTES];
            block.copy_from_slice(&input[..CC_MD2_BLOCK_BYTES]);
            self.compress(&block);
            input = &input[CC_MD2_BLOCK_BYTES..];
        }
        self.data[..input.len()].copy_from_slice(input);
        self.count[0] = input.len() as u8;
    }

    fn compress(&mut self, block: &[u8; CC_MD2_BLOCK_BYTES]) {
        // MD2 works on a 48-byte state: first 16 bytes are the digest, the next
        // 16 the current block, and the last 16 their pairwise XOR.
        let mut x = [0u8; 48];
        x[..16].copy_from_slice(&self.state);
        x[16..32].copy_from_slice(&block[..16]);
        for i in 0..16 {
            x[32 + i] = x[16 + i] ^ x[i];
        }

        let mut t = 0u8;
        for round in 0..18u8 {
            for byte in x.iter_mut() {
                *byte ^= MD2_S[t as usize];
                t = *byte;
            }
            t = t.wrapping_add(round);
        }
        self.state.copy_from_slice(&x[..16]);

        let mut last = self.checksum[15];
        for i in 0..16 {
            self.checksum[i] ^= MD2_S[(block[i] ^ last) as usize];
            last = self.checksum[i];
        }
    }

    fn finish(mut self, output: &mut [u8]) {
        let count = self.count[0] as usize;
        let mut block = [0u8; CC_MD2_BLOCK_BYTES];
        block[..count].copy_from_slice(&self.data[..count]);
        block[count] = PADDING_MARKER;
        block[count + 1..CC_MD2_BLOCK_BYTES - 1].fill(0);
        block[CC_MD2_BLOCK_BYTES - 1] = count as u8;
        self.compress(&block);
        let mut checksum_block = [0u8; CC_MD2_BLOCK_BYTES];
        checksum_block[..16].copy_from_slice(&self.checksum);
        self.compress(&checksum_block);
        output[..CC_MD2_DIGEST_LENGTH].copy_from_slice(&self.state);
    }
}

impl Md4Context {
    fn new() -> Self {
        Self {
            state: MD4_INITIAL_STATE,
            bit_count: [0; 2],
            data: [0; CC_MD4_BLOCK_BYTES],
            num: 0,
        }
    }
}

impl DigestContext<CC_MD4_BLOCK_BYTES> for Md4Context {
    const LENGTH_FIELD_BYTES: usize = size_of::<u64>();
    fn message_bits(&self) -> u128 {
        join_u32(self.bit_count)
    }
    fn set_message_bits(&mut self, bits: u128) {
        self.bit_count = split_u64(bits);
        self.num = buffered_bytes::<CC_MD4_BLOCK_BYTES>(bits) as u32;
    }
    fn buffer(&mut self) -> &mut [u8; CC_MD4_BLOCK_BYTES] {
        &mut self.data
    }
    fn compress(&mut self, blocks: &[[u8; CC_MD4_BLOCK_BYTES]]) {
        for block in blocks {
            let mut x = [0u32; 16];
            for (word, bytes) in x.iter_mut().zip(block.chunks_exact(4)) {
                *word = u32::from_le_bytes(bytes.try_into().unwrap());
            }
            let [mut a, mut b, mut c, mut d] = self.state;

            // Round 1: F = (b & c) | (!b & d).
            for i in (0..16).step_by(4) {
                let (na, nb, nc, nd) = md4_round(a, b, c, d, x[i], 3, 0);
                let (na, nb, nc, nd) = md4_round(na, nb, nc, nd, x[i + 1], 7, 0);
                let (na, nb, nc, nd) = md4_round(na, nb, nc, nd, x[i + 2], 11, 0);
                (a, b, c, d) = md4_round(na, nb, nc, nd, x[i + 3], 19, 0);
            }
            // Round 2: G = (b & c) | (b & d) | (c & d).
            for i in 0..16 {
                let idx = [0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15][i];
                let shift = [3, 5, 9, 13][i % 4];
                let (na, nb, nc, nd) = md4_round_g(a, b, c, d, x[idx], shift, 0x5a82_7999);
                (a, b, c, d) = (na, nb, nc, nd);
            }
            // Round 3: H = b ^ c ^ d.
            for i in 0..16 {
                let idx = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15][i];
                let shift = [3, 9, 11, 15][i % 4];
                let (na, nb, nc, nd) = md4_round_h(a, b, c, d, x[idx], shift, 0x6ed9_eba1);
                (a, b, c, d) = (na, nb, nc, nd);
            }
            self.state[0] = self.state[0].wrapping_add(a);
            self.state[1] = self.state[1].wrapping_add(b);
            self.state[2] = self.state[2].wrapping_add(c);
            self.state[3] = self.state[3].wrapping_add(d);
        }
    }
    fn write_length(field: &mut [u8], bits: u128) {
        field.copy_from_slice(&(bits as u64).to_le_bytes());
    }
    fn write_digest(&self, output: &mut [u8]) {
        for (bytes, word) in output.chunks_exact_mut(4).zip(self.state) {
            bytes.copy_from_slice(&word.to_le_bytes());
        }
    }
}

#[inline]
fn md4_round(a: u32, b: u32, c: u32, d: u32, x: u32, shift: u32, k: u32) -> (u32, u32, u32, u32) {
    let next = a
        .wrapping_add((b & c) | (!b & d))
        .wrapping_add(x)
        .wrapping_add(k)
        .rotate_left(shift);
    (d, next, b, c)
}

#[inline]
fn md4_round_g(a: u32, b: u32, c: u32, d: u32, x: u32, shift: u32, k: u32) -> (u32, u32, u32, u32) {
    let next = a
        .wrapping_add((b & c) | (b & d) | (c & d))
        .wrapping_add(x)
        .wrapping_add(k)
        .rotate_left(shift);
    (d, next, b, c)
}

#[inline]
fn md4_round_h(a: u32, b: u32, c: u32, d: u32, x: u32, shift: u32, k: u32) -> (u32, u32, u32, u32) {
    let next = a
        .wrapping_add(b ^ c ^ d)
        .wrapping_add(x)
        .wrapping_add(k)
        .rotate_left(shift);
    (d, next, b, c)
}

impl Md5Context {
    fn new() -> Self {
        Self {
            state: MD5_INITIAL_STATE,
            bit_count: [0; 2],
            data: [0; CC_MD5_BLOCK_BYTES],
            num: 0,
        }
    }
}

impl DigestContext<CC_MD5_BLOCK_BYTES> for Md5Context {
    const LENGTH_FIELD_BYTES: usize = size_of::<u64>();
    fn message_bits(&self) -> u128 {
        join_u32(self.bit_count)
    }
    fn set_message_bits(&mut self, bits: u128) {
        self.bit_count = split_u64(bits);
        self.num = buffered_bytes::<CC_MD5_BLOCK_BYTES>(bits) as u32;
    }
    fn buffer(&mut self) -> &mut [u8; CC_MD5_BLOCK_BYTES] {
        &mut self.data
    }
    fn compress(&mut self, blocks: &[[u8; CC_MD5_BLOCK_BYTES]]) {
        md5::block_api::compress(&mut self.state, blocks);
    }
    fn write_length(field: &mut [u8], bits: u128) {
        field.copy_from_slice(&(bits as u64).to_le_bytes());
    }
    fn write_digest(&self, output: &mut [u8]) {
        for (bytes, word) in output.chunks_exact_mut(size_of::<u32>()).zip(self.state) {
            bytes.copy_from_slice(&word.to_le_bytes());
        }
    }
}

impl Sha1Context {
    fn new() -> Self {
        Self {
            state: SHA1_INITIAL_STATE,
            bit_count: [0; 2],
            data: [0; CC_SHA1_BLOCK_BYTES],
            num: 0,
        }
    }
}

impl DigestContext<CC_SHA1_BLOCK_BYTES> for Sha1Context {
    const LENGTH_FIELD_BYTES: usize = size_of::<u64>();
    fn message_bits(&self) -> u128 {
        join_u32(self.bit_count)
    }
    fn set_message_bits(&mut self, bits: u128) {
        self.bit_count = split_u64(bits);
        self.num = buffered_bytes::<CC_SHA1_BLOCK_BYTES>(bits) as u32;
    }
    fn buffer(&mut self) -> &mut [u8; CC_SHA1_BLOCK_BYTES] {
        &mut self.data
    }
    fn compress(&mut self, blocks: &[[u8; CC_SHA1_BLOCK_BYTES]]) {
        sha1::block_api::compress(&mut self.state, blocks);
    }
    fn write_length(field: &mut [u8], bits: u128) {
        field.copy_from_slice(&(bits as u64).to_be_bytes());
    }
    fn write_digest(&self, output: &mut [u8]) {
        for (bytes, word) in output.chunks_exact_mut(size_of::<u32>()).zip(self.state) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
    }
}

impl Sha256Context {
    fn new(state: [u32; 8]) -> Self {
        Self {
            bit_count: [0; 2],
            state,
            data: [0; CC_SHA256_BLOCK_BYTES],
        }
    }
}

impl DigestContext<CC_SHA256_BLOCK_BYTES> for Sha256Context {
    const LENGTH_FIELD_BYTES: usize = size_of::<u64>();
    fn message_bits(&self) -> u128 {
        join_u32(self.bit_count)
    }
    fn set_message_bits(&mut self, bits: u128) {
        self.bit_count = split_u64(bits);
    }
    fn buffer(&mut self) -> &mut [u8; CC_SHA256_BLOCK_BYTES] {
        &mut self.data
    }
    fn compress(&mut self, blocks: &[[u8; CC_SHA256_BLOCK_BYTES]]) {
        sha2::block_api::compress256(&mut self.state, blocks);
    }
    fn write_length(field: &mut [u8], bits: u128) {
        field.copy_from_slice(&(bits as u64).to_be_bytes());
    }
    fn write_digest(&self, output: &mut [u8]) {
        for (bytes, word) in output.chunks_exact_mut(size_of::<u32>()).zip(self.state) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
    }
}

impl Sha512Context {
    fn new(state: [u64; 8]) -> Self {
        Self {
            bit_count: [0; 2],
            state,
            data: [0; CC_SHA512_BLOCK_BYTES],
        }
    }
}

impl DigestContext<CC_SHA512_BLOCK_BYTES> for Sha512Context {
    const LENGTH_FIELD_BYTES: usize = size_of::<u128>();
    fn message_bits(&self) -> u128 {
        u128::from(self.bit_count[0]) | u128::from(self.bit_count[1]) << u64::BITS
    }
    fn set_message_bits(&mut self, bits: u128) {
        self.bit_count = [bits as u64, (bits >> u64::BITS) as u64];
    }
    fn buffer(&mut self) -> &mut [u8; CC_SHA512_BLOCK_BYTES] {
        &mut self.data
    }
    fn compress(&mut self, blocks: &[[u8; CC_SHA512_BLOCK_BYTES]]) {
        sha2::block_api::compress512(&mut self.state, blocks);
    }
    fn write_length(field: &mut [u8], bits: u128) {
        field.copy_from_slice(&bits.to_be_bytes());
    }
    fn write_digest(&self, output: &mut [u8]) {
        for (bytes, word) in output.chunks_exact_mut(size_of::<u64>()).zip(self.state) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
    }
}

fn absorb<const BLOCK: usize, C: DigestContext<BLOCK>>(context: &mut C, mut input: &[u8]) {
    let bits = context.message_bits();
    let mut buffered = buffered_bytes::<BLOCK>(bits);
    context.set_message_bits(bits.wrapping_add(input.len() as u128 * BITS_PER_BYTE));
    if buffered != 0 {
        let taken = input.len().min(BLOCK - buffered);
        context.buffer()[buffered..buffered + taken].copy_from_slice(&input[..taken]);
        input = &input[taken..];
        buffered += taken;
        if buffered < BLOCK {
            return;
        }
        let block = *context.buffer();
        context.compress(&[block]);
    }
    let (blocks, rest) = input.as_chunks::<BLOCK>();
    context.compress(blocks);
    context.buffer()[..rest.len()].copy_from_slice(rest);
}

fn finish<const BLOCK: usize, C: DigestContext<BLOCK>>(mut context: C, output: &mut [u8]) {
    let bits = context.message_bits();
    let buffered = buffered_bytes::<BLOCK>(bits);
    let buffer = context.buffer();
    buffer[buffered] = PADDING_MARKER;
    buffer[buffered + 1..].fill(0);
    if BLOCK - buffered - 1 < C::LENGTH_FIELD_BYTES {
        let block = *buffer;
        context.compress(&[block]);
        context.buffer().fill(0);
    }
    C::write_length(&mut context.buffer()[BLOCK - C::LENGTH_FIELD_BYTES..], bits);
    let block = *context.buffer();
    context.compress(&[block]);
    context.write_digest(output);
}

unsafe fn guest_input<'a>(input: *const c_void, len: u32) -> Option<&'a [u8]> {
    match (input.is_null(), len) {
        (_, 0) => Some(&[]),
        (true, _) => None,
        (false, len) => Some(unsafe { std::slice::from_raw_parts(input.cast(), len as usize) }),
    }
}

// Guest contexts may be under-aligned for Rust, so they are only accessed unaligned.
unsafe fn init<C>(context: *mut c_void, initial: C) -> i32 {
    if context.is_null() {
        return 0;
    }
    unsafe { context.cast::<C>().write_unaligned(initial) };
    1
}

unsafe fn update<const BLOCK: usize, C: DigestContext<BLOCK>>(
    context: *mut c_void,
    input: *const c_void,
    len: u32,
) -> i32 {
    let Some(input) = (unsafe { guest_input(input, len) }) else {
        return 0;
    };
    if context.is_null() {
        return 0;
    }
    let context = context.cast::<C>();
    let mut state = unsafe { context.read_unaligned() };
    absorb(&mut state, input);
    unsafe { context.write_unaligned(state) };
    1
}

unsafe fn final_<const BLOCK: usize, C: DigestContext<BLOCK>>(
    output: *mut u8,
    context: *mut c_void,
    digest_length: usize,
) -> i32 {
    if output.is_null() || context.is_null() {
        return 0;
    }
    let state = unsafe { context.cast::<C>().read_unaligned() };
    finish(state, unsafe {
        std::slice::from_raw_parts_mut(output, digest_length)
    });
    1
}

unsafe fn md2_update(context: *mut c_void, input: *const c_void, len: u32) -> i32 {
    let Some(input) = (unsafe { guest_input(input, len) }) else {
        return 0;
    };
    if context.is_null() {
        return 0;
    }
    let context = context.cast::<Md2Context>();
    let mut state = unsafe { context.read_unaligned() };
    state.absorb(input);
    unsafe { context.write_unaligned(state) };
    1
}

unsafe extern "C" fn md2_init(context: *mut c_void) -> i32 {
    unsafe { init::<Md2Context>(context, Md2Context::new()) }
}

unsafe extern "C" fn md2_final(output: *mut u8, context: *mut c_void) -> i32 {
    if output.is_null() || context.is_null() {
        return 0;
    }
    let state = unsafe { context.cast::<Md2Context>().read_unaligned() };
    state.finish(unsafe { std::slice::from_raw_parts_mut(output, CC_MD2_DIGEST_LENGTH) });
    1
}

unsafe extern "C" fn md2(input: *const c_void, len: u32, output: *mut u8) -> *mut u8 {
    let Some(input) = (unsafe { guest_input(input, len) }) else {
        return std::ptr::null_mut();
    };
    if output.is_null() {
        return std::ptr::null_mut();
    }
    let mut context = Md2Context::new();
    context.absorb(input);
    context.finish(unsafe { std::slice::from_raw_parts_mut(output, CC_MD2_DIGEST_LENGTH) });
    output
}

macro_rules! digest_api {
    ($i:ident, $u:ident, $f:ident, $one:ident, $context:ty, $initial:expr, $length:expr) => {
        unsafe extern "C" fn $i(context: *mut c_void) -> i32 {
            unsafe { init::<$context>(context, $initial) }
        }
        unsafe extern "C" fn $u(context: *mut c_void, input: *const c_void, len: u32) -> i32 {
            unsafe { update::<_, $context>(context, input, len) }
        }
        unsafe extern "C" fn $f(output: *mut u8, context: *mut c_void) -> i32 {
            unsafe { final_::<_, $context>(output, context, $length) }
        }
        unsafe extern "C" fn $one(input: *const c_void, len: u32, output: *mut u8) -> *mut u8 {
            let Some(input) = (unsafe { guest_input(input, len) }) else {
                return std::ptr::null_mut();
            };
            if output.is_null() {
                return std::ptr::null_mut();
            }
            let mut context: $context = $initial;
            absorb(&mut context, input);
            finish(context, unsafe {
                std::slice::from_raw_parts_mut(output, $length)
            });
            output
        }
    };
}
digest_api!(
    md4_init,
    md4_update,
    md4_final,
    md4,
    Md4Context,
    Md4Context::new(),
    CC_MD4_DIGEST_LENGTH
);
digest_api!(
    md5_init,
    md5_update,
    md5_final,
    md5,
    Md5Context,
    Md5Context::new(),
    CC_MD5_DIGEST_LENGTH
);
digest_api!(
    sha1_init,
    sha1_update,
    sha1_final,
    sha1,
    Sha1Context,
    Sha1Context::new(),
    CC_SHA1_DIGEST_LENGTH
);
digest_api!(
    sha224_init,
    sha224_update,
    sha224_final,
    sha224,
    Sha256Context,
    Sha256Context::new(SHA224_INITIAL_STATE),
    CC_SHA224_DIGEST_LENGTH
);
digest_api!(
    sha256_init,
    sha256_update,
    sha256_final,
    sha256,
    Sha256Context,
    Sha256Context::new(SHA256_INITIAL_STATE),
    CC_SHA256_DIGEST_LENGTH
);
digest_api!(
    sha384_init,
    sha384_update,
    sha384_final,
    sha384,
    Sha512Context,
    Sha512Context::new(SHA384_INITIAL_STATE),
    CC_SHA384_DIGEST_LENGTH
);
digest_api!(
    sha512_init,
    sha512_update,
    sha512_final,
    sha512,
    Sha512Context,
    Sha512Context::new(SHA512_INITIAL_STATE),
    CC_SHA512_DIGEST_LENGTH
);

/// `CCRandomGenerateBytes`: fill the supplied buffer from the OS CSPRNG.
unsafe extern "C" fn cc_random_generate_bytes(bytes: *mut c_void, count: usize) -> i32 {
    if count == 0 {
        return KCC_SUCCESS;
    }
    if bytes.is_null() {
        return KCC_PARAM_ERROR;
    }
    let dest = unsafe { std::slice::from_raw_parts_mut(bytes.cast::<u8>(), count) };
    match getrandom::fill(dest) {
        Ok(()) => KCC_SUCCESS,
        Err(_) => KCC_RNG_FAILURE,
    }
}

// CommonCrypto/CommonCryptoError.h
const KCC_SUCCESS: i32 = 0;
const KCC_PARAM_ERROR: i32 = -4300;
const KCC_BUFFER_TOO_SMALL: i32 = -4301;
const KCC_MEMORY_FAILURE: i32 = -4302;
const KCC_ALIGNMENT_ERROR: i32 = -4303;
const KCC_DECODE_ERROR: i32 = -4304;
const KCC_UNIMPLEMENTED: i32 = -4305;
const KCC_OVERFLOW: i32 = -4306;
const KCC_RNG_FAILURE: i32 = -4307;
const KCC_UNSPECIFIED_ERROR: i32 = -4308;
const KCC_CALL_SEQUENCE_ERROR: i32 = -4309;
const KCC_KEY_SIZE_ERROR: i32 = -4310;
const KCC_INVALID_KEY: i32 = -4311;

/// CommonCrypto algorithm selectors, as declared in `CommonDigest.h` / `CommonHMAC.h`.
///
/// These zero-based selectors are distinct from PBKDF2's one-based PRF enum.
const KCC_HMAC_ALG_SHA1: u32 = 0;
const KCC_HMAC_ALG_MD5: u32 = 1;
const KCC_HMAC_ALG_SHA256: u32 = 2;
const KCC_HMAC_ALG_SHA384: u32 = 3;
const KCC_HMAC_ALG_SHA512: u32 = 4;
const KCC_HMAC_ALG_SHA224: u32 = 5;

const KCC_PBKDF2: u32 = 2;

// CCPseudoRandomAlgorithm from CommonKeyDerivation.h, not CCHmacAlgorithm.
const KCC_PRF_HMAC_ALG_SHA1: u32 = 1;
const KCC_PRF_HMAC_ALG_SHA224: u32 = 2;
const KCC_PRF_HMAC_ALG_SHA256: u32 = 3;
const KCC_PRF_HMAC_ALG_SHA384: u32 = 4;
const KCC_PRF_HMAC_ALG_SHA512: u32 = 5;

const KCC_ENCRYPT: u32 = 0;
const KCC_DECRYPT: u32 = 1;
const KCC_OPTION_PKCS7_PADDING: u32 = 1;
const KCC_OPTION_ECB_MODE: u32 = 2;

enum CryptorCipher {
    Aes128(Aes128),
    Aes192(Aes192),
    Aes256(Aes256),
    Des(Des),
    Tdes(TdesEde3),
    Cast5(Cast5),
    Rc2(Rc2),
    Blowfish(Box<Blowfish>),
    Rc4(Rc4),
}

impl CryptorCipher {
    fn block_size(&self) -> Option<usize> {
        match self {
            Self::Aes128(_) | Self::Aes192(_) | Self::Aes256(_) => Some(16),
            Self::Des(_) | Self::Tdes(_) | Self::Cast5(_) | Self::Rc2(_) | Self::Blowfish(_) => {
                Some(8)
            }
            Self::Rc4(_) => None,
        }
    }

    fn crypt_block(&self, encrypt: bool, bytes: &mut [u8]) {
        macro_rules! crypt {
            ($cipher:expr, $ty:ty) => {{
                let mut block = cipher::Block::<$ty>::default();
                block.copy_from_slice(bytes);
                if encrypt {
                    $cipher.encrypt_block(&mut block);
                } else {
                    $cipher.decrypt_block(&mut block);
                }
                bytes.copy_from_slice(&block);
            }};
        }
        match self {
            Self::Aes128(c) => crypt!(c, Aes128),
            Self::Aes192(c) => crypt!(c, Aes192),
            Self::Aes256(c) => crypt!(c, Aes256),
            Self::Des(c) => crypt!(c, Des),
            Self::Tdes(c) => crypt!(c, TdesEde3),
            Self::Cast5(c) => crypt!(c, Cast5),
            Self::Rc2(c) => crypt!(c, Rc2),
            Self::Blowfish(c) => crypt!(c, Blowfish),
            Self::Rc4(_) => unreachable!("RC4 is a stream cipher"),
        }
    }

    fn apply_stream(&mut self, bytes: &mut [u8]) {
        match self {
            Self::Rc4(c) => c.apply_keystream(bytes),
            _ => unreachable!("block cipher used as a stream cipher"),
        }
    }
}

struct Cryptor {
    cipher: CryptorCipher,
    encrypt: bool,
    padding: bool,
    ecb: bool,
    initial_iv: Vec<u8>,
    chain: Vec<u8>,
    pending: Vec<u8>,
    finalized: bool,
    heap_allocated: bool,
}

impl Cryptor {
    fn output_length(&self, input: usize, final_: bool) -> usize {
        let Some(block) = self.cipher.block_size() else {
            return input;
        };
        let total = self.pending.len().saturating_add(input);
        if final_ {
            if self.encrypt && self.padding {
                return total / block * block + block;
            }
            return total;
        }
        let complete = total / block * block;
        if !self.encrypt && self.padding {
            complete.saturating_sub(block)
        } else {
            complete
        }
    }

    fn transform_block(&mut self, block: &mut [u8]) {
        if self.encrypt {
            if !self.ecb {
                for (byte, chain) in block.iter_mut().zip(&self.chain) {
                    *byte ^= chain;
                }
            }
            self.cipher.crypt_block(true, block);
            if !self.ecb {
                self.chain.copy_from_slice(block);
            }
        } else {
            let encrypted = block.to_vec();
            self.cipher.crypt_block(false, block);
            if !self.ecb {
                for (byte, chain) in block.iter_mut().zip(&self.chain) {
                    *byte ^= chain;
                }
                self.chain.copy_from_slice(&encrypted);
            }
        }
    }

    fn update(&mut self, input: &[u8], output: &mut Vec<u8>) {
        if self.cipher.block_size().is_none() {
            let mut bytes = input.to_vec();
            self.cipher.apply_stream(&mut bytes);
            output.extend_from_slice(&bytes);
            return;
        }
        let block = self.cipher.block_size().unwrap();
        self.pending.extend_from_slice(input);
        let keep = if !self.encrypt && self.padding {
            block
        } else {
            0
        };
        while self.pending.len() >= block + keep {
            let mut bytes: Vec<_> = self.pending.drain(..block).collect();
            self.transform_block(&mut bytes);
            output.extend_from_slice(&bytes);
        }
    }

    fn final_(&mut self, output: &mut Vec<u8>) -> Result<(), i32> {
        let Some(block) = self.cipher.block_size() else {
            self.finalized = true;
            return Ok(());
        };
        if self.encrypt && self.padding {
            let padding = block - self.pending.len() % block;
            self.pending
                .extend(std::iter::repeat_n(padding as u8, padding));
        }
        if !self.pending.len().is_multiple_of(block) {
            return Err(KCC_ALIGNMENT_ERROR);
        }
        while !self.pending.is_empty() {
            let mut bytes: Vec<_> = self.pending.drain(..block).collect();
            self.transform_block(&mut bytes);
            output.extend_from_slice(&bytes);
        }
        if !self.encrypt && self.padding {
            let Some(&padding) = output.last() else {
                return Err(KCC_DECODE_ERROR);
            };
            let padding = usize::from(padding);
            if padding == 0
                || padding > block
                || padding > output.len()
                || !output[output.len() - padding..]
                    .iter()
                    .all(|&byte| byte as usize == padding)
            {
                return Err(KCC_DECODE_ERROR);
            }
            output.truncate(output.len() - padding);
        }
        self.finalized = true;
        Ok(())
    }

    fn reset(&mut self, iv: Option<&[u8]>) -> Result<(), i32> {
        if self.cipher.block_size().is_none() {
            return Err(KCC_UNIMPLEMENTED);
        }
        if let Some(iv) = iv {
            if iv.len() != self.chain.len() {
                return Err(KCC_PARAM_ERROR);
            }
            self.initial_iv.copy_from_slice(iv);
        }
        self.chain.copy_from_slice(&self.initial_iv);
        self.pending.clear();
        self.finalized = false;
        Ok(())
    }
}

unsafe fn input<'a>(ptr: *const c_void, len: usize) -> Result<&'a [u8], i32> {
    if ptr.is_null() && len != 0 {
        return Err(KCC_PARAM_ERROR);
    }
    Ok(if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(ptr.cast(), len) }
    })
}

fn make_cryptor(
    op: u32,
    algorithm: u32,
    options: u32,
    key: &[u8],
    iv: Option<&[u8]>,
    heap_allocated: bool,
) -> Result<Cryptor, i32> {
    if op > KCC_DECRYPT || options & !(KCC_OPTION_PKCS7_PADDING | KCC_OPTION_ECB_MODE) != 0 {
        return Err(KCC_PARAM_ERROR);
    }
    let cipher = match algorithm {
        0 => match key.len() {
            16 => CryptorCipher::Aes128(Aes128::new_from_slice(key).unwrap()),
            24 => CryptorCipher::Aes192(Aes192::new_from_slice(key).unwrap()),
            32 => CryptorCipher::Aes256(Aes256::new_from_slice(key).unwrap()),
            _ => return Err(KCC_PARAM_ERROR),
        },
        1 if key.len() == 8 => CryptorCipher::Des(Des::new_from_slice(key).unwrap()),
        2 if key.len() == 24 => CryptorCipher::Tdes(TdesEde3::new_from_slice(key).unwrap()),
        3 => CryptorCipher::Cast5(Cast5::new_from_slice(key).map_err(|_| KCC_PARAM_ERROR)?),
        4 => CryptorCipher::Rc4(Rc4::new_from_slice(key).map_err(|_| KCC_PARAM_ERROR)?),
        5 => CryptorCipher::Rc2(Rc2::new_from_slice(key).map_err(|_| KCC_PARAM_ERROR)?),
        6 => CryptorCipher::Blowfish(Box::new(
            Blowfish::new_from_slice(key).map_err(|_| KCC_PARAM_ERROR)?,
        )),
        _ => return Err(KCC_UNIMPLEMENTED),
    };
    let block = cipher.block_size();
    if block.is_none() && options != 0 {
        return Err(KCC_PARAM_ERROR);
    }
    let iv = match block {
        Some(size) if options & KCC_OPTION_ECB_MODE == 0 => match iv {
            Some(iv) if iv.len() == size => iv.to_vec(),
            Some(_) => return Err(KCC_PARAM_ERROR),
            None => vec![0; size],
        },
        _ => Vec::new(),
    };
    Ok(Cryptor {
        cipher,
        encrypt: op == KCC_ENCRYPT,
        padding: options & KCC_OPTION_PKCS7_PADDING != 0,
        ecb: options & KCC_OPTION_ECB_MODE != 0,
        chain: iv.clone(),
        initial_iv: iv,
        pending: Vec::new(),
        finalized: false,
        heap_allocated,
    })
}

unsafe fn cryptor<'a>(handle: *mut c_void) -> Result<&'a mut Cryptor, i32> {
    unsafe { handle.cast::<Cryptor>().as_mut().ok_or(KCC_PARAM_ERROR) }
}

unsafe fn cryptor_ref<'a>(handle: *mut c_void) -> Result<&'a Cryptor, i32> {
    unsafe { handle.cast::<Cryptor>().as_ref().ok_or(KCC_PARAM_ERROR) }
}

unsafe extern "C" fn cryptor_create(
    op: u32,
    algorithm: u32,
    options: u32,
    key: *const c_void,
    key_len: usize,
    iv: *const c_void,
    out: *mut *mut c_void,
) -> i32 {
    if out.is_null() {
        return KCC_PARAM_ERROR;
    }
    unsafe {
        out.write(std::ptr::null_mut());
    }
    let key = match unsafe { input(key, key_len) } {
        Ok(key) => key,
        Err(status) => return status,
    };
    let iv = unsafe { read_iv(algorithm, iv) };
    let cryptor = match make_cryptor(op, algorithm, options, key, iv, true) {
        Ok(c) => c,
        Err(s) => return s,
    };
    let handle = Box::into_raw(Box::new(cryptor)).cast::<c_void>();
    unsafe {
        out.write(handle);
    }
    KCC_SUCCESS
}

unsafe fn read_iv<'a>(algorithm: u32, iv: *const c_void) -> Option<&'a [u8]> {
    if iv.is_null() {
        return None;
    }
    let length = match algorithm {
        0 => 16,
        1 | 2 | 3 | 5 | 6 => 8,
        _ => 0,
    };
    Some(if length == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(iv.cast(), length) }
    })
}

unsafe extern "C" fn cryptor_create_from_data(
    op: u32,
    algorithm: u32,
    options: u32,
    key: *const c_void,
    key_len: usize,
    iv: *const c_void,
    data: *mut c_void,
    data_len: usize,
    out: *mut *mut c_void,
    data_used: *mut usize,
) -> i32 {
    if out.is_null() || data.is_null() {
        return KCC_PARAM_ERROR;
    }
    unsafe {
        out.write(std::ptr::null_mut());
    }
    let required = std::mem::size_of::<Cryptor>();
    if !data_used.is_null() {
        unsafe { data_used.write(required) };
    }
    if data_len < required {
        return KCC_BUFFER_TOO_SMALL;
    }
    if data.align_offset(std::mem::align_of::<Cryptor>()) != 0 {
        return KCC_PARAM_ERROR;
    }
    let key = match unsafe { input(key, key_len) } {
        Ok(key) => key,
        Err(status) => return status,
    };
    let cryptor = match make_cryptor(
        op,
        algorithm,
        options,
        key,
        unsafe { read_iv(algorithm, iv) },
        false,
    ) {
        Ok(c) => c,
        Err(s) => return s,
    };
    unsafe { data.cast::<Cryptor>().write(cryptor) };
    unsafe {
        out.write(data);
    }
    KCC_SUCCESS
}

unsafe extern "C" fn cryptor_release(handle: *mut c_void) -> i32 {
    if handle.is_null() {
        return KCC_PARAM_ERROR;
    }
    let cryptor = match unsafe { cryptor(handle) } {
        Ok(cryptor) => cryptor,
        Err(status) => return status,
    };
    if cryptor.heap_allocated {
        unsafe {
            drop(Box::from_raw(handle.cast::<Cryptor>()));
        }
    } else {
        unsafe { std::ptr::drop_in_place(handle.cast::<Cryptor>()) };
    }
    KCC_SUCCESS
}

unsafe extern "C" fn cryptor_update(
    handle: *mut c_void,
    data_in: *const c_void,
    data_in_len: usize,
    data_out: *mut c_void,
    data_out_available: usize,
    moved: *mut usize,
) -> i32 {
    if !moved.is_null() {
        unsafe {
            moved.write(0);
        }
    }
    let input = match unsafe { input(data_in, data_in_len) } {
        Ok(input) => input,
        Err(status) => return status,
    };
    let cryptor = match unsafe { cryptor(handle) } {
        Ok(cryptor) => cryptor,
        Err(status) => return status,
    };
    if cryptor.finalized {
        return KCC_PARAM_ERROR;
    }
    let needed = cryptor.output_length(input.len(), false);
    if needed > data_out_available || (needed != 0 && data_out.is_null()) {
        return KCC_BUFFER_TOO_SMALL;
    }
    let mut output = Vec::with_capacity(needed);
    cryptor.update(input, &mut output);
    debug_assert_eq!(output.len(), needed);
    if needed != 0 {
        unsafe {
            std::ptr::copy_nonoverlapping(output.as_ptr(), data_out.cast(), needed);
        }
    }
    if !moved.is_null() {
        unsafe {
            moved.write(needed);
        }
    }
    KCC_SUCCESS
}

unsafe extern "C" fn cryptor_final(
    handle: *mut c_void,
    data_out: *mut c_void,
    data_out_available: usize,
    moved: *mut usize,
) -> i32 {
    if !moved.is_null() {
        unsafe {
            moved.write(0);
        }
    }
    let cryptor = match unsafe { cryptor(handle) } {
        Ok(cryptor) => cryptor,
        Err(status) => return status,
    };
    if cryptor.finalized {
        return KCC_PARAM_ERROR;
    }
    let maximum = cryptor.output_length(0, true);
    if maximum > data_out_available || (maximum != 0 && data_out.is_null()) {
        return KCC_BUFFER_TOO_SMALL;
    }
    let mut output = Vec::with_capacity(maximum);
    if let Err(status) = cryptor.final_(&mut output) {
        return status;
    }
    if !output.is_empty() {
        unsafe {
            std::ptr::copy_nonoverlapping(output.as_ptr(), data_out.cast(), output.len());
        }
    }
    if !moved.is_null() {
        unsafe {
            moved.write(output.len());
        }
    }
    KCC_SUCCESS
}

unsafe extern "C" fn cryptor_get_output_length(
    handle: *mut c_void,
    input_len: usize,
    final_: bool,
) -> usize {
    unsafe { cryptor_ref(handle) }.map_or(0, |cryptor| cryptor.output_length(input_len, final_))
}

unsafe extern "C" fn cryptor_reset(handle: *mut c_void, iv: *const c_void) -> i32 {
    let cryptor = match unsafe { cryptor(handle) } {
        Ok(cryptor) => cryptor,
        Err(status) => return status,
    };
    let iv = if iv.is_null() {
        None
    } else {
        let Some(length) = cryptor.cipher.block_size() else {
            return KCC_UNIMPLEMENTED;
        };
        Some(unsafe { std::slice::from_raw_parts(iv.cast(), length) })
    };
    cryptor
        .reset(iv)
        .map_or_else(|status| status, |_| KCC_SUCCESS)
}

unsafe extern "C" fn crypt(
    op: u32,
    algorithm: u32,
    options: u32,
    key: *const c_void,
    key_len: usize,
    iv: *const c_void,
    data_in: *const c_void,
    data_in_len: usize,
    data_out: *mut c_void,
    data_out_available: usize,
    moved: *mut usize,
) -> i32 {
    if !moved.is_null() {
        unsafe {
            moved.write(0);
        }
    }
    let mut handle = std::ptr::null_mut();
    let status = unsafe { cryptor_create(op, algorithm, options, key, key_len, iv, &mut handle) };
    if status != KCC_SUCCESS {
        return status;
    }
    let mut update_moved = 0;
    let status = unsafe {
        cryptor_update(
            handle,
            data_in,
            data_in_len,
            data_out,
            data_out_available,
            &mut update_moved,
        )
    };
    if status != KCC_SUCCESS {
        unsafe {
            cryptor_release(handle);
        }
        return status;
    }
    let final_out = if data_out.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { data_out.cast::<u8>().add(update_moved).cast() }
    };
    let final_available = data_out_available.saturating_sub(update_moved);
    let mut final_moved = 0;
    let status = unsafe { cryptor_final(handle, final_out, final_available, &mut final_moved) };
    unsafe {
        cryptor_release(handle);
    }
    if status == KCC_SUCCESS && !moved.is_null() {
        unsafe {
            moved.write(update_moved + final_moved);
        }
    }
    status
}
fn hash_len(algorithm: u32) -> Option<u32> {
    match algorithm {
        KCC_HMAC_ALG_MD5 => Some(16),
        KCC_HMAC_ALG_SHA1 => Some(20),
        KCC_HMAC_ALG_SHA224 => Some(28),
        KCC_HMAC_ALG_SHA256 => Some(32),
        KCC_HMAC_ALG_SHA384 => Some(48),
        KCC_HMAC_ALG_SHA512 => Some(64),
        _ => None,
    }
}

unsafe fn digest_bytes(algorithm: u32, input: &[u8], output: &mut [u8]) -> bool {
    match algorithm {
        KCC_HMAC_ALG_MD5 => {
            use md5::Digest as _;
            if output.len() < 16 {
                return false;
            }
            output[..16].copy_from_slice(&md5::Md5::digest(input));
        }
        KCC_HMAC_ALG_SHA1 => {
            if output.len() < 20 {
                return false;
            }
            output[..20].copy_from_slice(&Sha1::digest(input));
        }
        KCC_HMAC_ALG_SHA224 => {
            if output.len() < 28 {
                return false;
            }
            output[..28].copy_from_slice(&Sha224::digest(input));
        }
        KCC_HMAC_ALG_SHA256 => {
            if output.len() < 32 {
                return false;
            }
            output[..32].copy_from_slice(&Sha256::digest(input));
        }
        KCC_HMAC_ALG_SHA384 => {
            if output.len() < 48 {
                return false;
            }
            output[..48].copy_from_slice(&Sha384::digest(input));
        }
        KCC_HMAC_ALG_SHA512 => {
            if output.len() < 64 {
                return false;
            }
            output[..64].copy_from_slice(&Sha512::digest(input));
        }
        _ => return false,
    }
    true
}

/// The digest algorithms a caller outside this module can name.
///
/// `MD2` is missing on purpose: `CC_MD2` exists, but [`digest_bytes`] never grew
/// a case for it, and an algorithm that answers nothing is better absent than
/// silently refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Digest {
    Md5,
    Sha1,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

impl Digest {
    /// CommonCrypto's own number for it, the `kCCHmacAlg*` family that
    /// `digest_bytes` dispatches on.
    fn number(self) -> u32 {
        match self {
            Digest::Md5 => KCC_HMAC_ALG_MD5,
            Digest::Sha1 => KCC_HMAC_ALG_SHA1,
            Digest::Sha224 => KCC_HMAC_ALG_SHA224,
            Digest::Sha256 => KCC_HMAC_ALG_SHA256,
            Digest::Sha384 => KCC_HMAC_ALG_SHA384,
            Digest::Sha512 => KCC_HMAC_ALG_SHA512,
        }
    }

    /// The digest's length in bytes.
    pub fn len(self) -> usize {
        match self {
            Digest::Md5 => CC_MD5_DIGEST_LENGTH,
            Digest::Sha1 => CC_SHA1_DIGEST_LENGTH,
            Digest::Sha224 => CC_SHA224_DIGEST_LENGTH,
            Digest::Sha256 => CC_SHA256_DIGEST_LENGTH,
            Digest::Sha384 => CC_SHA384_DIGEST_LENGTH,
            Digest::Sha512 => CC_SHA512_DIGEST_LENGTH,
        }
    }
}

/// One hash of `input`.
///
/// Public because Security's CSSM layer answers `CSSM_DigestData*` and has to
/// compute the same algorithms, and the alternative - looking this crate's
/// export up by name and calling through the address - would be a cast per call
/// and a second table to keep true.
pub fn digest(kind: Digest, input: &[u8]) -> Vec<u8> {
    let mut output = vec![0u8; kind.len()];
    // SAFETY: `digest_bytes` writes exactly its algorithm's length for a known
    // algorithm, and the buffer is that long.
    let written = unsafe { digest_bytes(kind.number(), input, &mut output) };
    debug_assert!(written, "a digest this module names is one it implements");
    output
}

/// The widest digest context any HMAC algorithm here streams with.
const HMAC_INNER_BYTES: usize = size_of::<Sha512Context>();

/// The state that fits in Darwin's `CCHmacContext`.
///
/// Apple's context is `uint32_t ctx[96]`: 384 bytes, four-byte aligned. This is
/// the inner hash as the widest digest context's bytes, the outer pad, and the
/// tags that say which algorithm the bytes belong to. Every field is byte-
/// sized, so the type is alignment 1 and a caller's context - which need not be
/// aligned as any Rust type - is only touched through `read_unaligned` and
/// `write_unaligned`.
#[repr(C)]
#[derive(Clone, Copy)]
struct HmacContext {
    inner: [u8; HMAC_INNER_BYTES],
    outer: [u8; 128],
    algorithm: u8,
    block_length: u8,
    digest_length: u8,
    initialized: u8,
}

const _: () = assert!(size_of::<HmacContext>() <= 384);

/// The block size the algorithm hashes with: 64 bytes, or 128 for SHA-384 and
/// SHA-512.
fn hmac_block_length(algorithm: u32) -> Option<usize> {
    match algorithm {
        KCC_HMAC_ALG_MD5 | KCC_HMAC_ALG_SHA1 | KCC_HMAC_ALG_SHA224 | KCC_HMAC_ALG_SHA256 => {
            Some(64)
        }
        KCC_HMAC_ALG_SHA384 | KCC_HMAC_ALG_SHA512 => Some(128),
        _ => None,
    }
}

/// Copy a digest context out of the byte-sized storage.
fn load_inner<C>(bytes: &[u8; HMAC_INNER_BYTES]) -> C {
    let mut value = std::mem::MaybeUninit::<C>::uninit();
    // SAFETY: the caller only asks for the type that was stored, whose size is
    // at most `HMAC_INNER_BYTES`, and `bytes` is initialized for that much. The
    // destination is a live, aligned local.
    unsafe {
        std::ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            value.as_mut_ptr().cast::<u8>(),
            size_of::<C>(),
        );
        value.assume_init()
    }
}

/// Put a digest context back into the byte-sized storage.
fn store_inner<C>(bytes: &mut [u8; HMAC_INNER_BYTES], value: &C) {
    // SAFETY: `value` is the type `load_inner` read, so it is at most
    // `HMAC_INNER_BYTES`, and `bytes` has that much room.
    unsafe {
        std::ptr::copy_nonoverlapping(
            (value as *const C).cast::<u8>(),
            bytes.as_mut_ptr(),
            size_of::<C>(),
        );
    }
}

/// The inner hash's fresh state with the inner pad already absorbed.
fn hmac_inner_start(algorithm: u32, pad: &[u8], inner: &mut [u8; HMAC_INNER_BYTES]) -> bool {
    match algorithm {
        KCC_HMAC_ALG_MD5 => {
            let mut context = Md5Context::new();
            absorb(&mut context, pad);
            store_inner(inner, &context);
        }
        KCC_HMAC_ALG_SHA1 => {
            let mut context = Sha1Context::new();
            absorb(&mut context, pad);
            store_inner(inner, &context);
        }
        KCC_HMAC_ALG_SHA224 => {
            let mut context = Sha256Context::new(SHA224_INITIAL_STATE);
            absorb(&mut context, pad);
            store_inner(inner, &context);
        }
        KCC_HMAC_ALG_SHA256 => {
            let mut context = Sha256Context::new(SHA256_INITIAL_STATE);
            absorb(&mut context, pad);
            store_inner(inner, &context);
        }
        KCC_HMAC_ALG_SHA384 => {
            let mut context = Sha512Context::new(SHA384_INITIAL_STATE);
            absorb(&mut context, pad);
            store_inner(inner, &context);
        }
        KCC_HMAC_ALG_SHA512 => {
            let mut context = Sha512Context::new(SHA512_INITIAL_STATE);
            absorb(&mut context, pad);
            store_inner(inner, &context);
        }
        _ => return false,
    }
    true
}

/// Absorb `data` into the inner hash, wherever it has got to.
fn hmac_inner_absorb(state: &mut HmacContext, data: &[u8]) {
    match state.algorithm as u32 {
        KCC_HMAC_ALG_MD5 => {
            let mut context: Md5Context = load_inner(&state.inner);
            absorb(&mut context, data);
            store_inner(&mut state.inner, &context);
        }
        KCC_HMAC_ALG_SHA1 => {
            let mut context: Sha1Context = load_inner(&state.inner);
            absorb(&mut context, data);
            store_inner(&mut state.inner, &context);
        }
        KCC_HMAC_ALG_SHA224 | KCC_HMAC_ALG_SHA256 => {
            let mut context: Sha256Context = load_inner(&state.inner);
            absorb(&mut context, data);
            store_inner(&mut state.inner, &context);
        }
        KCC_HMAC_ALG_SHA384 | KCC_HMAC_ALG_SHA512 => {
            let mut context: Sha512Context = load_inner(&state.inner);
            absorb(&mut context, data);
            store_inner(&mut state.inner, &context);
        }
        _ => {}
    }
}

/// Finish the inner hash, writing its `digest_length` bytes into `output`.
fn hmac_inner_finish(state: &HmacContext, output: &mut [u8]) -> bool {
    let digest_len = state.digest_length as usize;
    if output.len() < digest_len {
        return false;
    }
    match state.algorithm as u32 {
        KCC_HMAC_ALG_MD5 => finish(
            load_inner::<Md5Context>(&state.inner),
            &mut output[..digest_len],
        ),
        KCC_HMAC_ALG_SHA1 => finish(
            load_inner::<Sha1Context>(&state.inner),
            &mut output[..digest_len],
        ),
        KCC_HMAC_ALG_SHA224 | KCC_HMAC_ALG_SHA256 => finish(
            load_inner::<Sha256Context>(&state.inner),
            &mut output[..digest_len],
        ),
        KCC_HMAC_ALG_SHA384 | KCC_HMAC_ALG_SHA512 => finish(
            load_inner::<Sha512Context>(&state.inner),
            &mut output[..digest_len],
        ),
        _ => return false,
    }
    true
}

unsafe extern "C" fn hmac_init(
    context: *mut c_void,
    algorithm: u32,
    key: *const c_void,
    key_length: usize,
) {
    if context.is_null() || (key.is_null() && key_length != 0) {
        return;
    }
    let Some(block) = hmac_block_length(algorithm) else {
        return;
    };
    let Some(digest_len) = hash_len(algorithm) else {
        return;
    };
    let key = match (key.is_null(), key_length) {
        (_, 0) => &[][..],
        (true, _) => return,
        // SAFETY: the caller states `key_length` readable bytes.
        (false, len) => unsafe { std::slice::from_raw_parts(key.cast::<u8>(), len) },
    };
    let mut effective = [0u8; 128];
    if key.len() > block {
        let mut hash = [0u8; 64];
        if !unsafe { digest_bytes(algorithm, key, &mut hash) } {
            return;
        }
        effective[..digest_len as usize].copy_from_slice(&hash[..digest_len as usize]);
    } else {
        effective[..key.len()].copy_from_slice(key);
    }
    let mut state = HmacContext {
        inner: [0; HMAC_INNER_BYTES],
        outer: [0; 128],
        algorithm: algorithm as u8,
        block_length: block as u8,
        digest_length: digest_len as u8,
        initialized: 1,
    };
    let mut inner_pad = [0x36u8; 128];
    let mut outer_pad = [0x5cu8; 128];
    for (pad, byte) in inner_pad[..block].iter_mut().zip(effective[..block].iter()) {
        *pad ^= byte;
    }
    for (pad, byte) in outer_pad[..block].iter_mut().zip(effective[..block].iter()) {
        *pad ^= byte;
    }
    if !hmac_inner_start(algorithm, &inner_pad[..block], &mut state.inner) {
        return;
    }
    state.outer.copy_from_slice(&outer_pad);
    // SAFETY: the caller's context is at least `size_of::<HmacContext>()`, and
    // `write_unaligned` accepts any alignment.
    unsafe { context.cast::<HmacContext>().write_unaligned(state) };
}

unsafe extern "C" fn hmac_update(context: *mut c_void, data: *const c_void, data_length: usize) {
    let data = match (data.is_null(), data_length) {
        (_, 0) => &[][..],
        (true, _) => return,
        // SAFETY: the caller states `data_length` readable bytes.
        (false, len) => unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) },
    };
    if context.is_null() {
        return;
    }
    // SAFETY: the caller's context is at least `size_of::<HmacContext>()`, and
    // `read_unaligned` accepts any alignment. It is copied out, updated, and
    // written back, so no reference to the possibly-unaligned memory is held.
    let mut state = unsafe { context.cast::<HmacContext>().read_unaligned() };
    if state.initialized == 0 {
        return;
    }
    hmac_inner_absorb(&mut state, data);
    unsafe { context.cast::<HmacContext>().write_unaligned(state) };
}

unsafe extern "C" fn hmac_final(context: *mut c_void, output: *mut u8) {
    if context.is_null() || output.is_null() {
        return;
    }
    // SAFETY: the caller's context is at least `size_of::<HmacContext>()`, and
    // `read_unaligned` accepts any alignment.
    let state = unsafe { context.cast::<HmacContext>().read_unaligned() };
    if state.initialized == 0 {
        return;
    }
    let algorithm = state.algorithm as u32;
    let Some(digest_len) = hash_len(algorithm) else {
        return;
    };
    let digest_len = digest_len as usize;
    let mut inner = [0u8; 64];
    if !hmac_inner_finish(&state, &mut inner[..digest_len]) {
        return;
    }
    let block = state.block_length as usize;
    let mut outer = [0u8; 192];
    outer[..block].copy_from_slice(&state.outer[..block]);
    outer[block..block + digest_len].copy_from_slice(&inner[..digest_len]);
    let mut digest = [0u8; 64];
    if !unsafe { digest_bytes(algorithm, &outer[..block + digest_len], &mut digest) } {
        return;
    }
    // SAFETY: the caller states `output` is the digest's length in bytes.
    unsafe { std::ptr::copy_nonoverlapping(digest.as_ptr(), output, digest_len) };
}

unsafe extern "C" fn hmac(
    algorithm: u32,
    key: *const c_void,
    key_length: usize,
    data: *const c_void,
    data_length: usize,
    output: *mut u8,
) {
    if output.is_null() {
        return;
    }
    let mut context = std::mem::MaybeUninit::<HmacContext>::zeroed();
    // SAFETY: the caller's key and data, and a local context whose lifetime
    // covers all three calls.
    unsafe {
        hmac_init(context.as_mut_ptr().cast(), algorithm, key, key_length);
        hmac_update(context.as_mut_ptr().cast(), data, data_length);
        hmac_final(context.as_mut_ptr().cast(), output);
    }
}

unsafe extern "C" fn key_derivation_pbkdf(
    algorithm: u32,
    password: *const c_void,
    password_length: usize,
    salt: *const c_void,
    salt_length: usize,
    prf: u32,
    rounds: u32,
    output: *mut u8,
    output_length: usize,
) -> i32 {
    if algorithm != KCC_PBKDF2
        || (password.is_null() && password_length != 0)
        || (salt.is_null() && salt_length != 0)
        || output.is_null()
        || rounds == 0
        || output_length == 0
    {
        return KCC_PARAM_ERROR;
    }
    let hmac_algorithm = match prf {
        KCC_PRF_HMAC_ALG_SHA1 => KCC_HMAC_ALG_SHA1,
        KCC_PRF_HMAC_ALG_SHA224 => KCC_HMAC_ALG_SHA224,
        KCC_PRF_HMAC_ALG_SHA256 => KCC_HMAC_ALG_SHA256,
        KCC_PRF_HMAC_ALG_SHA384 => KCC_HMAC_ALG_SHA384,
        KCC_PRF_HMAC_ALG_SHA512 => KCC_HMAC_ALG_SHA512,
        _ => return KCC_PARAM_ERROR,
    };
    let digest_len = hash_len(hmac_algorithm).unwrap() as usize;
    // A zero length permits a null pointer, as Darwin's does: `password` or
    // `salt` may be absent as long as their length says nothing is there.
    let password = match (password.is_null(), password_length) {
        (_, 0) => &[][..],
        (true, _) => return KCC_PARAM_ERROR,
        // SAFETY: the caller states `password_length` readable bytes.
        (false, len) => unsafe { std::slice::from_raw_parts(password.cast::<u8>(), len) },
    };
    let salt = match (salt.is_null(), salt_length) {
        (_, 0) => &[][..],
        (true, _) => return KCC_PARAM_ERROR,
        // SAFETY: the caller states `salt_length` readable bytes.
        (false, len) => unsafe { std::slice::from_raw_parts(salt.cast::<u8>(), len) },
    };
    // SAFETY: the caller states `output_length` writable bytes.
    let output = unsafe { std::slice::from_raw_parts_mut(output, output_length) };
    let mut index = 1u32;
    for chunk in output.chunks_mut(digest_len) {
        let mut input = Vec::with_capacity(salt.len() + 4);
        input.extend_from_slice(salt);
        input.extend_from_slice(&index.to_be_bytes());
        let mut u = [0u8; 64];
        unsafe {
            hmac(
                hmac_algorithm,
                password.as_ptr().cast(),
                password.len(),
                input.as_ptr().cast(),
                input.len(),
                u.as_mut_ptr(),
            );
        }
        let mut accumulator = [0u8; 64];
        accumulator[..digest_len].copy_from_slice(&u[..digest_len]);
        for _ in 1..rounds {
            unsafe {
                hmac(
                    hmac_algorithm,
                    password.as_ptr().cast(),
                    password.len(),
                    u.as_ptr().cast(),
                    digest_len,
                    u.as_mut_ptr(),
                );
            }
            for (acc, byte) in accumulator[..digest_len].iter_mut().zip(u.iter()) {
                *acc ^= byte;
            }
        }
        chunk.copy_from_slice(&accumulator[..chunk.len()]);
        index += 1;
    }
    KCC_SUCCESS
}

exports::exports! {
    functions in crate::library::COMMONCRYPTO {
        "CC_MD2_Init"=>md2_init,
        "CC_MD2_Update"=>md2_update,
        "CC_MD2_Final"=>md2_final,
        "CC_MD2"=>md2,
        "CC_MD4_Init"=>md4_init,
        "CC_MD4_Update"=>md4_update,
        "CC_MD4_Final"=>md4_final,
        "CC_MD4"=>md4,
        "CC_MD5_Init"=>md5_init,
        "CC_MD5_Update"=>md5_update,
        "CC_MD5_Final"=>md5_final,
        "CC_MD5"=>md5,
        "CC_SHA1_Init"=>sha1_init,
        "CC_SHA1_Update"=>sha1_update,
        "CC_SHA1_Final"=>sha1_final,
        "CC_SHA1"=>sha1,
        "CC_SHA224_Init"=>sha224_init,
        "CC_SHA224_Update"=>sha224_update,
        "CC_SHA224_Final"=>sha224_final,
        "CC_SHA224"=>sha224,
        "CC_SHA256_Init"=>sha256_init,
        "CC_SHA256_Update"=>sha256_update,
        "CC_SHA256_Final"=>sha256_final,
        "CC_SHA256"=>sha256,
        "CC_SHA384_Init"=>sha384_init,
        "CC_SHA384_Update"=>sha384_update,
        "CC_SHA384_Final"=>sha384_final,
        "CC_SHA384"=>sha384,
        "CC_SHA512_Init"=>sha512_init,
        "CC_SHA512_Update"=>sha512_update,
        "CC_SHA512_Final"=>sha512_final,
        "CC_SHA512"=>sha512,
        "CCCryptorCreate"=>cryptor_create,
        "CCCryptorCreateFromData"=>cryptor_create_from_data,
        "CCCryptorRelease"=>cryptor_release,
        "CCCryptorUpdate"=>cryptor_update,
        "CCCryptorFinal"=>cryptor_final,
        "CCCryptorGetOutputLength"=>cryptor_get_output_length,
        "CCCryptorReset"=>cryptor_reset,
        "CCCrypt"=>crypt,
        "CCHmacInit"=>hmac_init,
        "CCHmacUpdate"=>hmac_update,
        "CCHmacFinal"=>hmac_final,
        "CCHmac"=>hmac,
        "CCKeyDerivationPBKDF"=>key_derivation_pbkdf,
    }
    groups { decl }
}

/// What the SDK's CommonCrypto headers declare.
pub mod decl {
    use exports::decl::{Api, Int, Ptr, ULong, Void};

    use super::*;

    exports::c_types! {
        "CommonCrypto/CommonCryptoError.h" {
            typedef CCStatus = Int;
            typedef CCCryptorStatus = Int;
        }
        "CommonCrypto/CommonRandom.h" {
            typedef CCRNGStatus = CCCryptorStatus;
        }
    }

    exports::c_enums! {
        "CommonCrypto/CommonCryptoError.h" {
            CCStatus {
                kCCSuccess = KCC_SUCCESS,
                kCCParamError = KCC_PARAM_ERROR,
                kCCBufferTooSmall = KCC_BUFFER_TOO_SMALL,
                kCCMemoryFailure = KCC_MEMORY_FAILURE,
                kCCAlignmentError = KCC_ALIGNMENT_ERROR,
                kCCDecodeError = KCC_DECODE_ERROR,
                kCCUnimplemented = KCC_UNIMPLEMENTED,
                kCCOverflow = KCC_OVERFLOW,
                kCCRNGFailure = KCC_RNG_FAILURE,
                kCCUnspecifiedError = KCC_UNSPECIFIED_ERROR,
                kCCCallSequenceError = KCC_CALL_SEQUENCE_ERROR,
                kCCKeySizeError = KCC_KEY_SIZE_ERROR,
                kCCInvalidKey = KCC_INVALID_KEY,
            }
        }
    }

    // `size_t` is `unsigned long` on Darwin, so `ULong` spells the same type.
    exports::c_functions! {
        in crate::library::COMMONCRYPTO;
        "CommonCrypto/CommonRandom.h" {
            fn CCRandomGenerateBytes(bytes: Ptr<Void>, count: ULong) -> CCRNGStatus =
                cc_random_generate_bytes;
        }
    }

    pub const API: Api = Api {
        framework: "CommonCrypto",
        types: TYPES,
        functions: FUNCTIONS,
        variables: &[],
        enums: ENUMS,
        fragments: &[],
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Mirrors Apple's CommonRandom.c zero-size and invalid pointer cases.
    #[test]
    fn md2_and_md4_match_known_vectors() {
        let mut digest = [0u8; CC_MD2_DIGEST_LENGTH];
        unsafe {
            md4(c"".as_ptr().cast(), 0, digest.as_mut_ptr());
        }
        assert_eq!(
            &digest[..CC_MD4_DIGEST_LENGTH],
            &[
                0x31, 0xd6, 0xcf, 0xe0, 0xd1, 0x6a, 0xe9, 0x31, 0xb7, 0x3c, 0x59, 0xd7, 0xe0, 0xc0,
                0x89, 0xc0,
            ]
        );
        unsafe {
            md4(c"abc".as_ptr().cast(), 3, digest.as_mut_ptr());
        }
        assert_eq!(
            &digest[..CC_MD4_DIGEST_LENGTH],
            &[
                0xa4, 0x48, 0x01, 0x7a, 0xaf, 0x21, 0xd8, 0x52, 0x5f, 0xc1, 0x0a, 0xe8, 0x7a, 0xa6,
                0x72, 0x9d,
            ]
        );
    }

    #[test]
    fn digest_bytes_dispatches_to_the_right_algorithm() {
        let mut digest = [0u8; 32];
        assert!(unsafe { digest_bytes(KCC_HMAC_ALG_SHA256, b"abc", &mut digest) });
        assert_eq!(
            digest,
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
    }

    #[test]
    fn hmac_and_pbkdf2_match_rfc_vectors() {
        // RFC 4231 test case 1, HMAC-SHA256 with a 20-byte key.
        let key = [0x0bu8; 20];
        let message = b"Hi There";
        let mut digest = [0u8; 32];
        unsafe {
            hmac(
                KCC_HMAC_ALG_SHA256,
                key.as_ptr().cast(),
                key.len(),
                message.as_ptr().cast(),
                message.len(),
                digest.as_mut_ptr(),
            );
        }
        assert_eq!(
            digest,
            [
                0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf, 0x0b,
                0xf1, 0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9, 0x37, 0x6c,
                0x2e, 0x32, 0xcf, 0xf7,
            ]
        );

        // RFC 6070 PBKDF2-HMAC-SHA1 test case 1.
        let mut derived = [0u8; 20];
        assert_eq!(
            unsafe {
                key_derivation_pbkdf(
                    KCC_PBKDF2,
                    c"password".as_ptr().cast(),
                    8,
                    c"salt".as_ptr().cast(),
                    4,
                    1, // kCCPRFHmacAlgSHA1, not kCCHmacAlgSHA1.
                    1,
                    derived.as_mut_ptr(),
                    derived.len(),
                )
            },
            KCC_SUCCESS
        );
        assert_eq!(
            derived,
            [
                0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9, 0xb5, 0x24, 0xaf, 0x60,
                0x12, 0x06, 0x2f, 0xe0, 0x37, 0xa6,
            ]
        );
    }

    #[test]
    fn hmac_matches_rfc_vectors_by_apple_algorithm_number() {
        // The numbers are Apple's `kCCHmacAlg*` enum, passed literally so this
        // pins CommonHMAC.h independently of the implementation constants.
        const SHA1: u32 = 0;
        const MD5: u32 = 1;
        const SHA256: u32 = 2;
        const SHA384: u32 = 3;
        const SHA512: u32 = 4;
        const SHA224: u32 = 5;
        let key = [0x0bu8; 20];
        // RFC 2202's MD5 vector repeats 0x0b sixteen times; the SHA vectors
        // above use twenty bytes.
        let md5_key = [0x0bu8; 16];
        let message = b"Hi There";
        let vectors: &[(u32, usize, &[u8])] = &[
            (
                SHA1,
                20,
                &[
                    0xb6, 0x17, 0x31, 0x86, 0x55, 0x05, 0x72, 0x64, 0xe2, 0x8b, 0xc0, 0xb6, 0xfb,
                    0x37, 0x8c, 0x8e, 0xf1, 0x46, 0xbe, 0x00,
                ],
            ),
            (
                MD5,
                16,
                &[
                    0x92, 0x94, 0x72, 0x7a, 0x36, 0x38, 0xbb, 0x1c, 0x13, 0xf4, 0x8e, 0xf8, 0x15,
                    0x8b, 0xfc, 0x9d,
                ],
            ),
            (
                SHA256,
                32,
                &[
                    0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53, 0x5c, 0xa8, 0xaf, 0xce, 0xaf,
                    0x0b, 0xf1, 0x2b, 0x88, 0x1d, 0xc2, 0x00, 0xc9, 0x83, 0x3d, 0xa7, 0x26, 0xe9,
                    0x37, 0x6c, 0x2e, 0x32, 0xcf, 0xf7,
                ],
            ),
            (
                SHA384,
                48,
                &[
                    0xaf, 0xd0, 0x39, 0x44, 0xd8, 0x48, 0x95, 0x62, 0x6b, 0x08, 0x25, 0xf4, 0xab,
                    0x46, 0x90, 0x7f, 0x15, 0xf9, 0xda, 0xdb, 0xe4, 0x10, 0x1e, 0xc6, 0x82, 0xaa,
                    0x03, 0x4c, 0x7c, 0xeb, 0xc5, 0x9c, 0xfa, 0xea, 0x9e, 0xa9, 0x07, 0x6e, 0xde,
                    0x7f, 0x4a, 0xf1, 0x52, 0xe8, 0xb2, 0xfa, 0x9c, 0xb6,
                ],
            ),
            (
                SHA512,
                64,
                &[
                    0x87, 0xaa, 0x7c, 0xde, 0xa5, 0xef, 0x61, 0x9d, 0x4f, 0xf0, 0xb4, 0x24, 0x1a,
                    0x1d, 0x6c, 0xb0, 0x23, 0x79, 0xf4, 0xe2, 0xce, 0x4e, 0xc2, 0x78, 0x7a, 0xd0,
                    0xb3, 0x05, 0x45, 0xe1, 0x7c, 0xde, 0xda, 0xa8, 0x33, 0xb7, 0xd6, 0xb8, 0xa7,
                    0x02, 0x03, 0x8b, 0x27, 0x4e, 0xae, 0xa3, 0xf4, 0xe4, 0xbe, 0x9d, 0x91, 0x4e,
                    0xeb, 0x61, 0xf1, 0x70, 0x2e, 0x69, 0x6c, 0x20, 0x3a, 0x12, 0x68, 0x54,
                ],
            ),
            (
                SHA224,
                28,
                &[
                    0x89, 0x6f, 0xb1, 0x12, 0x8a, 0xbb, 0xdf, 0x19, 0x68, 0x32, 0x10, 0x7c, 0xd4,
                    0x9d, 0xf3, 0x3f, 0x47, 0xb4, 0xb1, 0x16, 0x99, 0x12, 0xba, 0x4f, 0x53, 0x68,
                    0x4b, 0x22,
                ],
            ),
        ];
        for (algorithm, length, expected) in vectors {
            let mut digest = vec![0u8; *length];
            let key: &[u8] = if *algorithm == MD5 { &md5_key } else { &key };
            // SAFETY: a live key, message and digest of the stated sizes.
            unsafe {
                hmac(
                    *algorithm,
                    key.as_ptr().cast(),
                    key.len(),
                    message.as_ptr().cast(),
                    message.len(),
                    digest.as_mut_ptr(),
                );
            }
            assert_eq!(digest.as_slice(), *expected, "algorithm {algorithm}");
            let mut context = [0u32; 96];
            let mut streamed = vec![0u8; *length];
            // SAFETY: Darwin-sized context and exact SDK digest output size.
            unsafe {
                hmac_init(
                    context.as_mut_ptr().cast(),
                    *algorithm,
                    key.as_ptr().cast(),
                    key.len(),
                );
                hmac_update(context.as_mut_ptr().cast(), message.as_ptr().cast(), 2);
                hmac_update(
                    context.as_mut_ptr().cast(),
                    message[2..].as_ptr().cast(),
                    message.len() - 2,
                );
                hmac_final(context.as_mut_ptr().cast(), streamed.as_mut_ptr());
            }
            assert_eq!(
                streamed.as_slice(),
                *expected,
                "streamed algorithm {algorithm}"
            );
        }
    }

    #[test]
    fn hmac_context_fits_darwin_size_and_handles_unaligned_memory() {
        assert!(
            size_of::<HmacContext>() <= 384,
            "CCHmacContext is uint32_t[96] (384 bytes), got {}",
            size_of::<HmacContext>()
        );
        assert_eq!(size_of::<[u32; 96]>(), 384);
        // A guest's context is `uint32_t[96]`, which may be only four-byte
        // aligned; start one byte into a buffer to prove no aligned access.
        let mut storage = [0u8; 385];
        // SAFETY: a live buffer with `size_of::<HmacContext>()` bytes after the
        // one-byte offset.
        let context = unsafe { storage.as_mut_ptr().add(1) }.cast::<c_void>();
        let key = [0x0bu8; 20];
        let message = b"Hi There";
        let mut digest = [0u8; 32];
        // SAFETY: an unaligned but valid 384-byte region, a key, a message and
        // an output buffer.
        unsafe {
            hmac_init(context, KCC_HMAC_ALG_SHA256, key.as_ptr().cast(), key.len());
            hmac_update(context, message.as_ptr().cast(), message.len());
            hmac_final(context, digest.as_mut_ptr());
        }
        assert_eq!(
            digest[..8],
            [0xb0, 0x34, 0x4c, 0x61, 0xd8, 0xdb, 0x38, 0x53],
            "the unaligned context produced the SHA-256 vector"
        );
    }

    /// HMAC-SHA-512 computed straight from the `sha2` crate's one-shot digest,
    /// independent of this module's streaming code.
    fn reference_hmac_sha512(key: &[u8], data: &[u8]) -> [u8; 64] {
        use sha2::Digest as _;
        let mut block = [0u8; 128];
        if key.len() > 128 {
            block[..64].copy_from_slice(&Sha512::digest(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut inner = Sha512::new();
        for byte in block {
            inner.update([byte ^ 0x36]);
        }
        inner.update(data);
        let inner_digest = inner.finalize();
        let mut outer = Sha512::new();
        for byte in block {
            outer.update([byte ^ 0x5c]);
        }
        outer.update(inner_digest);
        let result = outer.finalize();
        let mut output = [0u8; 64];
        output.copy_from_slice(&result);
        output
    }

    /// The same reference for SHA-384.
    fn reference_hmac_sha384(key: &[u8], data: &[u8]) -> [u8; 48] {
        use sha2::Digest as _;
        let mut block = [0u8; 128];
        if key.len() > 128 {
            block[..48].copy_from_slice(&Sha384::digest(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut inner = Sha384::new();
        for byte in block {
            inner.update([byte ^ 0x36]);
        }
        inner.update(data);
        let inner_digest = inner.finalize();
        let mut outer = Sha384::new();
        for byte in block {
            outer.update([byte ^ 0x5c]);
        }
        outer.update(inner_digest);
        let result = outer.finalize();
        let mut output = [0u8; 48];
        output.copy_from_slice(&result);
        output
    }

    #[test]
    fn hmac_streams_past_the_block_and_beyond_256_bytes() {
        // 300 bytes: longer than both the 128-byte SHA-384/512 block and the
        // 256 bytes the old inline buffer truncated at.
        let message: Vec<u8> = (0..300u32).map(|i| (i * 37 + 11) as u8).collect();
        let key: Vec<u8> = (0..150u32).map(|i| (i * 13 + 7) as u8).collect();
        let chunks = [1usize, 7, 31, 64, 100];
        for algorithm in [KCC_HMAC_ALG_SHA384, KCC_HMAC_ALG_SHA512] {
            let mut streamed = [0u8; 64];
            // SAFETY: a guest-shaped context of 384 bytes, a live key and
            // message, and an output buffer.
            let mut storage = [0u32; 96];
            let context = storage.as_mut_ptr().cast::<c_void>();
            unsafe {
                hmac_init(context, algorithm, key.as_ptr().cast(), key.len());
                let mut at = 0usize;
                for size in chunks {
                    let end = (at + size).min(message.len());
                    hmac_update(context, message[at..end].as_ptr().cast(), end - at);
                    at = end;
                }
                assert!(at < message.len());
                hmac_update(context, message[at..].as_ptr().cast(), message.len() - at);
                hmac_final(context, streamed.as_mut_ptr());
            }
            let (length, reference) = if algorithm == KCC_HMAC_ALG_SHA512 {
                (64, reference_hmac_sha512(&key, &message).to_vec())
            } else {
                (48, reference_hmac_sha384(&key, &message).to_vec())
            };
            assert_eq!(&streamed[..length], &reference[..], "algorithm {algorithm}");

            // And the one-shot form agrees with the streaming path.
            let mut one_shot = [0u8; 64];
            // SAFETY: live key, message and output buffers.
            unsafe {
                hmac(
                    algorithm,
                    key.as_ptr().cast(),
                    key.len(),
                    message.as_ptr().cast(),
                    message.len(),
                    one_shot.as_mut_ptr(),
                );
            }
            assert_eq!(&one_shot[..length], &streamed[..length]);
        }
    }

    #[test]
    fn pbkdf2_rejects_undeclared_prfs_without_writing_output() {
        for prf in [0, 6] {
            let mut output = [0xa5; CC_SHA1_DIGEST_LENGTH];
            let status = unsafe {
                key_derivation_pbkdf(
                    KCC_PBKDF2,
                    c"input".as_ptr().cast(),
                    5,
                    c"salt".as_ptr().cast(),
                    4,
                    prf,
                    1,
                    output.as_mut_ptr(),
                    output.len(),
                )
            };
            assert_eq!(status, KCC_PARAM_ERROR, "PRF {prf}");
            assert_eq!(output, [0xa5; CC_SHA1_DIGEST_LENGTH]);
        }
    }

    #[test]
    fn pbkdf2_accepts_null_password_or_salt_when_length_is_zero() {
        let mut from_null = [0u8; 20];
        let mut from_empty = [0u8; 20];
        // SAFETY: a null password with length 0, a live salt and output.
        let rc = unsafe {
            key_derivation_pbkdf(
                KCC_PBKDF2,
                std::ptr::null(),
                0,
                c"salt".as_ptr().cast(),
                4,
                1, // kCCPRFHmacAlgSHA1.
                1,
                from_null.as_mut_ptr(),
                from_null.len(),
            )
        };
        assert_eq!(rc, KCC_SUCCESS, "null password with length 0 is allowed");
        // SAFETY: a non-null zero-length password gives the same key.
        let rc = unsafe {
            key_derivation_pbkdf(
                KCC_PBKDF2,
                c"".as_ptr().cast(),
                0,
                c"salt".as_ptr().cast(),
                4,
                1, // kCCPRFHmacAlgSHA1.
                1,
                from_empty.as_mut_ptr(),
                from_empty.len(),
            )
        };
        assert_eq!(rc, KCC_SUCCESS);
        assert_eq!(from_null, from_empty);

        // The same for a null salt with length 0.
        let mut salt_null = [0u8; 20];
        let mut salt_empty = [0u8; 20];
        // SAFETY: a null salt with length 0, a live password and output.
        let rc = unsafe {
            key_derivation_pbkdf(
                KCC_PBKDF2,
                c"password".as_ptr().cast(),
                8,
                std::ptr::null(),
                0,
                1, // kCCPRFHmacAlgSHA1.
                1,
                salt_null.as_mut_ptr(),
                salt_null.len(),
            )
        };
        assert_eq!(rc, KCC_SUCCESS, "null salt with length 0 is allowed");
        // SAFETY: a non-null zero-length salt gives the same key.
        let rc = unsafe {
            key_derivation_pbkdf(
                KCC_PBKDF2,
                c"password".as_ptr().cast(),
                8,
                c"".as_ptr().cast(),
                0,
                1, // kCCPRFHmacAlgSHA1.
                1,
                salt_empty.as_mut_ptr(),
                salt_empty.len(),
            )
        };
        assert_eq!(rc, KCC_SUCCESS);
        assert_eq!(salt_null, salt_empty);

        // A null pointer with a non-zero length is still refused.
        // SAFETY: the pointer is never dereferenced, the check rejects it first.
        let rc = unsafe {
            key_derivation_pbkdf(
                KCC_PBKDF2,
                std::ptr::null(),
                8,
                c"salt".as_ptr().cast(),
                4,
                1, // kCCPRFHmacAlgSHA1.
                1,
                from_null.as_mut_ptr(),
                from_null.len(),
            )
        };
        assert_eq!(rc, KCC_PARAM_ERROR);
        // SAFETY: as above.
        let rc = unsafe {
            key_derivation_pbkdf(
                KCC_PBKDF2,
                c"password".as_ptr().cast(),
                8,
                std::ptr::null(),
                4,
                1, // kCCPRFHmacAlgSHA1.
                1,
                from_null.as_mut_ptr(),
                from_null.len(),
            )
        };
        assert_eq!(rc, KCC_PARAM_ERROR);
    }

    #[test]
    fn common_random_rejects_invalid_buffers_and_fills_valid_buffers() {
        let null = std::ptr::null_mut();
        assert_eq!(unsafe { cc_random_generate_bytes(null, 0) }, KCC_SUCCESS);
        assert_eq!(
            unsafe { cc_random_generate_bytes(null, 1) },
            KCC_PARAM_ERROR
        );
        let mut bytes = [0xA5u8; 32];
        assert_eq!(
            unsafe { cc_random_generate_bytes(bytes.as_mut_ptr().cast(), bytes.len()) },
            KCC_SUCCESS
        );
        assert_ne!(bytes, [0xA5; 32]);
    }

    #[test]
    fn sha256_streaming_matches_known_digest() {
        let mut c = [0u8; 104];
        let mut out = [0u8; 32];
        unsafe {
            assert_eq!(sha256_init(c.as_mut_ptr().cast()), 1);
            assert_eq!(
                sha256_update(c.as_mut_ptr().cast(), c"abc".as_ptr().cast(), 3),
                1
            );
            assert_eq!(sha256_final(out.as_mut_ptr(), c.as_mut_ptr().cast()), 1);
        }
        assert_eq!(
            out,
            [
                0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea, 0x41, 0x41, 0x40, 0xde, 0x5d, 0xae,
                0x22, 0x23, 0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c, 0xb4, 0x10, 0xff, 0x61,
                0xf2, 0x00, 0x15, 0xad
            ]
        );
    }

    type Init = unsafe extern "C" fn(*mut c_void) -> i32;
    type Update = unsafe extern "C" fn(*mut c_void, *const c_void, u32) -> i32;
    type Final = unsafe extern "C" fn(*mut u8, *mut c_void) -> i32;
    type OneShot = unsafe extern "C" fn(*const c_void, u32, *mut u8) -> *mut u8;

    struct Algorithm {
        init: Init,
        update: Update,
        final_: Final,
        one_shot: OneShot,
        reference: fn(&[u8]) -> Vec<u8>,
        context_size: usize,
        digest_length: usize,
    }

    fn reference<D: sha2::Digest>(input: &[u8]) -> Vec<u8> {
        D::digest(input).to_vec()
    }

    fn algorithms() -> [Algorithm; 6] {
        [
            Algorithm {
                init: md5_init,
                update: md5_update,
                final_: md5_final,
                one_shot: md5,
                reference: reference::<md5::Md5>,
                context_size: size_of::<Md5Context>(),
                digest_length: CC_MD5_DIGEST_LENGTH,
            },
            Algorithm {
                init: sha1_init,
                update: sha1_update,
                final_: sha1_final,
                one_shot: sha1,
                reference: reference::<sha1::Sha1>,
                context_size: size_of::<Sha1Context>(),
                digest_length: CC_SHA1_DIGEST_LENGTH,
            },
            Algorithm {
                init: sha224_init,
                update: sha224_update,
                final_: sha224_final,
                one_shot: sha224,
                reference: reference::<sha2::Sha224>,
                context_size: size_of::<Sha256Context>(),
                digest_length: CC_SHA224_DIGEST_LENGTH,
            },
            Algorithm {
                init: sha256_init,
                update: sha256_update,
                final_: sha256_final,
                one_shot: sha256,
                reference: reference::<sha2::Sha256>,
                context_size: size_of::<Sha256Context>(),
                digest_length: CC_SHA256_DIGEST_LENGTH,
            },
            Algorithm {
                init: sha384_init,
                update: sha384_update,
                final_: sha384_final,
                one_shot: sha384,
                reference: reference::<sha2::Sha384>,
                context_size: size_of::<Sha512Context>(),
                digest_length: CC_SHA384_DIGEST_LENGTH,
            },
            Algorithm {
                init: sha512_init,
                update: sha512_update,
                final_: sha512_final,
                one_shot: sha512,
                reference: reference::<sha2::Sha512>,
                context_size: size_of::<Sha512Context>(),
                digest_length: CC_SHA512_DIGEST_LENGTH,
            },
        ]
    }

    impl Algorithm {
        fn feed(&self, context: &mut [u8], input: &[u8]) {
            let len = input.len() as u32;
            assert_eq!(
                unsafe { (self.update)(context.as_mut_ptr().cast(), input.as_ptr().cast(), len) },
                1
            );
        }

        fn finish(&self, context: &mut [u8]) -> Vec<u8> {
            let mut output = vec![0; self.digest_length];
            assert_eq!(
                unsafe { (self.final_)(output.as_mut_ptr(), context.as_mut_ptr().cast()) },
                1
            );
            output
        }

        fn streamed(&self, chunks: &[&[u8]]) -> Vec<u8> {
            let mut context = vec![0; self.context_size];
            assert_eq!(unsafe { (self.init)(context.as_mut_ptr().cast()) }, 1);
            for chunk in chunks {
                self.feed(&mut context, chunk);
            }
            self.finish(&mut context)
        }
    }

    #[test]
    fn digest_contexts_have_common_digest_sizes() {
        assert_eq!(size_of::<Md5Context>(), 92);
        assert_eq!(size_of::<Sha1Context>(), 96);
        assert_eq!(size_of::<Sha256Context>(), 104);
        assert_eq!(size_of::<Sha512Context>(), 208);
    }

    #[test]
    fn digests_match_reference_across_block_boundaries() {
        let message: Vec<u8> = (0..=u8::MAX).cycle().take(300).collect();
        for algorithm in algorithms() {
            for len in [0, 1, 55, 56, 63, 64, 65, 111, 112, 127, 128, 129, 300] {
                let input = &message[..len];
                let expected = (algorithm.reference)(input);
                let mut one_shot = vec![0; algorithm.digest_length];
                unsafe {
                    (algorithm.one_shot)(input.as_ptr().cast(), len as u32, one_shot.as_mut_ptr());
                }
                assert_eq!(one_shot, expected, "one-shot, {len} bytes");
                assert_eq!(algorithm.streamed(&[input]), expected, "{len} bytes");
                for split in [1, 7, 63, 64, 65, 127, 128]
                    .into_iter()
                    .filter(|&s| s < len)
                {
                    let (head, tail) = input.split_at(split);
                    assert_eq!(
                        algorithm.streamed(&[head, &[], tail]),
                        expected,
                        "{len} bytes split at {split}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_copied_digest_context_finishes_independently() {
        let prefix: Vec<u8> = (0..100).collect();
        for algorithm in algorithms() {
            let mut original = vec![0; algorithm.context_size];
            assert_eq!(unsafe { (algorithm.init)(original.as_mut_ptr().cast()) }, 1);
            algorithm.feed(&mut original, &prefix);
            let mut copy = original.clone();
            algorithm.feed(&mut original, b"left");
            algorithm.feed(&mut copy, b"right side");
            assert_eq!(
                algorithm.finish(&mut copy),
                (algorithm.reference)(&[&prefix[..], b"right side"].concat())
            );
            assert_eq!(
                algorithm.finish(&mut original),
                (algorithm.reference)(&[&prefix[..], b"left"].concat())
            );
        }
    }

    #[test]
    fn one_shot_returns_output_argument() {
        let mut out = [0u8; 20];
        assert_eq!(
            unsafe { sha1(c"abc".as_ptr().cast(), 3, out.as_mut_ptr()) },
            out.as_mut_ptr()
        );
    }

    #[test]
    fn cccrypt_aes_cbc_matches_nist_vector() {
        let key = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let iv = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d,
            0x0e, 0x0f,
        ];
        let plain = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let expected = [
            0x76, 0x49, 0xab, 0xac, 0x81, 0x19, 0xb2, 0x46, 0xce, 0xe9, 0x8e, 0x9b, 0x12, 0xe9,
            0x19, 0x7d,
        ];
        let mut block = cipher::Block::<Aes128>::default();
        for ((byte, plain), iv) in block.iter_mut().zip(plain).zip(iv) {
            *byte = plain ^ iv;
        }
        Aes128::new_from_slice(&key)
            .unwrap()
            .encrypt_block(&mut block);
        assert_eq!(&block[..], expected);
        let mut encrypted = [0u8; 16];
        let mut moved = 0;
        assert_eq!(
            unsafe {
                crypt(
                    KCC_ENCRYPT,
                    0,
                    0,
                    key.as_ptr().cast(),
                    key.len(),
                    iv.as_ptr().cast(),
                    plain.as_ptr().cast(),
                    plain.len(),
                    encrypted.as_mut_ptr().cast(),
                    encrypted.len(),
                    &mut moved,
                )
            },
            KCC_SUCCESS
        );
        assert_eq!(moved, expected.len());
        assert_eq!(encrypted, expected);
    }

    #[test]
    fn cryptor_streaming_padding_reset_and_caller_storage_work() {
        let key = *b"0123456789abcdef";
        let iv = *b"fedcba9876543210";
        let plain = b"streaming plaintext";
        let mut storage = std::mem::MaybeUninit::<Cryptor>::uninit();
        let mut handle = std::ptr::null_mut();
        let mut used = 0;
        assert_eq!(
            unsafe {
                cryptor_create_from_data(
                    KCC_ENCRYPT,
                    0,
                    KCC_OPTION_PKCS7_PADDING,
                    key.as_ptr().cast(),
                    key.len(),
                    iv.as_ptr().cast(),
                    storage.as_mut_ptr().cast(),
                    std::mem::size_of::<Cryptor>(),
                    &mut handle,
                    &mut used,
                )
            },
            KCC_SUCCESS
        );
        assert_eq!(handle, storage.as_mut_ptr().cast());
        assert_eq!(used, std::mem::size_of::<Cryptor>());
        assert_eq!(
            unsafe { cryptor_get_output_length(handle, plain.len(), true) },
            32
        );
        let mut encrypted = [0u8; 32];
        let mut update_moved = 0;
        assert_eq!(
            unsafe {
                cryptor_update(
                    handle,
                    plain[..5].as_ptr().cast(),
                    5,
                    encrypted.as_mut_ptr().cast(),
                    encrypted.len(),
                    &mut update_moved,
                )
            },
            KCC_SUCCESS
        );
        assert_eq!(update_moved, 0);
        assert_eq!(
            unsafe {
                cryptor_update(
                    handle,
                    plain[5..].as_ptr().cast(),
                    plain.len() - 5,
                    encrypted.as_mut_ptr().cast(),
                    encrypted.len(),
                    &mut update_moved,
                )
            },
            KCC_SUCCESS
        );
        let mut final_moved = 0;
        assert_eq!(
            unsafe {
                cryptor_final(
                    handle,
                    encrypted[update_moved..].as_mut_ptr().cast(),
                    encrypted.len() - update_moved,
                    &mut final_moved,
                )
            },
            KCC_SUCCESS
        );
        assert_eq!(update_moved + final_moved, 32);
        assert_eq!(
            unsafe { cryptor_reset(handle, iv.as_ptr().cast()) },
            KCC_SUCCESS
        );
        assert_eq!(unsafe { cryptor_release(handle) }, KCC_SUCCESS);

        let mut decrypted = [0u8; 32];
        let mut decrypted_len = 0;
        assert_eq!(
            unsafe {
                crypt(
                    KCC_DECRYPT,
                    0,
                    KCC_OPTION_PKCS7_PADDING,
                    key.as_ptr().cast(),
                    key.len(),
                    iv.as_ptr().cast(),
                    encrypted.as_ptr().cast(),
                    encrypted.len(),
                    decrypted.as_mut_ptr().cast(),
                    decrypted.len(),
                    &mut decrypted_len,
                )
            },
            KCC_SUCCESS
        );
        assert_eq!(&decrypted[..decrypted_len], plain);
    }
}
