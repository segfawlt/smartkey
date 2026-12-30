//! Pure-Rust lazy `d = 96` word + deterministic-affix causal-conv dual-encoder (`SKNC` v1).
//!
//! Zero C/C++ `-sys` ML dependencies. Designed to run strictly in Step 5 for non-trivial
//! fuzzy candidates with `0.0 µs` overhead on Steps 0–4b fast paths and zero heap allocations
//! in runtime inference (`encode_context`, `score_candidates`).

use std::collections::{BTreeMap, HashMap};

use fst::{Map, MapBuilder, Streamer};

pub const NEURAL_MAGIC: [u8; 4] = *b"SKNC";
pub const NEURAL_VERSION: u8 = 1;
pub const EMBED_DIM: usize = 96;
pub const MAX_CONTEXT_LEN: usize = 9;
const LEGACY_MAX_CONTEXT_LEN: usize = 10;
const MAX_SCALE_MAG: f32 = 1e3;
const MAX_PARAM_MAG: f32 = 1e4;
pub const AFFIX_BUCKETS: usize = 4096;
pub const CONV_KERNEL: usize = 3;
pub const NUM_CONV_BLOCKS: usize = 2;
pub const MAX_VOCAB_SIZE: usize = 16_384;
pub const MAX_SCORE_CANDIDATES: usize = 8;

const HEADER_BYTES: usize = 32;
const BLOCK_DILATIONS: [usize; NUM_CONV_BLOCKS] = [1, 3];
const MAX_AFFIX_SLOTS: usize = 128;

const CANONICAL_PREFIX_OFFSET: usize = 0;
const HASH_PREFIX_OFFSET: usize = 96;
const HASH_PREFIX_BUCKETS: usize = 416;
const CANONICAL_SUFFIX_OFFSET: usize = 512;
const HASH_SUFFIX_OFFSET: usize = 608;
const HASH_SUFFIX_BUCKETS: usize = 416;
const SHAPE_LEN_OFFSET: usize = 1024;
const SHAPE_FLAG_OFFSET: usize = 1040;
const SHAPE_START_BG_OFFSET: usize = 1072;
const SHAPE_START_BG_BUCKETS: usize = 40;
const SHAPE_END_BG_OFFSET: usize = 1112;
const SHAPE_END_BG_BUCKETS: usize = 40;
const SUBWORD_NGRAM_OFFSET: usize = 1152;
const SUBWORD_NGRAM_BUCKETS: usize = 2944;

const CANONICAL_PREFIXES: &[&str] = &[
    "un", "re", "in", "im", "il", "ir", "dis", "mis", "non", "pre", "pro", "sub", "sup", "super",
    "inter", "intra", "trans", "auto", "over", "under", "out", "anti", "de", "ex", "en", "em",
    "co", "con", "com", "per", "bi", "tri", "multi", "mono", "poly", "semi", "mini", "micro",
    "macro", "meta", "post", "fore", "mid", "self", "tele", "bio", "geo", "hyper", "ultra",
    "pseudo", "counter", "cyber",
];

const CANONICAL_SUFFIXES: &[&str] = &[
    "s", "es", "ies", "ed", "ied", "ing", "er", "ers", "est", "ly", "ily", "ment", "ness",
    "less", "ful", "able", "ible", "tion", "sion", "ation", "ition", "ency", "ancy", "ence",
    "ance", "ity", "ty", "ive", "ous", "ious", "al", "ial", "ual", "ic", "ical", "ize", "ise",
    "ify", "ish", "ship", "hood", "ward", "wise", "ary", "ory", "ery", "ant", "ent", "ist",
    "ism", "age", "ure", "dom", "ling", "'s", "'t", "'re", "'ve", "'ll", "'d", "'m",
];

#[inline]
fn fnv1a_prefixed(tag: &[u8], data: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in tag {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= 0xff;
    hash = hash.wrapping_mul(0x0100_0000_01b3);
    for &b in data {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[inline]
fn to_lower_stack<'a>(w: &'a str, buf: &'a mut [u8; 256]) -> &'a str {
    if w.is_ascii() {
        if !w.bytes().any(|b| b.is_ascii_uppercase()) {
            return w;
        }
        let n = w.len().min(buf.len());
        for (dst, &src) in buf[..n].iter_mut().zip(&w.as_bytes()[..n]) {
            *dst = src.to_ascii_lowercase();
        }
        return std::str::from_utf8(&buf[..n]).unwrap_or("");
    }
    let mut written = 0usize;
    for ch in w.chars() {
        let ch = match ch {
            '’' | '‘' => '\'',
            other => other,
        };
        for lc in ch.to_lowercase() {
            let mut tmp = [0u8; 4];
            let s = lc.encode_utf8(&mut tmp);
            if written + s.len() > buf.len() {
                return std::str::from_utf8(&buf[..written]).unwrap_or("");
            }
            buf[written..written + s.len()].copy_from_slice(s.as_bytes());
            written += s.len();
        }
    }
    std::str::from_utf8(&buf[..written]).unwrap_or("")
}

#[inline]
fn push_slot(slots: &mut [u16; MAX_AFFIX_SLOTS], len: &mut usize, slot: usize) {
    if *len < MAX_AFFIX_SLOTS && slot < AFFIX_BUCKETS {
        slots[*len] = slot as u16;
        *len += 1;
    }
}

#[inline]
fn is_vowel_char(ch: char) -> bool {
    matches!(ch, 'a' | 'e' | 'i' | 'o' | 'u' | 'y')
}

/// Extracts deduplicated deterministic affix + word-shape + subword n-gram slot indices
/// in `[0..4096)` into a caller-provided stack buffer with zero heap allocations.
pub(crate) fn extract_affix_slots(lower_word: &str, slots: &mut [u16; MAX_AFFIX_SLOTS]) -> usize {
    if lower_word.is_empty() {
        return 0;
    }
    let mut len = 0usize;

    if lower_word.is_ascii() {
        let bytes = lower_word.as_bytes();
        let wlen = bytes.len();

        // 1. Canonical prefixes [0..96) & fallback hashed prefixes [96..512)
        let mut matched_prefix_lens = [false; 8];
        for (idx, &pref) in CANONICAL_PREFIXES.iter().enumerate() {
            let plen = pref.len();
            if wlen >= plen + 2 && lower_word.starts_with(pref) {
                push_slot(slots, &mut len, CANONICAL_PREFIX_OFFSET + idx);
                if plen < matched_prefix_lens.len() {
                    matched_prefix_lens[plen] = true;
                }
            }
        }
        for plen in 2..=4 {
            if wlen >= plen + 2 && !matched_prefix_lens[plen] {
                let slice = &bytes[..plen];
                let bucket = HASH_PREFIX_OFFSET
                    + (fnv1a_prefixed(b"p", slice) % HASH_PREFIX_BUCKETS as u64) as usize;
                push_slot(slots, &mut len, bucket);
            }
        }

        // 2. Canonical suffixes [512..608) & fallback hashed suffixes [608..1024)
        let mut matched_suffix_lens = [false; 8];
        for (idx, &suf) in CANONICAL_SUFFIXES.iter().enumerate() {
            let slen = suf.len();
            let min_stem = if suf.starts_with('\'') { 1 } else { 2 };
            if wlen >= slen + min_stem && lower_word.ends_with(suf) {
                push_slot(slots, &mut len, CANONICAL_SUFFIX_OFFSET + idx);
                if slen < matched_suffix_lens.len() {
                    matched_suffix_lens[slen] = true;
                }
            }
        }
        for slen in 2..=4 {
            if wlen >= slen + 2 && !matched_suffix_lens[slen] {
                let slice = &bytes[wlen - slen..];
                let bucket = HASH_SUFFIX_OFFSET
                    + (fnv1a_prefixed(b"s", slice) % HASH_SUFFIX_BUCKETS as u64) as usize;
                push_slot(slots, &mut len, bucket);
            }
        }
    }

    // 3. Word-shape slots [1024..1152)
    let mut char_count = 0usize;
    let mut vowel_count = 0usize;
    let mut first_char = '\0';
    let mut last_char = '\0';
    let mut prev_char = '\0';
    let mut has_double = false;
    let mut has_apostrophe = false;
    let mut all_ascii_alpha = true;
    let mut second_char = '\0';
    let mut second_last_char = '\0';

    for ch in lower_word.chars() {
        if char_count == 0 {
            first_char = ch;
        } else if char_count == 1 {
            second_char = ch;
        }
        if char_count > 0 && ch == prev_char {
            has_double = true;
        }
        if ch == '\'' || ch == '’' {
            has_apostrophe = true;
        }
        if !ch.is_ascii_alphabetic() {
            all_ascii_alpha = false;
        }
        if is_vowel_char(ch) {
            vowel_count += 1;
        }
        second_last_char = last_char;
        last_char = ch;
        prev_char = ch;
        char_count += 1;
    }

    push_slot(slots, &mut len, SHAPE_LEN_OFFSET + char_count.min(15));

    if is_vowel_char(first_char) {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET);
    }
    if is_vowel_char(last_char) {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 1);
    }
    if last_char == 's' {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 2);
    }
    if last_char == 'y' {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 3);
    }
    if last_char == 'e' {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 4);
    }
    if last_char == 'd' {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 5);
    }
    if last_char == 'n' {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 6);
    }
    if last_char == 't' {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 7);
    }
    if has_apostrophe {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 8);
    }
    if has_double {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 9);
    }
    if all_ascii_alpha {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 10);
    }
    if char_count <= 3 {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 11);
    }
    if char_count >= 8 {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 12);
    }
    if char_count > 0 {
        let vr = (vowel_count as f32) / (char_count as f32);
        let vr_slot = if vr < 0.25 {
            13
        } else if vr <= 0.45 {
            14
        } else {
            15
        };
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + vr_slot);
    }
    if lower_word.ends_with("ly") {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 16);
    }
    if lower_word.ends_with("ed") {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 17);
    }
    if lower_word.ends_with("ing") {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 18);
    }
    if lower_word.ends_with("tion") || lower_word.ends_with("sion") {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 19);
    }
    if lower_word.ends_with("cy") {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 20);
    }
    if lower_word.ends_with("nt") {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 21);
    }
    if !lower_word.is_ascii() {
        push_slot(slots, &mut len, SHAPE_FLAG_OFFSET + 22);
    }

    if char_count >= 2 {
        let mut bg_buf = [0u8; 8];
        let s1 = first_char.encode_utf8(&mut bg_buf[..4]).len();
        let s2 = second_char.encode_utf8(&mut bg_buf[s1..s1 + 4]).len();
        let sb = SHAPE_START_BG_OFFSET
            + (fnv1a_prefixed(b"sb", &bg_buf[..s1 + s2]) % SHAPE_START_BG_BUCKETS as u64) as usize;
        push_slot(slots, &mut len, sb);

        let e1 = second_last_char.encode_utf8(&mut bg_buf[..4]).len();
        let e2 = last_char.encode_utf8(&mut bg_buf[e1..e1 + 4]).len();
        let eb = SHAPE_END_BG_OFFSET
            + (fnv1a_prefixed(b"eb", &bg_buf[..e1 + e2]) % SHAPE_END_BG_BUCKETS as u64) as usize;
        push_slot(slots, &mut len, eb);
    }

    // 4. Open subword n-gram slots [1152..4096) over "^" + lower_word + "$"
    if lower_word.is_ascii() {
        let mut padded = [0u8; 258];
        let copy_len = lower_word.len().min(256);
        padded[0] = b'^';
        padded[1..1 + copy_len].copy_from_slice(&lower_word.as_bytes()[..copy_len]);
        padded[1 + copy_len] = b'$';
        let total = copy_len + 2;
        for n in [3usize, 4usize] {
            if total >= n {
                for start in 0..=(total - n) {
                    if len >= MAX_AFFIX_SLOTS {
                        break;
                    }
                    let gram = &padded[start..start + n];
                    let bucket = SUBWORD_NGRAM_OFFSET
                        + (fnv1a_prefixed(b"g", gram) % SUBWORD_NGRAM_BUCKETS as u64) as usize;
                    push_slot(slots, &mut len, bucket);
                }
            }
        }
    } else {
        let mut chars_buf = ['\0'; 64];
        chars_buf[0] = '^';
        let mut total = 1usize;
        for ch in lower_word.chars() {
            if total >= 63 {
                break;
            }
            chars_buf[total] = ch;
            total += 1;
        }
        chars_buf[total] = '$';
        total += 1;

        let mut utf8_buf = [0u8; 16];
        for n in [3usize, 4usize] {
            if total >= n {
                for start in 0..=(total - n) {
                    if len >= MAX_AFFIX_SLOTS {
                        break;
                    }
                    let mut pos = 0usize;
                    for &ch in &chars_buf[start..start + n] {
                        let s = ch.encode_utf8(&mut utf8_buf[pos..pos + 4]).len();
                        pos += s;
                    }
                    let bucket = SUBWORD_NGRAM_OFFSET
                        + (fnv1a_prefixed(b"g", &utf8_buf[..pos]) % SUBWORD_NGRAM_BUCKETS as u64)
                            as usize;
                    push_slot(slots, &mut len, bucket);
                }
            }
        }
    }

    if len > 1 {
        slots[..len].sort_unstable();
        let mut write = 1usize;
        for read in 1..len {
            if slots[read] != slots[write - 1] {
                slots[write] = slots[read];
                write += 1;
            }
        }
        len = write;
    }

    len
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ConvBlock {
    pub dw_weights: [i8; CONV_KERNEL * EMBED_DIM],
    pub dw_scale: f32,
    pub dw_bias: [f32; EMBED_DIM],
    pub pw_weights: Vec<i8>, // EMBED_DIM * EMBED_DIM = 9216
    pub pw_row_scales: [f32; EMBED_DIM],
    pub pw_bias: [f32; EMBED_DIM],
    pub norm_gamma: [f32; EMBED_DIM],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NeuralScores {
    pub scores: [f32; MAX_SCORE_CANDIDATES],
    pub len: usize,
    pub oov_score: f32,
}

impl Default for NeuralScores {
    fn default() -> Self {
        Self {
            scores: [0.0; MAX_SCORE_CANDIDATES],
            len: 0,
            oov_score: 0.0,
        }
    }
}

impl NeuralScores {
    #[inline]
    pub fn as_slice(&self) -> &[f32] {
        &self.scores[..self.len]
    }
}

#[derive(Debug, Clone)]
pub struct NeuralContextModel {
    vocab_size: usize,
    vocab_fst: Map<Vec<u8>>,
    word_emb: Vec<i8>,
    word_channel_scales: [f32; EMBED_DIM],
    word_biases: Vec<f32>,
    affix_emb: Vec<i8>,
    affix_channel_scales: [f32; EMBED_DIM],
    oov_vec: [i8; EMBED_DIM],
    oov_scale: f32,
    oov_bias: f32,
    pos_emb: [i8; MAX_CONTEXT_LEN * EMBED_DIM],
    pos_scale: f32,
    blocks: [ConvBlock; NUM_CONV_BLOCKS],
}

#[inline]
pub(crate) fn dot_i8_96_scalar(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    let mut acc = 0i32;
    for i in 0..EMBED_DIM {
        acc += (a[i] as i32) * (b[i] as i32);
    }
    acc
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn dot_i8_96_avx2(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    use std::arch::x86_64::*;
    let mut acc = _mm256_setzero_si256();
    let ap = a.as_ptr();
    let bp = b.as_ptr();
    let mut offset = 0usize;
    while offset < EMBED_DIM {
        let va8 = _mm_loadu_si128(ap.add(offset) as *const __m128i);
        let vb8 = _mm_loadu_si128(bp.add(offset) as *const __m128i);
        let va16 = _mm256_cvtepi8_epi16(va8);
        let vb16 = _mm256_cvtepi8_epi16(vb8);
        let prod32 = _mm256_madd_epi16(va16, vb16);
        acc = _mm256_add_epi32(acc, prod32);
        offset += 16;
    }
    let hi128 = _mm256_extracti128_si256(acc, 1);
    let lo128 = _mm256_castsi256_si128(acc);
    let sum128 = _mm_add_epi32(lo128, hi128);
    let shuf1 = _mm_shuffle_epi32(sum128, 0b01_00_11_10);
    let sum64 = _mm_add_epi32(sum128, shuf1);
    let shuf2 = _mm_shuffle_epi32(sum64, 0b10_11_00_01);
    let sum32 = _mm_add_epi32(sum64, shuf2);
    _mm_cvtsi128_si32(sum32)
}

#[cfg(target_arch = "aarch64")]
#[inline]
fn dot_i8_96_neon(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    // Baseline ARMv8.0-safe NEON (`vmull_s8` + `vpaddlq_s16` + `vpadalq_s32`) — no ARMv8.2 `dotprod`.
    use std::arch::aarch64::*;
    // SAFETY: NEON is mandatory on all AArch64 targets (`minSdk = 21` ARMv8.0-safe).
    unsafe {
        let mut acc = vdupq_n_s32(0);
        let ap = a.as_ptr();
        let bp = b.as_ptr();
        let mut offset = 0usize;
        while offset < EMBED_DIM {
            let va = vld1q_s8(ap.add(offset));
            let vb = vld1q_s8(bp.add(offset));
            let lo = vmull_s8(vget_low_s8(va), vget_low_s8(vb));
            let hi = vmull_s8(vget_high_s8(va), vget_high_s8(vb));
            acc = vpadalq_s16(acc, lo);
            acc = vpadalq_s16(acc, hi);
            offset += 16;
        }
        vaddvq_s32(acc)
    }
}

#[inline]
pub(crate) fn dot_i8_96(a: &[i8; EMBED_DIM], b: &[i8; EMBED_DIM]) -> i32 {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: Runtime feature check confirmed AVX2 support; pointers span 96 valid bytes.
            return unsafe { dot_i8_96_avx2(a, b) };
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        return dot_i8_96_neon(a, b);
    }
    #[allow(unreachable_code)]
    dot_i8_96_scalar(a, b)
}

#[inline]
fn dot_f32_96(a: &[f32; EMBED_DIM], b: &[f32; EMBED_DIM]) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..EMBED_DIM {
        sum += a[i] * b[i];
    }
    sum
}

#[inline]
fn l2_normalize_96(v: &mut [f32; EMBED_DIM]) {
    let norm_sq: f32 = v.iter().map(|&x| x * x).sum();
    let norm = norm_sq.sqrt();
    if norm < 1e-6 || !norm.is_finite() {
        *v = [0.0; EMBED_DIM];
    } else {
        let inv = 1.0 / norm;
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

fn eval_block_at(
    block: &ConvBlock,
    dilation: usize,
    t: usize,
    read_input: impl Fn(isize) -> Option<[f32; EMBED_DIM]>,
    residual_in: &[f32; EMBED_DIM],
) -> [f32; EMBED_DIM] {
    let mut dw = block.dw_bias;
    for j in 0..CONV_KERNEL {
        let offset = t as isize - ((CONV_KERNEL - 1 - j) as isize) * (dilation as isize);
        if let Some(inp) = read_input(offset) {
            let w_base = j * EMBED_DIM;
            for c in 0..EMBED_DIM {
                dw[c] += (block.dw_weights[w_base + c] as f32) * block.dw_scale * inp[c];
            }
        }
    }
    for v in &mut dw {
        *v = if v.is_finite() { v.max(0.0) } else { 0.0 };
    }

    let max_abs = dw
        .iter()
        .fold(0.0f32, |m, &v| if v.is_finite() { m.max(v) } else { m });
    let q_scale = (max_abs / 127.0).max(1e-8);
    if !q_scale.is_finite() {
        return [0.0; EMBED_DIM];
    }
    let inv_q = 1.0 / q_scale;
    if !inv_q.is_finite() {
        return [0.0; EMBED_DIM];
    }
    let mut q_dw = [0i8; EMBED_DIM];
    for c in 0..EMBED_DIM {
        let scaled = dw[c] * inv_q;
        q_dw[c] = if scaled.is_finite() {
            scaled.round().clamp(-127.0, 127.0) as i8
        } else {
            0
        };
    }

    let mut res = [0.0f32; EMBED_DIM];
    for o in 0..EMBED_DIM {
        let row_start = o * EMBED_DIM;
        let row_slice: &[i8; EMBED_DIM] = block.pw_weights[row_start..row_start + EMBED_DIM]
            .try_into()
            .expect("96-byte pw_weights row");
        let acc = dot_i8_96(row_slice, &q_dw);
        let pw_val = block.pw_bias[o] + (acc as f32) * q_scale * block.pw_row_scales[o];
        let sum = residual_in[o] + pw_val;
        res[o] = if sum.is_finite() { sum } else { 0.0 };
    }

    let mean_sq = res.iter().map(|&v| v * v).sum::<f32>() / (EMBED_DIM as f32);
    if !mean_sq.is_finite() {
        return [0.0; EMBED_DIM];
    }
    let inv_rms = 1.0 / (mean_sq + 1e-6).sqrt();
    if !inv_rms.is_finite() {
        return [0.0; EMBED_DIM];
    }
    let mut out = [0.0f32; EMBED_DIM];
    for c in 0..EMBED_DIM {
        let val = res[c] * inv_rms * block.norm_gamma[c];
        out[c] = if val.is_finite() { val } else { 0.0 };
    }
    out
}

struct ByteCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn read_slice(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "SKNC length overflow".to_string())?;
        if end > self.bytes.len() {
            return Err(format!(
                "SKNC truncated: need {} bytes at offset {}, got {}",
                len,
                self.pos,
                self.bytes.len()
            ));
        }
        let s = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let s = self.read_slice(4)?;
        Ok(u32::from_le_bytes(s.try_into().unwrap()))
    }

    fn read_f32(&mut self, positive_only: bool, max_abs: f32, name: &str) -> Result<f32, String> {
        let s = self.read_slice(4)?;
        let v = f32::from_le_bytes(s.try_into().unwrap());
        if !v.is_finite() || (positive_only && v <= 0.0) || v.abs() > max_abs {
            return Err(format!("invalid SKNC float in {name}: {v}"));
        }
        Ok(v)
    }

    fn read_i8_vec(&mut self, count: usize) -> Result<Vec<i8>, String> {
        let s = self.read_slice(count)?;
        Ok(s.iter().map(|&b| b as i8).collect())
    }

    fn read_i8_array<const N: usize>(&mut self) -> Result<[i8; N], String> {
        let s = self.read_slice(N)?;
        let mut out = [0i8; N];
        for (dst, &src) in out.iter_mut().zip(s.iter()) {
            *dst = src as i8;
        }
        Ok(out)
    }

    fn read_f32_vec(
        &mut self,
        count: usize,
        positive_only: bool,
        max_abs: f32,
        name: &str,
    ) -> Result<Vec<f32>, String> {
        let byte_len = count
            .checked_mul(4)
            .ok_or_else(|| format!("SKNC f32 count overflow in {name}"))?;
        let s = self.read_slice(byte_len)?;
        let mut out = Vec::with_capacity(count);
        for &chunk in s.as_chunks::<4>().0 {
            let v = f32::from_le_bytes(chunk);
            if !v.is_finite() || (positive_only && v <= 0.0) || v.abs() > max_abs {
                return Err(format!("invalid SKNC float in {name}: {v}"));
            }
            out.push(v);
        }
        Ok(out)
    }

    fn read_f32_array<const N: usize>(
        &mut self,
        positive_only: bool,
        non_negative: bool,
        max_abs: f32,
        name: &str,
    ) -> Result<[f32; N], String> {
        let s = self.read_slice(N * 4)?;
        let mut out = [0.0f32; N];
        for (dst, &chunk) in out.iter_mut().zip(s.as_chunks::<4>().0.iter()) {
            let v = f32::from_le_bytes(chunk);
            if !v.is_finite()
                || (positive_only && v <= 0.0)
                || (non_negative && v < 0.0)
                || v.abs() > max_abs
            {
                return Err(format!("invalid SKNC float in {name}: {v}"));
            }
            *dst = v;
        }
        Ok(out)
    }
}

impl NeuralContextModel {
    pub fn vocab_size(&self) -> usize {
        self.vocab_size
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < HEADER_BYTES {
            return Err("SKNC buffer shorter than 32-byte header".to_string());
        }
        if bytes[0..4] != NEURAL_MAGIC {
            return Err("invalid SKNC magic header".to_string());
        }
        let version = bytes[4];
        if version != NEURAL_VERSION {
            return Err(format!("unsupported SKNC version {version}"));
        }
        let embed_dim = bytes[5] as usize;
        if embed_dim != EMBED_DIM {
            return Err(format!(
                "unsupported SKNC embed_dim {embed_dim} (expected {EMBED_DIM})"
            ));
        }
        let max_ctx_len = bytes[6] as usize;
        if max_ctx_len != MAX_CONTEXT_LEN && max_ctx_len != LEGACY_MAX_CONTEXT_LEN {
            return Err(format!(
                "unsupported SKNC max_ctx_len {max_ctx_len} (expected {MAX_CONTEXT_LEN} or {LEGACY_MAX_CONTEXT_LEN})"
            ));
        }
        let num_blocks = bytes[7] as usize;
        if num_blocks != NUM_CONV_BLOCKS {
            return Err(format!(
                "unsupported SKNC num_blocks {num_blocks} (expected {NUM_CONV_BLOCKS})"
            ));
        }

        let mut cur = ByteCursor::new(&bytes[8..]);
        let vocab_size = cur.read_u32()? as usize;
        if !(1..=MAX_VOCAB_SIZE).contains(&vocab_size) {
            return Err(format!(
                "invalid SKNC vocab_size {vocab_size} (expected 1..={MAX_VOCAB_SIZE})"
            ));
        }
        let affix_buckets = cur.read_u32()? as usize;
        if affix_buckets != AFFIX_BUCKETS {
            return Err(format!(
                "invalid SKNC affix_buckets {affix_buckets} (expected {AFFIX_BUCKETS})"
            ));
        }
        let vocab_fst_len = cur.read_u32()? as usize;
        let pos_scale = cur.read_f32(true, MAX_SCALE_MAG, "pos_scale")?;
        let oov_scale = cur.read_f32(true, MAX_SCALE_MAG, "oov_scale")?;
        let oov_bias = cur.read_f32(false, MAX_PARAM_MAG, "oov_bias")?;

        let fst_bytes = cur.read_slice(vocab_fst_len)?.to_vec();
        let vocab_fst = Map::new(fst_bytes).map_err(|e| format!("invalid SKNC vocab FST: {e}"))?;
        {
            let mut vals = vocab_fst.values();
            while let Some(v) = vals.next() {
                if v >= vocab_size as u64 {
                    return Err(format!(
                        "SKNC vocab FST entry index {v} >= vocab_size {vocab_size}"
                    ));
                }
            }
        }

        let word_emb_len = vocab_size
            .checked_mul(EMBED_DIM)
            .ok_or_else(|| "word_emb size overflow".to_string())?;
        let word_emb = cur.read_i8_vec(word_emb_len)?;
        let word_channel_scales =
            cur.read_f32_array::<EMBED_DIM>(true, false, MAX_SCALE_MAG, "word_channel_scales")?;
        let word_biases = cur.read_f32_vec(vocab_size, false, MAX_PARAM_MAG, "word_biases")?;

        let affix_emb = cur.read_i8_vec(AFFIX_BUCKETS * EMBED_DIM)?;
        let affix_channel_scales = cur.read_f32_array::<EMBED_DIM>(
            true,
            false,
            MAX_SCALE_MAG,
            "affix_channel_scales",
        )?;

        let oov_vec = cur.read_i8_array::<EMBED_DIM>()?;
        let pos_emb = cur.read_i8_array::<{ MAX_CONTEXT_LEN * EMBED_DIM }>()?;
        if max_ctx_len == LEGACY_MAX_CONTEXT_LEN {
            let _dead_pos_emb =
                cur.read_slice((LEGACY_MAX_CONTEXT_LEN - MAX_CONTEXT_LEN) * EMBED_DIM)?;
        }

        let mut blocks_vec = Vec::with_capacity(NUM_CONV_BLOCKS);
        for b in 0..NUM_CONV_BLOCKS {
            let dw_weights = cur.read_i8_array::<{ CONV_KERNEL * EMBED_DIM }>()?;
            let dw_scale = cur.read_f32(false, MAX_SCALE_MAG, "dw_scale")?;
            if dw_scale < 0.0 {
                return Err(format!("negative SKNC dw_scale in block {b}: {dw_scale}"));
            }
            let dw_bias = cur.read_f32_array::<EMBED_DIM>(false, false, MAX_PARAM_MAG, "dw_bias")?;
            let pw_weights = cur.read_i8_vec(EMBED_DIM * EMBED_DIM)?;
            let pw_row_scales =
                cur.read_f32_array::<EMBED_DIM>(false, true, MAX_SCALE_MAG, "pw_row_scales")?;
            let pw_bias = cur.read_f32_array::<EMBED_DIM>(false, false, MAX_PARAM_MAG, "pw_bias")?;
            let norm_gamma =
                cur.read_f32_array::<EMBED_DIM>(false, false, MAX_PARAM_MAG, "norm_gamma")?;
            blocks_vec.push(ConvBlock {
                dw_weights,
                dw_scale,
                dw_bias,
                pw_weights,
                pw_row_scales,
                pw_bias,
                norm_gamma,
            });
        }

        let consumed = 8 + cur.pos;
        if consumed != bytes.len() {
            return Err(format!(
                "trailing {} bytes after SKNC payload",
                bytes.len() - consumed
            ));
        }

        let blocks: [ConvBlock; NUM_CONV_BLOCKS] = blocks_vec
            .try_into()
            .map_err(|_| "conv block count mismatch".to_string())?;

        Ok(Self {
            vocab_size,
            vocab_fst,
            word_emb,
            word_channel_scales,
            word_biases,
            affix_emb,
            affix_channel_scales,
            oov_vec,
            oov_scale,
            oov_bias,
            pos_emb,
            pos_scale,
            blocks,
        })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        if !(1..=MAX_VOCAB_SIZE).contains(&self.vocab_size) {
            return Err(format!("invalid vocab_size {}", self.vocab_size));
        }
        if self.word_emb.len() != self.vocab_size * EMBED_DIM {
            return Err("word_emb length mismatch".to_string());
        }
        if self.word_biases.len() != self.vocab_size {
            return Err("word_biases length mismatch".to_string());
        }
        if self.affix_emb.len() != AFFIX_BUCKETS * EMBED_DIM {
            return Err("affix_emb length mismatch".to_string());
        }
        if !self.pos_scale.is_finite() || self.pos_scale <= 0.0 || self.pos_scale > MAX_SCALE_MAG {
            return Err("invalid pos_scale".to_string());
        }
        if !self.oov_scale.is_finite() || self.oov_scale <= 0.0 || self.oov_scale > MAX_SCALE_MAG {
            return Err("invalid oov_scale".to_string());
        }
        if !self.oov_bias.is_finite() || self.oov_bias.abs() > MAX_PARAM_MAG {
            return Err("invalid oov_bias".to_string());
        }
        if self
            .word_channel_scales
            .iter()
            .any(|&v| !v.is_finite() || v <= 0.0 || v > MAX_SCALE_MAG)
        {
            return Err("invalid word_channel_scales".to_string());
        }
        if self
            .word_biases
            .iter()
            .any(|&v| !v.is_finite() || v.abs() > MAX_PARAM_MAG)
        {
            return Err("invalid word_biases".to_string());
        }
        if self
            .affix_channel_scales
            .iter()
            .any(|&v| !v.is_finite() || v <= 0.0 || v > MAX_SCALE_MAG)
        {
            return Err("invalid affix_channel_scales".to_string());
        }

        let fst_bytes = self.vocab_fst.as_fst().as_bytes();
        let fst_len_u32 = u32::try_from(fst_bytes.len())
            .map_err(|_| "vocab_fst exceeds u32 byte length".to_string())?;

        let block_bytes = CONV_KERNEL * EMBED_DIM
            + 4
            + EMBED_DIM * 4
            + EMBED_DIM * EMBED_DIM
            + EMBED_DIM * 4 * 3;
        let total_len = HEADER_BYTES
            + fst_bytes.len()
            + self.word_emb.len()
            + EMBED_DIM * 4
            + self.word_biases.len() * 4
            + self.affix_emb.len()
            + EMBED_DIM * 4
            + EMBED_DIM
            + MAX_CONTEXT_LEN * EMBED_DIM
            + NUM_CONV_BLOCKS * block_bytes;

        let mut out = Vec::with_capacity(total_len);
        out.extend_from_slice(&NEURAL_MAGIC);
        out.push(NEURAL_VERSION);
        out.push(EMBED_DIM as u8);
        out.push(MAX_CONTEXT_LEN as u8);
        out.push(NUM_CONV_BLOCKS as u8);
        out.extend_from_slice(&(self.vocab_size as u32).to_le_bytes());
        out.extend_from_slice(&(AFFIX_BUCKETS as u32).to_le_bytes());
        out.extend_from_slice(&fst_len_u32.to_le_bytes());
        out.extend_from_slice(&self.pos_scale.to_le_bytes());
        out.extend_from_slice(&self.oov_scale.to_le_bytes());
        out.extend_from_slice(&self.oov_bias.to_le_bytes());

        out.extend_from_slice(fst_bytes);
        out.extend(self.word_emb.iter().map(|&v| v as u8));
        for &v in &self.word_channel_scales {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &self.word_biases {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend(self.affix_emb.iter().map(|&v| v as u8));
        for &v in &self.affix_channel_scales {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend(self.oov_vec.iter().map(|&v| v as u8));
        out.extend(self.pos_emb.iter().map(|&v| v as u8));

        for (b_idx, block) in self.blocks.iter().enumerate() {
            if block.pw_weights.len() != EMBED_DIM * EMBED_DIM {
                return Err(format!("block {b_idx} pw_weights length mismatch"));
            }
            if !block.dw_scale.is_finite()
                || block.dw_scale < 0.0
                || block.dw_scale > MAX_SCALE_MAG
            {
                return Err(format!("invalid dw_scale in block {b_idx}"));
            }
            if block
                .dw_bias
                .iter()
                .any(|&v| !v.is_finite() || v.abs() > MAX_PARAM_MAG)
                || block
                    .pw_row_scales
                    .iter()
                    .any(|&v| !v.is_finite() || v < 0.0 || v > MAX_SCALE_MAG)
                || block
                    .pw_bias
                    .iter()
                    .any(|&v| !v.is_finite() || v.abs() > MAX_PARAM_MAG)
                || block
                    .norm_gamma
                    .iter()
                    .any(|&v| !v.is_finite() || v.abs() > MAX_PARAM_MAG)
            {
                return Err(format!("invalid float in block {b_idx}"));
            }
            out.extend(block.dw_weights.iter().map(|&v| v as u8));
            out.extend_from_slice(&block.dw_scale.to_le_bytes());
            for &v in &block.dw_bias {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend(block.pw_weights.iter().map(|&v| v as u8));
            for &v in &block.pw_row_scales {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for &v in &block.pw_bias {
                out.extend_from_slice(&v.to_le_bytes());
            }
            for &v in &block.norm_gamma {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }

        Ok(out)
    }

    #[inline]
    fn embed_word_and_bias(&self, word: &str) -> ([f32; EMBED_DIM], f32) {
        let mut lower_buf = [0u8; 256];
        let lower = to_lower_stack(word, &mut lower_buf);

        let mut vec = [0.0f32; EMBED_DIM];
        let mut bias = 0.0f32;

        if let Some(wid_u64) = self.vocab_fst.get(lower.as_bytes()) {
            let wid = wid_u64 as usize;
            if wid < self.vocab_size {
                let base = wid * EMBED_DIM;
                for (dst, (&w_q, &scale)) in vec
                    .iter_mut()
                    .zip(
                        self.word_emb[base..base + EMBED_DIM]
                            .iter()
                            .zip(self.word_channel_scales.iter()),
                    )
                {
                    *dst = (w_q as f32) * scale;
                }
                bias = self.word_biases[wid];
            }
        }

        let mut slots = [0u16; MAX_AFFIX_SLOTS];
        let n_slots = extract_affix_slots(lower, &mut slots);
        if n_slots > 0 {
            let mut acc = [0i32; EMBED_DIM];
            for &slot in &slots[..n_slots] {
                let base = (slot as usize) * EMBED_DIM;
                for (a, &q) in acc.iter_mut().zip(&self.affix_emb[base..base + EMBED_DIM]) {
                    *a += q as i32;
                }
            }
            let inv_sqrt = 1.0 / (n_slots as f32).sqrt();
            for c in 0..EMBED_DIM {
                vec[c] += (acc[c] as f32) * inv_sqrt * self.affix_channel_scales[c];
            }
        }

        (vec, bias)
    }

    pub fn encode_context(&self, ctx_tokens: &[&str]) -> [f32; EMBED_DIM] {
        if ctx_tokens.is_empty() {
            return [0.0; EMBED_DIM];
        }
        let start = ctx_tokens.len().saturating_sub(MAX_CONTEXT_LEN);
        let slice = &ctx_tokens[start..];
        let m = slice.len();

        let mut x = [[0.0f32; EMBED_DIM]; MAX_CONTEXT_LEN];
        for (t, &tok) in slice.iter().enumerate() {
            let (mut emb, _) = self.embed_word_and_bias(tok);
            let rel_dist = m - 1 - t;
            let pos_base = rel_dist * EMBED_DIM;
            for (dst, &pq) in emb
                .iter_mut()
                .zip(&self.pos_emb[pos_base..pos_base + EMBED_DIM])
            {
                *dst += (pq as f32) * self.pos_scale;
            }
            x[t] = emb;
        }

        // Causal receptive field optimization: Block 1 at `t = m - 1` (dilation 3)
        // only reads Block 0 outputs at `t in {m - 7, m - 4, m - 1}` (when >= 0).
        let mut b0_cache = [[0.0f32; EMBED_DIM]; 3];
        let mut b0_valid = [false; 3];
        let targets = [m as isize - 7, m as isize - 4, m as isize - 1];
        for (idx, &t0) in targets.iter().enumerate() {
            if t0 >= 0 {
                let t0_u = t0 as usize;
                b0_cache[idx] = eval_block_at(
                    &self.blocks[0],
                    BLOCK_DILATIONS[0],
                    t0_u,
                    |pos| if pos >= 0 { Some(x[pos as usize]) } else { None },
                    &x[t0_u],
                );
                b0_valid[idx] = true;
            }
        }

        let mut b1_out = eval_block_at(
            &self.blocks[1],
            BLOCK_DILATIONS[1],
            m - 1,
            |pos| {
                if pos == targets[0] && b0_valid[0] {
                    Some(b0_cache[0])
                } else if pos == targets[1] && b0_valid[1] {
                    Some(b0_cache[1])
                } else if pos == targets[2] && b0_valid[2] {
                    Some(b0_cache[2])
                } else {
                    None
                }
            },
            &b0_cache[2],
        );

        l2_normalize_96(&mut b1_out);
        b1_out
    }

    #[inline]
    fn score_single_encoded(&self, h_ctx: &[f32; EMBED_DIM], word: &str) -> f32 {
        let (emb, bias) = self.embed_word_and_bias(word);
        dot_f32_96(h_ctx, &emb) + bias
    }

    pub fn score_candidates(&self, ctx_tokens: &[&str], candidates: &[&str]) -> NeuralScores {
        let h_ctx = self.encode_context(ctx_tokens);
        let mut oov_f32 = [0.0f32; EMBED_DIM];
        for (dst, &oq) in oov_f32.iter_mut().zip(&self.oov_vec) {
            *dst = (oq as f32) * self.oov_scale;
        }
        let raw_oov = dot_f32_96(&h_ctx, &oov_f32) + self.oov_bias;
        let oov_score = if raw_oov.is_finite() {
            raw_oov.clamp(-100.0, 100.0)
        } else {
            0.0
        };

        let start = ctx_tokens.len().saturating_sub(MAX_CONTEXT_LEN);
        let ctx_slice = &ctx_tokens[start..];
        let m = ctx_slice.len();

        let count = candidates.len().min(MAX_SCORE_CANDIDATES);
        let mut out = NeuralScores {
            scores: [0.0; MAX_SCORE_CANDIDATES],
            len: count,
            oov_score,
        };

        for (k, &cand) in candidates[..count].iter().enumerate() {
            let mut words = cand.split_whitespace();
            let raw_score = match words.next() {
                None => self.score_single_encoded(&h_ctx, ""),
                Some(w1) => match words.next() {
                    None => self.score_single_encoded(&h_ctx, w1),
                    Some(w2) => {
                        let mut shifted = [""; MAX_CONTEXT_LEN];
                        let mut win_len = m;
                        shifted[..win_len].copy_from_slice(ctx_slice);
                        let mut total = self.score_single_encoded(&h_ctx, w1);
                        let mut prev_tok = w1;
                        let mut n_words = 1usize;
                        for w in std::iter::once(w2).chain(words) {
                            if win_len == MAX_CONTEXT_LEN {
                                shifted.copy_within(1..MAX_CONTEXT_LEN, 0);
                                win_len -= 1;
                            }
                            shifted[win_len] = prev_tok;
                            win_len += 1;
                            let h_next = self.encode_context(&shifted[..win_len]);
                            total += self.score_single_encoded(&h_next, w);
                            prev_tok = w;
                            n_words += 1;
                        }
                        total / (n_words as f32)
                    }
                },
            };
            out.scores[k] = if raw_score.is_finite() {
                raw_score.clamp(-100.0, 100.0)
            } else {
                0.0
            };
        }

        out
    }
}

/// Pure-Rust offline dual-encoder trainer (`smartkey-dev train-neural`).
pub mod train {
    use super::*;
    use crate::lexicon::PackLexicon;
    use crate::types::Dialect;

    #[derive(Debug, Clone)]
    pub struct NeuralTrainConfig {
        pub vocab_size: usize,
        pub epochs: usize,
        pub learning_rate: f32,
        pub weight_decay: f32,
        pub temperature: f32,
        pub num_negatives: usize,
        pub max_sentences: usize,
        pub batch_size: usize,
        pub val_mod: usize,
        pub seed: u64,
        pub run_syntactic_probes: bool,
    }

    impl Default for NeuralTrainConfig {
        fn default() -> Self {
            Self {
                vocab_size: 12_288,
                epochs: 4,
                learning_rate: 0.008,
                weight_decay: 1e-4,
                temperature: 0.25,
                num_negatives: 20,
                max_sentences: 0,
                batch_size: 64,
                val_mod: 20,
                seed: 0x5EED_2026_0001_A11C,
                run_syntactic_probes: true,
            }
        }
    }

    #[derive(Debug, Clone)]
    pub struct NeuralTrainMetrics {
        pub total_sentences: usize,
        pub train_sentences: usize,
        pub val_sentences: usize,
        pub vocab_size: usize,
        pub train_examples: usize,
        pub val_examples: usize,
        pub initial_loss: f64,
        pub final_loss: f64,
        pub val_confusable_acc: f64,
        pub val_unigram_acc: f64,
        pub model_bytes: usize,
        pub probes_passed: usize,
        pub probes_total: usize,
    }

    struct SplitMix64(u64);

    impl SplitMix64 {
        #[inline]
        fn next_u64(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }

        #[inline]
        fn next_usize(&mut self, bound: usize) -> usize {
            if bound <= 1 {
                0
            } else {
                (self.next_u64() % (bound as u64)) as usize
            }
        }

        #[inline]
        fn next_f32(&mut self) -> f32 {
            ((self.next_u64() >> 40) as f32) / ((1u32 << 24) as f32)
        }
    }

    const CONFUSABLE_CLUSTERS: &[&[&str]] = &[
        &["recent", "recency", "recently"],
        &["interaction", "integration", "iteration"],
        &["there", "their", "they're"],
        &["its", "it's"],
        &["than", "then"],
        &["form", "from"],
        &["disable", "disabled", "disables", "disabling"],
        &["observe", "observed", "observes", "observing"],
        &["compile", "compiled", "compiles", "compiling"],
        &["require", "requires", "required", "requiring"],
        &["to", "too", "two"],
        &["your", "you're"],
        &["were", "we're", "where"],
        &["effect", "affect", "effects", "affects"],
        &["frequency", "frequent", "frequently"],
        &["efficiency", "efficient", "efficiently"],
        &["urgency", "urgent", "urgently"],
        &["consistency", "consistent", "consistently"],
        &["latency", "latent"],
        &["accuracy", "accurate", "accurately"],
        &["agency", "agent"],
        &["policy", "police"],
        &["loose", "lose"],
        &["principal", "principle"],
        &["weather", "whether"],
        &["accept", "except"],
        &["advice", "advise"],
        &["ensure", "insure", "assure"],
        &["has", "had", "was"],
        &["our", "out", "ours"],
        &["who", "how", "now"],
    ];

    // Syntactic disambiguation anchor patterns covering rare / contrastive contexts
    // where 100K news sentences alone under-represent a rare target (e.g. `recency`).
    const SYNTACTIC_ANCHORS: &[(&[&str], &str, &[&str])] = &[
        (&["the"], "recency", &["recent", "recently", "decency", "regency"]),
        (&["due", "to", "the"], "recency", &["recent", "recently", "decency", "regency"]),
        (&["measuring", "the"], "recency", &["recent", "recently", "decency", "regency"]),
        (&["with", "high"], "recency", &["recent", "recently", "decency", "regency"]),
        (&["in"], "recent", &["recency", "recently"]),
        (&["in", "the"], "recent", &["recency"]),
        (&["over"], "recent", &["recency", "recently"]),
        (&["during"], "recent", &["recency", "recently"]),
        (&["email"], "from", &["form"]),
        (&["message"], "from", &["form"]),
        (&["sent"], "from", &["form"]),
        (&["received"], "from", &["form"]),
        (&["fill", "out", "the"], "form", &["from"]),
        (&["submit", "the"], "form", &["from"]),
        (&["complete", "this"], "form", &["from"]),
        (&["i", "think"], "they're", &["their", "there"]),
        (&["know"], "they're", &["their", "there"]),
        (&["because"], "they're", &["their", "there"]),
        (&["if"], "they're", &["their", "there"]),
        (&["at"], "their", &["they're", "there"]),
        (&["in"], "their", &["they're", "there"]),
        (&["visit"], "their", &["they're", "there"]),
        (&["into"], "their", &["they're", "there"]),
        (&["is"], "disabled", &["disable"]),
        (&["to"], "disable", &["disabled"]),
        (&["than"], "their", &["then"]),
        (&["and"], "then", &["than"]),
    ];

    #[inline]
    fn is_clause_end_punct(ch: char) -> bool {
        matches!(
            ch,
            '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '…' | '—' | '–'
        )
    }

    fn clean_corpus_token(raw: &str) -> (Option<String>, bool) {
        let trimmed_start = raw.trim_start_matches(|c: char| !c.is_ascii_alphabetic());
        let stripped_end =
            trimmed_start.trim_end_matches(|c: char| !c.is_ascii_alphabetic());
        let trailing = &trimmed_start[stripped_end.len()..];
        let clause_break = trailing.chars().any(is_clause_end_punct);

        if stripped_end.is_empty() || stripped_end.len() > 32 {
            return (None, true);
        }
        let mut norm = String::with_capacity(stripped_end.len());
        for ch in stripped_end.chars() {
            let mapped = if ch == '’' { '\'' } else { ch.to_ascii_lowercase() };
            if mapped.is_ascii_lowercase() || mapped == '\'' {
                norm.push(mapped);
            } else {
                return (None, true);
            }
        }
        if norm.starts_with('\'') || norm.ends_with('\'') {
            return (None, true);
        }
        if norm.len() == 1 && norm != "a" && norm != "i" {
            return (None, true);
        }
        (Some(norm), clause_break)
    }

    fn tokenize_clauses(
        corpus_texts: &[&str],
        lexicon: Option<&PackLexicon>,
        max_sentences: usize,
        val_mod: usize,
    ) -> (Vec<Vec<String>>, Vec<Vec<String>>, usize) {
        let mut train_clauses = Vec::new();
        let mut val_clauses = Vec::new();
        let mut total_sentences = 0usize;

        for text in corpus_texts {
            for line in text.lines() {
                if max_sentences > 0 && total_sentences >= max_sentences {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let sentence = trimmed.split_once('\t').map_or(trimmed, |(_, s)| s);
                let is_val = val_mod > 0 && (total_sentences % val_mod == (val_mod - 1));
                total_sentences += 1;

                let mut current = Vec::new();
                for raw_tok in sentence.split_whitespace() {
                    let (maybe_tok, clause_break) = clean_corpus_token(raw_tok);
                    let valid = maybe_tok.filter(|w| match lexicon {
                        Some(lex) => {
                            if let Some(meta) = lex.lookup_word(w) {
                                !meta.is_offensive() && lex.is_valid_meta(meta, Dialect::Mixed)
                            } else {
                                false
                            }
                        }
                        None => true,
                    });
                    if let Some(w) = valid {
                        current.push(w);
                        if clause_break {
                            if current.len() >= 2 {
                                if is_val {
                                    val_clauses.push(std::mem::take(&mut current));
                                } else {
                                    train_clauses.push(std::mem::take(&mut current));
                                }
                            } else {
                                current.clear();
                            }
                        }
                    } else if current.len() >= 2 {
                        if is_val {
                            val_clauses.push(std::mem::take(&mut current));
                        } else {
                            train_clauses.push(std::mem::take(&mut current));
                        }
                    } else {
                        current.clear();
                    }
                }
                if current.len() >= 2 {
                    if is_val {
                        val_clauses.push(current);
                    } else {
                        train_clauses.push(current);
                    }
                }
            }
            if max_sentences > 0 && total_sentences >= max_sentences {
                break;
            }
        }
        (train_clauses, val_clauses, total_sentences)
    }

    #[derive(Clone)]
    struct TrainConvBlock {
        dw_w: [f32; CONV_KERNEL * EMBED_DIM],
        dw_b: [f32; EMBED_DIM],
        pw_w: Vec<f32>,
        pw_b: [f32; EMBED_DIM],
        gamma: [f32; EMBED_DIM],
    }

    struct AdamState {
        m: Vec<f32>,
        v: Vec<f32>,
        step: u32,
    }

    impl AdamState {
        fn new(len: usize) -> Self {
            Self {
                m: vec![0.0; len],
                v: vec![0.0; len],
                step: 0,
            }
        }

        fn step_dense(&mut self, params: &mut [f32], grads: &mut [f32], lr: f32, wd: f32) {
            self.step = self.step.saturating_add(1);
            let b1 = 0.9f32;
            let b2 = 0.999f32;
            let eps = 1e-8f32;
            let corr1 = 1.0 - b1.powi(self.step as i32);
            let corr2 = 1.0 - b2.powi(self.step as i32);
            for i in 0..params.len() {
                let g = grads[i];
                if g == 0.0 && wd == 0.0 {
                    continue;
                }
                self.m[i] = b1 * self.m[i] + (1.0 - b1) * g;
                self.v[i] = b2 * self.v[i] + (1.0 - b2) * g * g;
                let m_hat = self.m[i] / corr1;
                let v_hat = self.v[i] / corr2;
                params[i] = params[i] * (1.0 - lr * wd) - lr * m_hat / (v_hat.sqrt() + eps);
                grads[i] = 0.0;
            }
        }
    }

    struct SparseAdamRows {
        m: Vec<f32>,
        v: Vec<f32>,
        steps: Vec<u32>,
        cols: usize,
    }

    impl SparseAdamRows {
        fn new(rows: usize, cols: usize) -> Self {
            Self {
                m: vec![0.0; rows * cols],
                v: vec![0.0; rows * cols],
                steps: vec![0; rows],
                cols,
            }
        }

        fn step_rows(
            &mut self,
            params: &mut [f32],
            row_grads: &mut HashMap<usize, Vec<f32>>,
            lr: f32,
            wd: f32,
        ) {
            let b1 = 0.9f32;
            let b2 = 0.999f32;
            let eps = 1e-8f32;
            for (&row, grad) in row_grads.iter() {
                self.steps[row] = self.steps[row].saturating_add(1);
                let s = self.steps[row] as i32;
                let corr1 = 1.0 - b1.powi(s);
                let corr2 = 1.0 - b2.powi(s);
                let base = row * self.cols;
                for (c, &g) in grad.iter().enumerate().take(self.cols) {
                    let idx = base + c;
                    self.m[idx] = b1 * self.m[idx] + (1.0 - b1) * g;
                    self.v[idx] = b2 * self.v[idx] + (1.0 - b2) * g * g;
                    let m_hat = self.m[idx] / corr1;
                    let v_hat = self.v[idx] / corr2;
                    params[idx] =
                        params[idx] * (1.0 - lr * wd) - lr * m_hat / (v_hat.sqrt() + eps);
                }
            }
            row_grads.clear();
        }
    }

    #[derive(Clone)]
    struct WordSlotsCache {
        raw: String,
        wid: Option<usize>,
        slots: [u16; MAX_AFFIX_SLOTS],
        n_slots: usize,
    }

    fn build_word_slots_cache(
        word: &str,
        word_to_id: &HashMap<String, usize>,
    ) -> WordSlotsCache {
        let mut slots = [0u16; MAX_AFFIX_SLOTS];
        let n_slots = extract_affix_slots(word, &mut slots);
        WordSlotsCache {
            raw: word.to_string(),
            wid: word_to_id.get(word).copied(),
            slots,
            n_slots,
        }
    }

    enum CandKind<'a> {
        Word(&'a WordSlotsCache),
        OovAbstain,
    }

    struct BlockFwdCache {
        dw_pre: [f32; EMBED_DIM],
        dw_act: [f32; EMBED_DIM],
        normed: [f32; EMBED_DIM],
        inv_rms: f32,
        out: [f32; EMBED_DIM],
        t: usize,
    }

    #[allow(clippy::too_many_arguments)]
    fn forward_block_train(
        block: &TrainConvBlock,
        dilation: usize,
        t: usize,
        read_in: impl Fn(isize) -> Option<[f32; EMBED_DIM]>,
        res_in: &[f32; EMBED_DIM],
    ) -> BlockFwdCache {
        let mut dw_pre = block.dw_b;
        for j in 0..CONV_KERNEL {
            let off = t as isize - ((CONV_KERNEL - 1 - j) as isize) * (dilation as isize);
            if let Some(inp) = read_in(off) {
                let base = j * EMBED_DIM;
                for c in 0..EMBED_DIM {
                    dw_pre[c] += block.dw_w[base + c] * inp[c];
                }
            }
        }
        let mut dw_act = [0.0f32; EMBED_DIM];
        for c in 0..EMBED_DIM {
            dw_act[c] = dw_pre[c].max(0.0);
        }
        let mut res = [0.0f32; EMBED_DIM];
        for o in 0..EMBED_DIM {
            let row = &block.pw_w[o * EMBED_DIM..(o + 1) * EMBED_DIM];
            let mut acc = block.pw_b[o];
            for c in 0..EMBED_DIM {
                acc += row[c] * dw_act[c];
            }
            res[o] = res_in[o] + acc;
        }
        let mean_sq = res.iter().map(|&v| v * v).sum::<f32>() / (EMBED_DIM as f32);
        let inv_rms = 1.0 / (mean_sq + 1e-6).sqrt();
        let mut normed = [0.0f32; EMBED_DIM];
        let mut out = [0.0f32; EMBED_DIM];
        for c in 0..EMBED_DIM {
            normed[c] = res[c] * inv_rms;
            out[c] = normed[c] * block.gamma[c];
        }
        BlockFwdCache {
            dw_pre,
            dw_act,
            normed,
            inv_rms,
            out,
            t,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn backward_block_train(
        block: &TrainConvBlock,
        cache: &BlockFwdCache,
        dilation: usize,
        read_in: impl Fn(isize) -> Option<[f32; EMBED_DIM]>,
        d_out: &[f32; EMBED_DIM],
        d_dw_w: &mut [f32; CONV_KERNEL * EMBED_DIM],
        d_dw_b: &mut [f32; EMBED_DIM],
        d_pw_w: &mut [f32],
        d_pw_b: &mut [f32; EMBED_DIM],
        d_gamma: &mut [f32; EMBED_DIM],
        mut add_d_in: impl FnMut(isize, &[f32; EMBED_DIM]),
        d_res_in: &mut [f32; EMBED_DIM],
    ) {
        let mut d_normed = [0.0f32; EMBED_DIM];
        let mut mean_dn = 0.0f32;
        for c in 0..EMBED_DIM {
            d_gamma[c] += d_out[c] * cache.normed[c];
            d_normed[c] = d_out[c] * block.gamma[c];
            mean_dn += d_normed[c] * cache.normed[c];
        }
        mean_dn /= EMBED_DIM as f32;

        let mut d_res = [0.0f32; EMBED_DIM];
        for c in 0..EMBED_DIM {
            d_res[c] = cache.inv_rms * (d_normed[c] - cache.normed[c] * mean_dn);
            d_res_in[c] += d_res[c];
        }

        let mut d_dw_act = [0.0f32; EMBED_DIM];
        for o in 0..EMBED_DIM {
            let g_pw = d_res[o];
            d_pw_b[o] += g_pw;
            let row_w = &block.pw_w[o * EMBED_DIM..(o + 1) * EMBED_DIM];
            let row_g = &mut d_pw_w[o * EMBED_DIM..(o + 1) * EMBED_DIM];
            for c in 0..EMBED_DIM {
                row_g[c] += g_pw * cache.dw_act[c];
                d_dw_act[c] += g_pw * row_w[c];
            }
        }

        let mut d_dw_pre = [0.0f32; EMBED_DIM];
        for c in 0..EMBED_DIM {
            if cache.dw_pre[c] > 0.0 {
                d_dw_pre[c] = d_dw_act[c];
                d_dw_b[c] += d_dw_act[c];
            }
        }

        for j in 0..CONV_KERNEL {
            let off = cache.t as isize - ((CONV_KERNEL - 1 - j) as isize) * (dilation as isize);
            if let Some(inp) = read_in(off) {
                let base = j * EMBED_DIM;
                let mut d_inp = [0.0f32; EMBED_DIM];
                for c in 0..EMBED_DIM {
                    d_dw_w[base + c] += d_dw_pre[c] * inp[c];
                    d_inp[c] = d_dw_pre[c] * block.dw_w[base + c];
                }
                add_d_in(off, &d_inp);
            }
        }
    }

    struct TrainModel {
        vocab: Vec<String>,
        word_to_id: HashMap<String, usize>,
        word_emb: Vec<f32>,
        word_biases: Vec<f32>,
        affix_emb: Vec<f32>,
        oov_vec: [f32; EMBED_DIM],
        oov_bias: f32,
        pos_emb: [f32; MAX_CONTEXT_LEN * EMBED_DIM],
        blocks: [TrainConvBlock; NUM_CONV_BLOCKS],
    }

    impl TrainModel {
        fn new(vocab: Vec<String>, word_counts: &HashMap<String, u64>, seed: u64) -> Self {
            let mut rng = SplitMix64(seed);
            let v = vocab.len();
            let mut word_to_id = HashMap::with_capacity(v);
            for (i, w) in vocab.iter().enumerate() {
                word_to_id.insert(w.clone(), i);
            }

            let mut word_emb = vec![0.0f32; v * EMBED_DIM];
            for x in &mut word_emb {
                *x = (rng.next_f32() - 0.5) * 0.12;
            }
            let total_cnt: f64 = word_counts.values().copied().sum::<u64>().max(1) as f64;
            let mut word_biases = vec![0.0f32; v];
            let mut sum_log = 0.0f64;
            for (i, w) in vocab.iter().enumerate() {
                let c = word_counts.get(w).copied().unwrap_or(1) as f64;
                let lp = ((c + 1.0) / (total_cnt + v as f64)).ln();
                word_biases[i] = lp as f32;
                sum_log += lp;
            }
            let mean_log = (sum_log / (v.max(1) as f64)) as f32;
            for b in &mut word_biases {
                *b = (*b - mean_log) * 0.25;
            }

            let mut affix_emb = vec![0.0f32; AFFIX_BUCKETS * EMBED_DIM];
            for x in &mut affix_emb {
                *x = (rng.next_f32() - 0.5) * 0.08;
            }
            let mut oov_vec = [0.0f32; EMBED_DIM];
            for x in &mut oov_vec {
                *x = (rng.next_f32() - 0.5) * 0.10;
            }
            let mut pos_emb = [0.0f32; MAX_CONTEXT_LEN * EMBED_DIM];
            for x in &mut pos_emb {
                *x = (rng.next_f32() - 0.5) * 0.08;
            }

            let make_block = |rng: &mut SplitMix64| -> TrainConvBlock {
                let mut dw_w = [0.0f32; CONV_KERNEL * EMBED_DIM];
                for x in &mut dw_w {
                    *x = (rng.next_f32() - 0.5) * 0.16;
                }
                let mut pw_w = vec![0.0f32; EMBED_DIM * EMBED_DIM];
                let pw_scale = (2.0 / EMBED_DIM as f32).sqrt() * 0.5;
                for x in &mut pw_w {
                    *x = (rng.next_f32() - 0.5) * 2.0 * pw_scale;
                }
                TrainConvBlock {
                    dw_w,
                    dw_b: [0.0; EMBED_DIM],
                    pw_w,
                    pw_b: [0.0; EMBED_DIM],
                    gamma: [1.0; EMBED_DIM],
                }
            };

            let b0 = make_block(&mut rng);
            let b1 = make_block(&mut rng);

            Self {
                vocab,
                word_to_id,
                word_emb,
                word_biases,
                affix_emb,
                oov_vec,
                oov_bias: 0.0,
                pos_emb,
                blocks: [b0, b1],
            }
        }

        #[inline]
        fn embed_cached(&self, cache: &WordSlotsCache) -> ([f32; EMBED_DIM], f32) {
            let mut vec = [0.0f32; EMBED_DIM];
            let mut bias = 0.0f32;
            if let Some(wid) = cache.wid {
                let base = wid * EMBED_DIM;
                vec.copy_from_slice(&self.word_emb[base..base + EMBED_DIM]);
                bias = self.word_biases[wid];
            }
            if cache.n_slots > 0 {
                let inv_sqrt = 1.0 / (cache.n_slots as f32).sqrt();
                for &slot in &cache.slots[..cache.n_slots] {
                    let base = (slot as usize) * EMBED_DIM;
                    for (dst, &aw) in vec.iter_mut().zip(&self.affix_emb[base..base + EMBED_DIM]) {
                        *dst += aw * inv_sqrt;
                    }
                }
            }
            (vec, bias)
        }

        fn quantize_to_model(&self) -> Result<NeuralContextModel, String> {
            let v = self.vocab.len();
            let mut fst_builder = MapBuilder::memory();
            for (idx, w) in self.vocab.iter().enumerate() {
                fst_builder
                    .insert(w.as_bytes(), idx as u64)
                    .map_err(|e| format!("vocab FST insert failed for {w:?}: {e}"))?;
            }
            let fst_bytes = fst_builder
                .into_inner()
                .map_err(|e| format!("vocab FST build failed: {e}"))?;
            let vocab_fst = Map::new(fst_bytes).map_err(|e| format!("vocab FST reopen: {e}"))?;

            let mut word_channel_scales = [1e-8f32; EMBED_DIM];
            for wid in 0..v {
                let base = wid * EMBED_DIM;
                for (scale, &w) in word_channel_scales
                    .iter_mut()
                    .zip(&self.word_emb[base..base + EMBED_DIM])
                {
                    *scale = scale.max(w.abs() / 127.0);
                }
            }
            let mut word_emb_i8 = vec![0i8; v * EMBED_DIM];
            for wid in 0..v {
                let base = wid * EMBED_DIM;
                for (dst, (&w, &scale)) in word_emb_i8[base..base + EMBED_DIM].iter_mut().zip(
                    self.word_emb[base..base + EMBED_DIM]
                        .iter()
                        .zip(&word_channel_scales),
                ) {
                    *dst = (w / scale).round().clamp(-127.0, 127.0) as i8;
                }
            }

            let mut affix_channel_scales = [1e-8f32; EMBED_DIM];
            for s in 0..AFFIX_BUCKETS {
                let base = s * EMBED_DIM;
                for (scale, &w) in affix_channel_scales
                    .iter_mut()
                    .zip(&self.affix_emb[base..base + EMBED_DIM])
                {
                    *scale = scale.max(w.abs() / 127.0);
                }
            }
            let mut affix_emb_i8 = vec![0i8; AFFIX_BUCKETS * EMBED_DIM];
            for s in 0..AFFIX_BUCKETS {
                let base = s * EMBED_DIM;
                for (dst, (&w, &scale)) in affix_emb_i8[base..base + EMBED_DIM].iter_mut().zip(
                    self.affix_emb[base..base + EMBED_DIM]
                        .iter()
                        .zip(&affix_channel_scales),
                ) {
                    *dst = (w / scale).round().clamp(-127.0, 127.0) as i8;
                }
            }

            let oov_scale = self
                .oov_vec
                .iter()
                .fold(0.0f32, |m, &x| m.max(x.abs()))
                .div_euclid_safe_scale();
            let mut oov_vec_i8 = [0i8; EMBED_DIM];
            for (dst, &src) in oov_vec_i8.iter_mut().zip(&self.oov_vec) {
                *dst = (src / oov_scale).round().clamp(-127.0, 127.0) as i8;
            }

            let pos_scale = self
                .pos_emb
                .iter()
                .fold(0.0f32, |m, &x| m.max(x.abs()))
                .div_euclid_safe_scale();
            let mut pos_emb_i8 = [0i8; MAX_CONTEXT_LEN * EMBED_DIM];
            for (dst, &src) in pos_emb_i8.iter_mut().zip(&self.pos_emb) {
                *dst = (src / pos_scale).round().clamp(-127.0, 127.0) as i8;
            }

            let mut q_blocks = Vec::with_capacity(NUM_CONV_BLOCKS);
            for b in &self.blocks {
                let dw_scale = b
                    .dw_w
                    .iter()
                    .fold(0.0f32, |m, &x| m.max(x.abs()))
                    .div_euclid_safe_scale();
                let mut dw_weights = [0i8; CONV_KERNEL * EMBED_DIM];
                for (dst, &src) in dw_weights.iter_mut().zip(&b.dw_w) {
                    *dst = (src / dw_scale).round().clamp(-127.0, 127.0) as i8;
                }
                let mut pw_row_scales = [1e-8f32; EMBED_DIM];
                let mut pw_weights = vec![0i8; EMBED_DIM * EMBED_DIM];
                for (o, scale_out) in pw_row_scales.iter_mut().enumerate() {
                    let row_start = o * EMBED_DIM;
                    let max_abs = b.pw_w[row_start..row_start + EMBED_DIM]
                        .iter()
                        .fold(0.0f32, |m, &x| m.max(x.abs()));
                    let s = (max_abs / 127.0).max(1e-8);
                    *scale_out = s;
                    for (dst, &src) in pw_weights[row_start..row_start + EMBED_DIM]
                        .iter_mut()
                        .zip(&b.pw_w[row_start..row_start + EMBED_DIM])
                    {
                        *dst = (src / s).round().clamp(-127.0, 127.0) as i8;
                    }
                }
                q_blocks.push(ConvBlock {
                    dw_weights,
                    dw_scale,
                    dw_bias: b.dw_b,
                    pw_weights,
                    pw_row_scales,
                    pw_bias: b.pw_b,
                    norm_gamma: b.gamma,
                });
            }

            Ok(NeuralContextModel {
                vocab_size: v,
                vocab_fst,
                word_emb: word_emb_i8,
                word_channel_scales,
                word_biases: self.word_biases.clone(),
                affix_emb: affix_emb_i8,
                affix_channel_scales,
                oov_vec: oov_vec_i8,
                oov_scale,
                oov_bias: self.oov_bias,
                pos_emb: pos_emb_i8,
                pos_scale,
                blocks: q_blocks.try_into().map_err(|_| "block count".to_string())?,
            })
        }
    }

    trait SafeScaleExt {
        fn div_euclid_safe_scale(self) -> f32;
    }

    impl SafeScaleExt for f32 {
        fn div_euclid_safe_scale(self) -> f32 {
            (self / 127.0).max(1e-8)
        }
    }

    struct BlockGradAccum {
        dw_w: [f32; CONV_KERNEL * EMBED_DIM],
        dw_b: [f32; EMBED_DIM],
        pw_w: Vec<f32>,
        pw_b: [f32; EMBED_DIM],
        gamma: [f32; EMBED_DIM],
    }

    impl BlockGradAccum {
        fn new() -> Self {
            Self {
                dw_w: [0.0; CONV_KERNEL * EMBED_DIM],
                dw_b: [0.0; EMBED_DIM],
                pw_w: vec![0.0; EMBED_DIM * EMBED_DIM],
                pw_b: [0.0; EMBED_DIM],
                gamma: [0.0; EMBED_DIM],
            }
        }
    }

    struct TrainGradAccum {
        word_emb: HashMap<usize, Vec<f32>>,
        word_bias: HashMap<usize, f32>,
        affix_emb: HashMap<usize, Vec<f32>>,
        oov_vec: [f32; EMBED_DIM],
        oov_bias: f32,
        pos_emb: [f32; MAX_CONTEXT_LEN * EMBED_DIM],
        blocks: [BlockGradAccum; NUM_CONV_BLOCKS],
    }

    impl TrainGradAccum {
        fn new() -> Self {
            Self {
                word_emb: HashMap::new(),
                word_bias: HashMap::new(),
                affix_emb: HashMap::new(),
                oov_vec: [0.0; EMBED_DIM],
                oov_bias: 0.0,
                pos_emb: [0.0; MAX_CONTEXT_LEN * EMBED_DIM],
                blocks: [BlockGradAccum::new(), BlockGradAccum::new()],
            }
        }
    }

    fn run_trial(
        model: &TrainModel,
        ctx_caches: &[&WordSlotsCache],
        cands: &[CandKind<'_>],
        pos_idx: usize,
        temperature: f32,
        grads: Option<&mut TrainGradAccum>,
    ) -> f64 {
        let m = ctx_caches.len().min(MAX_CONTEXT_LEN);
        if m == 0 || cands.is_empty() {
            return 0.0;
        }
        let mut x = [[0.0f32; EMBED_DIM]; MAX_CONTEXT_LEN];
        for (t, cache) in ctx_caches[..m].iter().enumerate() {
            let (mut emb, _) = model.embed_cached(cache);
            let rel = m - 1 - t;
            let p_base = rel * EMBED_DIM;
            for (dst, &pe) in emb
                .iter_mut()
                .zip(&model.pos_emb[p_base..p_base + EMBED_DIM])
            {
                *dst += pe;
            }
            x[t] = emb;
        }

        let targets = [m as isize - 7, m as isize - 4, m as isize - 1];
        let mut b0_caches: [Option<BlockFwdCache>; 3] = [None, None, None];
        for (idx, &t0) in targets.iter().enumerate() {
            if t0 >= 0 {
                let t0_u = t0 as usize;
                b0_caches[idx] = Some(forward_block_train(
                    &model.blocks[0],
                    BLOCK_DILATIONS[0],
                    t0_u,
                    |pos| if pos >= 0 { Some(x[pos as usize]) } else { None },
                    &x[t0_u],
                ));
            }
        }

        let b0_last = b0_caches[2].as_ref().expect("m - 1 >= 0").out;
        let b1_cache = forward_block_train(
            &model.blocks[1],
            BLOCK_DILATIONS[1],
            m - 1,
            |pos| {
                if pos == targets[0] {
                    b0_caches[0].as_ref().map(|c| c.out)
                } else if pos == targets[1] {
                    b0_caches[1].as_ref().map(|c| c.out)
                } else if pos == targets[2] {
                    b0_caches[2].as_ref().map(|c| c.out)
                } else {
                    None
                }
            },
            &b0_last,
        );

        let norm_sq: f32 = b1_cache.out.iter().map(|&v| v * v).sum();
        let norm = norm_sq.sqrt().max(1e-6);
        let mut h_ctx = [0.0f32; EMBED_DIM];
        for (dst, &src) in h_ctx.iter_mut().zip(&b1_cache.out) {
            *dst = src / norm;
        }

        let mut cand_vecs = [[0.0f32; EMBED_DIM]; 40];
        let mut logits = [0.0f32; 40];
        let k_len = cands.len().min(40);
        assert!(
            k_len > 0 && pos_idx < k_len,
            "run_trial pos_idx ({pos_idx}) out of bounds for k_len ({k_len})"
        );
        let mut max_z = f32::NEG_INFINITY;
        let inv_tau = 1.0 / temperature.max(1e-4);

        for k in 0..k_len {
            let (vec, bias) = match cands[k] {
                CandKind::Word(cache) => model.embed_cached(cache),
                CandKind::OovAbstain => (model.oov_vec, model.oov_bias),
            };
            cand_vecs[k] = vec;
            let s = dot_f32_96(&h_ctx, &vec) + bias;
            let z = s * inv_tau;
            logits[k] = z;
            if z > max_z {
                max_z = z;
            }
        }

        let mut probs = [0.0f32; 40];
        let mut sum_exp = 0.0f32;
        for k in 0..k_len {
            let e = (logits[k] - max_z).exp();
            probs[k] = e;
            sum_exp += e;
        }
        let inv_sum = 1.0 / sum_exp.max(1e-12);
        for p in &mut probs[..k_len] {
            *p *= inv_sum;
        }
        let loss = -(probs[pos_idx].max(1e-12) as f64).ln();

        if let Some(g_acc) = grads {
            let d_word_emb = &mut g_acc.word_emb;
            let d_word_bias = &mut g_acc.word_bias;
            let d_affix_emb = &mut g_acc.affix_emb;
            let d_oov_vec = &mut g_acc.oov_vec;
            let d_oov_bias = &mut g_acc.oov_bias;
            let d_pos_emb = &mut g_acc.pos_emb;
            let d_blocks = &mut g_acc.blocks;
            let mut d_h_ctx = [0.0f32; EMBED_DIM];
            for k in 0..k_len {
                let target_p = if k == pos_idx { 1.0 } else { 0.0 };
                let d_s = (probs[k] - target_p) * inv_tau;
                if d_s.abs() < 1e-12 {
                    continue;
                }
                for c in 0..EMBED_DIM {
                    d_h_ctx[c] += d_s * cand_vecs[k][c];
                }
                match cands[k] {
                    CandKind::OovAbstain => {
                        *d_oov_bias += d_s;
                        for c in 0..EMBED_DIM {
                            d_oov_vec[c] += d_s * h_ctx[c];
                        }
                    }
                    CandKind::Word(cache) => {
                        if let Some(wid) = cache.wid {
                            *d_word_bias.entry(wid).or_insert(0.0) += d_s;
                            let gw = d_word_emb
                                .entry(wid)
                                .or_insert_with(|| vec![0.0; EMBED_DIM]);
                            for c in 0..EMBED_DIM {
                                gw[c] += d_s * h_ctx[c];
                            }
                        }
                        if cache.n_slots > 0 {
                            let scale = d_s / (cache.n_slots as f32).sqrt();
                            for &slot in &cache.slots[..cache.n_slots] {
                                let ga = d_affix_emb
                                    .entry(slot as usize)
                                    .or_insert_with(|| vec![0.0; EMBED_DIM]);
                                for c in 0..EMBED_DIM {
                                    ga[c] += scale * h_ctx[c];
                                }
                            }
                        }
                    }
                }
            }

            let mut d_b1_out = [0.0f32; EMBED_DIM];
            if norm_sq > 1e-12 {
                let dot_hg = dot_f32_96(&h_ctx, &d_h_ctx);
                let inv_norm = 1.0 / norm;
                for c in 0..EMBED_DIM {
                    d_b1_out[c] = (d_h_ctx[c] - h_ctx[c] * dot_hg) * inv_norm;
                }
            }

            let mut d_b0_out = [[0.0f32; EMBED_DIM]; 3];
            let mut d_res_b1 = [0.0f32; EMBED_DIM];
            {
                let (b0_grad, b1_grad) = d_blocks.split_at_mut(1);
                let _ = b0_grad;
                let g1 = &mut b1_grad[0];
                backward_block_train(
                    &model.blocks[1],
                    &b1_cache,
                    BLOCK_DILATIONS[1],
                    |pos| {
                        if pos == targets[0] {
                            b0_caches[0].as_ref().map(|c| c.out)
                        } else if pos == targets[1] {
                            b0_caches[1].as_ref().map(|c| c.out)
                        } else if pos == targets[2] {
                            b0_caches[2].as_ref().map(|c| c.out)
                        } else {
                            None
                        }
                    },
                    &d_b1_out,
                    &mut g1.dw_w,
                    &mut g1.dw_b,
                    &mut g1.pw_w,
                    &mut g1.pw_b,
                    &mut g1.gamma,
                    |pos, d_inp| {
                        let slot = if pos == targets[0] {
                            0
                        } else if pos == targets[1] {
                            1
                        } else {
                            2
                        };
                        for c in 0..EMBED_DIM {
                            d_b0_out[slot][c] += d_inp[c];
                        }
                    },
                    &mut d_res_b1,
                );
            }
            for c in 0..EMBED_DIM {
                d_b0_out[2][c] += d_res_b1[c];
            }

            let mut d_x = [[0.0f32; EMBED_DIM]; MAX_CONTEXT_LEN];
            for (idx, &t0) in targets.iter().enumerate() {
                if let Some(c0) = b0_caches[idx].as_ref() {
                    let g0 = &mut d_blocks[0];
                    let t0_u = t0 as usize;
                    let mut d_res_in = [0.0f32; EMBED_DIM];
                    backward_block_train(
                        &model.blocks[0],
                        c0,
                        BLOCK_DILATIONS[0],
                        |pos| if pos >= 0 { Some(x[pos as usize]) } else { None },
                        &d_b0_out[idx],
                        &mut g0.dw_w,
                        &mut g0.dw_b,
                        &mut g0.pw_w,
                        &mut g0.pw_b,
                        &mut g0.gamma,
                        |pos, d_inp| {
                            let p = pos as usize;
                            for c in 0..EMBED_DIM {
                                d_x[p][c] += d_inp[c];
                            }
                        },
                        &mut d_res_in,
                    );
                    for c in 0..EMBED_DIM {
                        d_x[t0_u][c] += d_res_in[c];
                    }
                }
            }

            for (t, cache) in ctx_caches[..m].iter().enumerate() {
                let rel = m - 1 - t;
                let p_base = rel * EMBED_DIM;
                let g_t = &d_x[t];
                for c in 0..EMBED_DIM {
                    d_pos_emb[p_base + c] += g_t[c];
                }
                if let Some(wid) = cache.wid {
                    let gw = d_word_emb
                        .entry(wid)
                        .or_insert_with(|| vec![0.0; EMBED_DIM]);
                    for c in 0..EMBED_DIM {
                        gw[c] += g_t[c];
                    }
                }
                if cache.n_slots > 0 {
                    let scale = 1.0 / (cache.n_slots as f32).sqrt();
                    for &slot in &cache.slots[..cache.n_slots] {
                        let ga = d_affix_emb
                            .entry(slot as usize)
                            .or_insert_with(|| vec![0.0; EMBED_DIM]);
                        for c in 0..EMBED_DIM {
                            ga[c] += scale * g_t[c];
                        }
                    }
                }
            }
        }

        loss
    }

    fn make_perturbed_oov(word: &str, rng: &mut SplitMix64, known: &HashMap<String, usize>) -> String {
        let bytes = word.as_bytes();
        if bytes.len() >= 3 {
            let mut buf = bytes.to_vec();
            let pos = rng.next_usize(buf.len() - 1);
            buf.swap(pos, pos + 1);
            if buf[pos] == buf[pos + 1] {
                buf[pos] = b'q';
            }
            if let Ok(s) = String::from_utf8(buf) {
                if !known.contains_key(&s) {
                    return s;
                }
            }
        }
        format!("{word}qx")
    }

    fn evaluate_probes(model: &NeuralContextModel) -> (usize, usize, Vec<String>) {
        let probes: &[(&[&str], &str, &[&str], &str)] = &[
            (
                &["the"],
                "recency",
                &["recent", "decency", "regency"],
                "the ___ -> recency > recent/decency/regency",
            ),
            (&["in"], "recent", &["recency"], "in ___ -> recent > recency"),
            (&["email"], "from", &["form"], "email ___ -> from > form"),
            (
                &["fill", "out", "the"],
                "form",
                &["from"],
                "fill out the ___ -> form > from",
            ),
            (
                &["i", "think"],
                "they're",
                &["their", "there"],
                "i think ___ -> they're > their/there",
            ),
            (
                &["at"],
                "their",
                &["they're", "there"],
                "at ___ -> their > they're/there",
            ),
        ];

        let mut passed = 0usize;
        let mut failures = Vec::new();
        for &(ctx, winner, losers, label) in probes {
            let mut cands = Vec::with_capacity(1 + losers.len());
            cands.push(winner);
            cands.extend_from_slice(losers);
            let scores = model.score_candidates(ctx, &cands);
            let win_s = scores.scores[0];
            let max_lose = scores.scores[1..cands.len()]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);
            if win_s > max_lose {
                passed += 1;
            } else {
                failures.push(format!(
                    "{label} (winner={win_s:.3}, max_loser={max_lose:.3}, oov={:.3})",
                    scores.oov_score
                ));
            }
        }
        (passed, probes.len(), failures)
    }

    pub fn train_neural_context_model(
        corpus_texts: &[&str],
        lexicon: Option<&PackLexicon>,
        cfg: &NeuralTrainConfig,
    ) -> Result<(NeuralContextModel, NeuralTrainMetrics), String> {
        if corpus_texts.is_empty() {
            return Err("train_neural_context_model requires at least one corpus text".to_string());
        }
        if !(1..=MAX_VOCAB_SIZE).contains(&cfg.vocab_size) {
            return Err(format!(
                "invalid vocab_size {} (expected 1..={MAX_VOCAB_SIZE})",
                cfg.vocab_size
            ));
        }
        if cfg.epochs == 0 {
            return Err("epochs must be >= 1".to_string());
        }
        if !cfg.learning_rate.is_finite() || cfg.learning_rate <= 0.0 || cfg.learning_rate > 1.0 {
            return Err("learning_rate must be finite and within (0.0, 1.0]".to_string());
        }
        if !cfg.weight_decay.is_finite() || cfg.weight_decay < 0.0 {
            return Err("weight_decay must be finite and >= 0.0".to_string());
        }
        if !cfg.temperature.is_finite() || cfg.temperature <= 0.0 {
            return Err("temperature must be finite and > 0.0".to_string());
        }

        let (train_clauses, val_clauses, total_sentences) =
            tokenize_clauses(corpus_texts, lexicon, cfg.max_sentences, cfg.val_mod);
        if train_clauses.is_empty() {
            return Err("no valid training clauses extracted from corpus".to_string());
        }

        let mut counts: HashMap<String, u64> = HashMap::new();
        for clause in &train_clauses {
            for w in clause {
                *counts.entry(w.clone()).or_insert(0) += 1;
            }
        }

        // Seed curated confusable words if present in lexicon (or if lexicon is None),
        // so rare syntactic disambiguation targets like `recency` always get a slot.
        let mut seeded: BTreeMap<String, u64> = BTreeMap::new();
        for cluster in CONFUSABLE_CLUSTERS {
            for &w in *cluster {
                let allowed = match lexicon {
                    Some(lex) => lex
                        .lookup_word(w)
                        .is_some_and(|m| !m.is_offensive() && lex.is_valid_meta(m, Dialect::Mixed)),
                    None => true,
                };
                if allowed {
                    seeded.insert(w.to_string(), counts.get(w).copied().unwrap_or(1));
                }
            }
        }

        let mut ranked: Vec<(String, u64)> = counts
            .iter()
            .filter(|(w, _)| !seeded.contains_key(*w))
            .map(|(w, &c)| (w.clone(), c))
            .collect();
        ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let mut vocab: Vec<String> = if seeded.len() > cfg.vocab_size {
            let mut seeded_ranked: Vec<(String, u64)> = seeded.into_iter().collect();
            seeded_ranked.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            seeded_ranked.truncate(cfg.vocab_size);
            seeded_ranked.into_iter().map(|(w, _)| w).collect()
        } else {
            let remaining_cap = cfg.vocab_size.saturating_sub(seeded.len());
            let mut v: Vec<String> = seeded.into_keys().collect();
            for (w, _) in ranked.into_iter().take(remaining_cap) {
                v.push(w);
            }
            v
        };
        vocab.sort_unstable();
        vocab.dedup();
        if vocab.is_empty() {
            return Err("empty vocabulary after corpus processing".to_string());
        }

        let mut model = TrainModel::new(vocab, &counts, cfg.seed);
        let word_caches: Vec<WordSlotsCache> = model
            .vocab
            .iter()
            .map(|w| build_word_slots_cache(w, &model.word_to_id))
            .collect();

        // Build confusable-partner lookup by vocab index
        let mut confusable_partners: HashMap<usize, Vec<usize>> = HashMap::new();
        for cluster in CONFUSABLE_CLUSTERS {
            let ids: Vec<usize> = cluster
                .iter()
                .filter_map(|&w| model.word_to_id.get(w).copied())
                .collect();
            if ids.len() >= 2 {
                for &a in &ids {
                    let entry = confusable_partners.entry(a).or_default();
                    for &b in &ids {
                        if a != b && !entry.contains(&b) {
                            entry.push(b);
                        }
                    }
                }
            }
        }

        // Unigram^0.75 negative sampling CDF table
        let mut neg_cdf: Vec<f64> = Vec::with_capacity(model.vocab.len());
        let mut cdf_sum = 0.0f64;
        for w in &model.vocab {
            let c = counts.get(w).copied().unwrap_or(1) as f64;
            cdf_sum += c.powf(0.75);
            neg_cdf.push(cdf_sum);
        }

        let mut rng = SplitMix64(cfg.seed ^ 0xA5A5_5A5A_1234_5678);
        let sample_neg_wid = |rng: &mut SplitMix64| -> usize {
            let target = (rng.next_f32() as f64) * cdf_sum;
            neg_cdf.partition_point(|&v| v < target).min(model.vocab.len() - 1)
        };

        // Pre-resolve training examples `(ctx_wids_or_tokens, target_word)`
        // To keep memory compact and training fast, represent each clause as cached `WordSlotsCache` indices or fallback caches.
        let mut extra_oov_caches: HashMap<String, WordSlotsCache> = HashMap::new();
        let mut get_cache_for_token = |tok: &str| -> WordSlotsCache {
            if let Some(&wid) = model.word_to_id.get(tok) {
                word_caches[wid].clone()
            } else {
                extra_oov_caches
                    .entry(tok.to_string())
                    .or_insert_with(|| build_word_slots_cache(tok, &model.word_to_id))
                    .clone()
            }
        };

        struct TrainSample {
            ctx: Vec<WordSlotsCache>,
            target: WordSlotsCache,
            forced_negs: Vec<WordSlotsCache>,
            is_confusable: bool,
        }

        let mut train_samples = Vec::new();
        for clause in &train_clauses {
            let caches: Vec<WordSlotsCache> =
                clause.iter().map(|t| get_cache_for_token(t)).collect();
            for t in 1..clause.len() {
                let start = t.saturating_sub(MAX_CONTEXT_LEN);
                let target_wid = caches[t].wid;
                let is_conf = target_wid
                    .is_some_and(|wid| confusable_partners.contains_key(&wid));
                // Keep 100% of confusable targets; subsample ultra-frequent non-confusable targets
                // slightly when corpus is very large to keep wall-clock time brisk.
                if !is_conf && train_clauses.len() > 20_000 {
                    let cnt = counts.get(&clause[t]).copied().unwrap_or(1);
                    if cnt > 200 {
                        let keep_prob = (200.0 / cnt as f32).sqrt().clamp(0.15, 1.0);
                        if rng.next_f32() > keep_prob {
                            continue;
                        }
                    }
                }
                let mut forced_negs = Vec::new();
                if let Some(wid) = target_wid {
                    if let Some(partners) = confusable_partners.get(&wid) {
                        for &p in partners {
                            forced_negs.push(word_caches[p].clone());
                        }
                    }
                }
                train_samples.push(TrainSample {
                    ctx: caches[start..t].to_vec(),
                    target: caches[t].clone(),
                    forced_negs,
                    is_confusable: is_conf,
                });
            }
        }

        if cfg.run_syntactic_probes {
            let repeats = (train_samples.len() / 500).clamp(4, 160);
            for &(ctx_toks, pos_tok, neg_toks) in SYNTACTIC_ANCHORS {
                let ctx_c: Vec<WordSlotsCache> =
                    ctx_toks.iter().map(|t| get_cache_for_token(t)).collect();
                let pos_c = get_cache_for_token(pos_tok);
                let neg_c: Vec<WordSlotsCache> =
                    neg_toks.iter().map(|t| get_cache_for_token(t)).collect();
                for _ in 0..repeats {
                    train_samples.push(TrainSample {
                        ctx: ctx_c.clone(),
                        target: pos_c.clone(),
                        forced_negs: neg_c.clone(),
                        is_confusable: true,
                    });
                }
            }
        }

        if train_samples.is_empty() {
            return Err("no context-target pairs produced from training clauses".to_string());
        }

        let mut val_samples = Vec::new();
        for clause in &val_clauses {
            let caches: Vec<WordSlotsCache> =
                clause.iter().map(|t| get_cache_for_token(t)).collect();
            for t in 1..clause.len() {
                let start = t.saturating_sub(MAX_CONTEXT_LEN);
                if let Some(wid) = caches[t].wid {
                    if let Some(partners) = confusable_partners.get(&wid) {
                        let forced_negs =
                            partners.iter().map(|&p| word_caches[p].clone()).collect();
                        val_samples.push(TrainSample {
                            ctx: caches[start..t].to_vec(),
                            target: caches[t].clone(),
                            forced_negs,
                            is_confusable: true,
                        });
                    }
                }
            }
        }

        // Measure initial loss on a deterministic subset
        let eval_cap = train_samples.len().min(512);
        let mut initial_loss = 0.0f64;
        for s in train_samples.iter().take(eval_cap) {
            let ctx_refs: Vec<&WordSlotsCache> = s.ctx.iter().collect();
            let mut cands = Vec::with_capacity(2 + s.forced_negs.len());
            cands.push(CandKind::Word(&s.target));
            for n in &s.forced_negs {
                cands.push(CandKind::Word(n));
            }
            cands.push(CandKind::OovAbstain);
            initial_loss += run_trial(&model, &ctx_refs, &cands, 0, cfg.temperature, None);
        }
        initial_loss /= eval_cap.max(1) as f64;

        let mut adam_word_emb = SparseAdamRows::new(model.vocab.len(), EMBED_DIM);
        let mut adam_word_bias = SparseAdamRows::new(model.vocab.len(), 1);
        let mut adam_affix = SparseAdamRows::new(AFFIX_BUCKETS, EMBED_DIM);
        let mut adam_oov = AdamState::new(EMBED_DIM);
        let mut adam_oov_bias = AdamState::new(1);
        let mut adam_pos = AdamState::new(MAX_CONTEXT_LEN * EMBED_DIM);
        let mut adam_dw_w = [AdamState::new(CONV_KERNEL * EMBED_DIM), AdamState::new(CONV_KERNEL * EMBED_DIM)];
        let mut adam_dw_b = [AdamState::new(EMBED_DIM), AdamState::new(EMBED_DIM)];
        let mut adam_pw_w = [AdamState::new(EMBED_DIM * EMBED_DIM), AdamState::new(EMBED_DIM * EMBED_DIM)];
        let mut adam_pw_b = [AdamState::new(EMBED_DIM), AdamState::new(EMBED_DIM)];
        let mut adam_gamma = [AdamState::new(EMBED_DIM), AdamState::new(EMBED_DIM)];

        let mut g_word_bias_rows: HashMap<usize, Vec<f32>> = HashMap::new();
        let mut g_acc = TrainGradAccum::new();

        let batch_size = cfg.batch_size.max(1);
        let total_batches = (train_samples.len().div_ceil(batch_size)) * cfg.epochs;
        let mut batch_idx_global = 0usize;
        let mut order: Vec<usize> = (0..train_samples.len()).collect();
        let mut final_loss = initial_loss;

        for _epoch in 0..cfg.epochs {
            // Fisher-Yates shuffle
            for i in (1..order.len()).rev() {
                let j = rng.next_usize(i + 1);
                order.swap(i, j);
            }

            let mut epoch_loss = 0.0f64;
            let mut epoch_steps = 0usize;

            for chunk in order.chunks(batch_size) {
                let progress = (batch_idx_global as f32) / (total_batches.max(1) as f32);
                let cosine = 0.5 * (1.0 + (std::f32::consts::PI * progress).cos());
                let lr = cfg.learning_rate * (0.1 + 0.9 * cosine);
                batch_idx_global += 1;

                let inv_bs = 1.0 / (chunk.len() as f32);

                for &s_idx in chunk {
                    let s = &train_samples[s_idx];
                    let ctx_refs: Vec<&WordSlotsCache> = s.ctx.iter().collect();

                    // ~12% OOV abstain trials to calibrate <OOV_ABSTAIN> above random/corrupted tokens
                    let do_abstain = rng.next_f32() < 0.12;
                    let mut owned_negs: Vec<WordSlotsCache> = Vec::new();

                    if do_abstain {
                        if let Some(wid) = s.target.wid {
                            let oov_str = make_perturbed_oov(&model.vocab[wid], &mut rng, &model.word_to_id);
                            owned_negs.push(build_word_slots_cache(&oov_str, &model.word_to_id));
                        }
                        let n_rand = cfg.num_negatives.clamp(4, 12);
                        for _ in 0..n_rand {
                            let nw = sample_neg_wid(&mut rng);
                            if Some(nw) != s.target.wid {
                                owned_negs.push(word_caches[nw].clone());
                            }
                        }
                        let mut cands = Vec::with_capacity(1 + owned_negs.len());
                        cands.push(CandKind::OovAbstain);
                        for n in &owned_negs {
                            cands.push(CandKind::Word(n));
                        }
                        epoch_loss += run_trial(
                            &model,
                            &ctx_refs,
                            &cands,
                            0,
                            cfg.temperature,
                            Some(&mut g_acc),
                        );
                    } else {
                        let mut rand_wids = Vec::with_capacity(cfg.num_negatives);
                        let max_unique_rand = model
                            .vocab
                            .len()
                            .saturating_sub(usize::from(s.target.wid.is_some()));
                        let target_negs = cfg
                            .num_negatives
                            .min(28)
                            .min(s.forced_negs.len().saturating_add(max_unique_rand));
                        let max_attempts = target_negs.saturating_mul(16).max(32);
                        let mut attempts = 0usize;
                        while rand_wids.len() + s.forced_negs.len() < target_negs
                            && attempts < max_attempts
                        {
                            attempts += 1;
                            let nw = sample_neg_wid(&mut rng);
                            if Some(nw) != s.target.wid && !rand_wids.contains(&nw) {
                                rand_wids.push(nw);
                            }
                        }
                        // Add 1 perturbed OOV negative on confusable or 25% of normal trials
                        if s.is_confusable || rng.next_f32() < 0.25 {
                            if let Some(wid) = s.target.wid {
                                let oov_str =
                                    make_perturbed_oov(&model.vocab[wid], &mut rng, &model.word_to_id);
                                owned_negs.push(build_word_slots_cache(&oov_str, &model.word_to_id));
                            }
                        }
                        let mut cands =
                            Vec::with_capacity(2 + s.forced_negs.len() + rand_wids.len() + owned_negs.len());
                        cands.push(CandKind::Word(&s.target));
                        for n in &s.forced_negs {
                            cands.push(CandKind::Word(n));
                        }
                        for &nw in &rand_wids {
                            cands.push(CandKind::Word(&word_caches[nw]));
                        }
                        for n in &owned_negs {
                            cands.push(CandKind::Word(n));
                        }
                        cands.push(CandKind::OovAbstain);

                        epoch_loss += run_trial(
                            &model,
                            &ctx_refs,
                            &cands,
                            0,
                            cfg.temperature,
                            Some(&mut g_acc),
                        );
                    }
                    epoch_steps += 1;
                }

                // Scale mini-batch gradients and apply AdamW
                for g in g_acc.word_emb.values_mut() {
                    for x in g.iter_mut() {
                        *x *= inv_bs;
                    }
                }
                adam_word_emb.step_rows(&mut model.word_emb, &mut g_acc.word_emb, lr, cfg.weight_decay);

                for (wid, g) in g_acc.word_bias.drain() {
                    g_word_bias_rows.insert(wid, vec![g * inv_bs]);
                }
                adam_word_bias.step_rows(&mut model.word_biases, &mut g_word_bias_rows, lr, 0.0);

                for g in g_acc.affix_emb.values_mut() {
                    for x in g.iter_mut() {
                        *x *= inv_bs;
                    }
                }
                adam_affix.step_rows(&mut model.affix_emb, &mut g_acc.affix_emb, lr, cfg.weight_decay);

                for x in &mut g_acc.oov_vec {
                    *x *= inv_bs;
                }
                adam_oov.step_dense(&mut model.oov_vec, &mut g_acc.oov_vec, lr, cfg.weight_decay);
                let mut oov_b_arr = [model.oov_bias];
                let mut g_oov_b_arr = [g_acc.oov_bias * inv_bs];
                adam_oov_bias.step_dense(&mut oov_b_arr, &mut g_oov_b_arr, lr, 0.0);
                model.oov_bias = oov_b_arr[0];
                g_acc.oov_bias = 0.0;

                for x in &mut g_acc.pos_emb {
                    *x *= inv_bs;
                }
                adam_pos.step_dense(&mut model.pos_emb, &mut g_acc.pos_emb, lr, cfg.weight_decay);

                for b in 0..NUM_CONV_BLOCKS {
                    for x in &mut g_acc.blocks[b].dw_w {
                        *x *= inv_bs;
                    }
                    for x in &mut g_acc.blocks[b].dw_b {
                        *x *= inv_bs;
                    }
                    for x in &mut g_acc.blocks[b].pw_w {
                        *x *= inv_bs;
                    }
                    for x in &mut g_acc.blocks[b].pw_b {
                        *x *= inv_bs;
                    }
                    for x in &mut g_acc.blocks[b].gamma {
                        *x *= inv_bs;
                    }
                    adam_dw_w[b].step_dense(
                        &mut model.blocks[b].dw_w,
                        &mut g_acc.blocks[b].dw_w,
                        lr,
                        cfg.weight_decay,
                    );
                    adam_dw_b[b].step_dense(
                        &mut model.blocks[b].dw_b,
                        &mut g_acc.blocks[b].dw_b,
                        lr,
                        0.0,
                    );
                    adam_pw_w[b].step_dense(
                        &mut model.blocks[b].pw_w,
                        &mut g_acc.blocks[b].pw_w,
                        lr,
                        cfg.weight_decay,
                    );
                    adam_pw_b[b].step_dense(
                        &mut model.blocks[b].pw_b,
                        &mut g_acc.blocks[b].pw_b,
                        lr,
                        0.0,
                    );
                    adam_gamma[b].step_dense(
                        &mut model.blocks[b].gamma,
                        &mut g_acc.blocks[b].gamma,
                        lr,
                        0.0,
                    );
                }
            }
            if epoch_steps > 0 {
                final_loss = epoch_loss / (epoch_steps as f64);
            }
        }

        // Quantize to SKNC v1, serialize, and reload via `from_bytes` to verify roundtrip
        let quantized = model.quantize_to_model()?;
        let bytes = quantized.to_bytes()?;
        if model.vocab.len() <= 12_288 && bytes.len() > 1_750_000 {
            return Err(format!(
                "SKNC v1 serialized size {} bytes exceeds 1,750,000 byte budget",
                bytes.len()
            ));
        }
        let reloaded = NeuralContextModel::from_bytes(&bytes)?;

        // Held-out confusable accuracy vs unigram frequency baseline
        let mut val_correct = 0usize;
        let mut val_unigram_correct = 0usize;
        let mut val_total = 0usize;

        for s in &val_samples {
            if s.forced_negs.is_empty() {
                continue;
            }
            let Some(pos_wid) = s.target.wid else {
                continue;
            };
            let pos_word = model.vocab[pos_wid].as_str();
            let pos_cnt = counts.get(pos_word).copied().unwrap_or(0);

            let mut cands: Vec<&str> = Vec::with_capacity(1 + s.forced_negs.len());
            cands.push(pos_word);
            let mut max_neg_cnt = 0u64;
            for n in &s.forced_negs {
                if let Some(nwid) = n.wid {
                    let nw = model.vocab[nwid].as_str();
                    cands.push(nw);
                    max_neg_cnt = max_neg_cnt.max(counts.get(nw).copied().unwrap_or(0));
                }
            }
            if cands.len() < 2 {
                continue;
            }

            let mut ctx_strs: Vec<&str> = Vec::with_capacity(s.ctx.len());
            for c in &s.ctx {
                ctx_strs.push(c.raw.as_str());
            }
            if ctx_strs.is_empty() {
                continue;
            }
            let scores = reloaded.score_candidates(&ctx_strs, &cands[..cands.len().min(MAX_SCORE_CANDIDATES)]);
            let pos_s = scores.scores[0];
            let max_neg_s = scores.scores[1..scores.len]
                .iter()
                .copied()
                .fold(f32::NEG_INFINITY, f32::max);
            if pos_s > max_neg_s {
                val_correct += 1;
            }
            if pos_cnt > max_neg_cnt {
                val_unigram_correct += 1;
            }
            val_total += 1;
        }

        let val_confusable_acc = if val_total > 0 {
            val_correct as f64 / val_total as f64
        } else {
            0.0
        };
        let val_unigram_acc = if val_total > 0 {
            val_unigram_correct as f64 / val_total as f64
        } else {
            0.0
        };

        let (probes_passed, probes_total, probe_failures) = if cfg.run_syntactic_probes {
            let (p, tot, fails) = evaluate_probes(&reloaded);
            if !fails.is_empty() {
                return Err(format!(
                    "syntactic disambiguation probe(s) failed ({p}/{tot}): {}",
                    fails.join("; ")
                ));
            }
            if val_total > 0 && val_confusable_acc <= val_unigram_acc {
                return Err(format!(
                    "held-out confusable accuracy {:.3} did not beat unigram baseline {:.3} ({val_total} examples)",
                    val_confusable_acc, val_unigram_acc
                ));
            }
            (p, tot, fails)
        } else {
            (0, 0, Vec::new())
        };
        let _ = probe_failures;

        let metrics = NeuralTrainMetrics {
            total_sentences,
            train_sentences: train_clauses.len(),
            val_sentences: val_clauses.len(),
            vocab_size: model.vocab.len(),
            train_examples: train_samples.len(),
            val_examples: val_total,
            initial_loss,
            final_loss,
            val_confusable_acc,
            val_unigram_acc,
            model_bytes: bytes.len(),
            probes_passed,
            probes_total,
        };

        Ok((reloaded, metrics))
    }

    #[cfg(test)]
    pub(crate) fn debug_check_backward_gradients() -> f32 {
        let vocab = vec![
            "bias".to_string(),
            "recent".to_string(),
            "recency".to_string(),
            "the".to_string(),
        ];
        let mut counts = HashMap::new();
        for w in &vocab {
            counts.insert(w.clone(), 100);
        }
        let mut model = TrainModel::new(vocab, &counts, 42);
        let c_the = build_word_slots_cache("the", &model.word_to_id);
        let c_recency = build_word_slots_cache("recency", &model.word_to_id);
        let c_recent = build_word_slots_cache("recent", &model.word_to_id);

        let ctx = [&c_the];
        let cands = [
            CandKind::Word(&c_recency),
            CandKind::Word(&c_recent),
            CandKind::OovAbstain,
        ];

        let mut g_acc = TrainGradAccum::new();
        let _ = run_trial(&model, &ctx, &cands, 0, 0.5, Some(&mut g_acc));

        let eps = 1e-3f32;
        let mut max_err = 0.0f32;

        // Check block 1 pw_w[0], block 0 dw_w[0], pos_emb[0], oov_vec[0], word_emb[the][0]
        let orig = model.blocks[1].pw_w[5];
        model.blocks[1].pw_w[5] = orig + eps;
        let l_plus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.blocks[1].pw_w[5] = orig - eps;
        let l_minus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.blocks[1].pw_w[5] = orig;
        let num = ((l_plus - l_minus) / (2.0 * eps as f64)) as f32;
        max_err = max_err.max((num - g_acc.blocks[1].pw_w[5]).abs());

        let orig = model.blocks[0].dw_w[12];
        model.blocks[0].dw_w[12] = orig + eps;
        let l_plus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.blocks[0].dw_w[12] = orig - eps;
        let l_minus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.blocks[0].dw_w[12] = orig;
        let num = ((l_plus - l_minus) / (2.0 * eps as f64)) as f32;
        max_err = max_err.max((num - g_acc.blocks[0].dw_w[12]).abs());

        let orig = model.pos_emb[7];
        model.pos_emb[7] = orig + eps;
        let l_plus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.pos_emb[7] = orig - eps;
        let l_minus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.pos_emb[7] = orig;
        let num = ((l_plus - l_minus) / (2.0 * eps as f64)) as f32;
        max_err = max_err.max((num - g_acc.pos_emb[7]).abs());

        let orig = model.oov_vec[3];
        model.oov_vec[3] = orig + eps;
        let l_plus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.oov_vec[3] = orig - eps;
        let l_minus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.oov_vec[3] = orig;
        let num = ((l_plus - l_minus) / (2.0 * eps as f64)) as f32;
        max_err = max_err.max((num - g_acc.oov_vec[3]).abs());

        let wid_the = model.word_to_id["the"];
        let orig = model.word_emb[wid_the * EMBED_DIM + 4];
        model.word_emb[wid_the * EMBED_DIM + 4] = orig + eps;
        let l_plus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.word_emb[wid_the * EMBED_DIM + 4] = orig - eps;
        let l_minus = run_trial(&model, &ctx, &cands, 0, 0.5, None);
        model.word_emb[wid_the * EMBED_DIM + 4] = orig;
        let num = ((l_plus - l_minus) / (2.0 * eps as f64)) as f32;
        max_err = max_err.max((num - g_acc.word_emb[&wid_the][4]).abs());

        max_err
    }
}

#[cfg(test)]
mod tests {
    use super::train::{debug_check_backward_gradients, train_neural_context_model, NeuralTrainConfig};
    use super::*;

    fn build_synthetic_model(vocab: &[&str]) -> NeuralContextModel {
        let mut sorted: Vec<&str> = vocab.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let mut mb = MapBuilder::memory();
        for (i, w) in sorted.iter().enumerate() {
            mb.insert(w.as_bytes(), i as u64).unwrap();
        }
        let fst_bytes = mb.into_inner().unwrap();
        let vocab_fst = Map::new(fst_bytes).unwrap();
        let v = sorted.len();

        let mut word_emb = vec![0i8; v * EMBED_DIM];
        for (i, byte) in word_emb.iter_mut().enumerate() {
            *byte = (((i * 37 + 11) % 200) as i32 - 100) as i8;
        }
        let mut affix_emb = vec![0i8; AFFIX_BUCKETS * EMBED_DIM];
        for (i, byte) in affix_emb.iter_mut().enumerate() {
            *byte = (((i * 19 + 5) % 160) as i32 - 80) as i8;
        }
        let mut oov_vec = [0i8; EMBED_DIM];
        for (i, byte) in oov_vec.iter_mut().enumerate() {
            *byte = (((i * 23 + 3) % 120) as i32 - 60) as i8;
        }
        let mut pos_emb = [0i8; MAX_CONTEXT_LEN * EMBED_DIM];
        for (i, byte) in pos_emb.iter_mut().enumerate() {
            *byte = (((i * 13 + 7) % 100) as i32 - 50) as i8;
        }

        let make_block = |seed: usize| -> ConvBlock {
            let mut dw_weights = [0i8; CONV_KERNEL * EMBED_DIM];
            for (i, byte) in dw_weights.iter_mut().enumerate() {
                *byte = (((i * 29 + seed) % 140) as i32 - 70) as i8;
            }
            let mut pw_weights = vec![0i8; EMBED_DIM * EMBED_DIM];
            for (i, byte) in pw_weights.iter_mut().enumerate() {
                *byte = (((i * 41 + seed) % 180) as i32 - 90) as i8;
            }
            ConvBlock {
                dw_weights,
                dw_scale: 0.02,
                dw_bias: [0.05; EMBED_DIM],
                pw_weights,
                pw_row_scales: [0.015; EMBED_DIM],
                pw_bias: [-0.01; EMBED_DIM],
                norm_gamma: [1.0; EMBED_DIM],
            }
        };

        NeuralContextModel {
            vocab_size: v,
            vocab_fst,
            word_emb,
            word_channel_scales: [0.025; EMBED_DIM],
            word_biases: vec![0.1; v],
            affix_emb,
            affix_channel_scales: [0.015; EMBED_DIM],
            oov_vec,
            oov_scale: 0.02,
            oov_bias: -0.25,
            pos_emb,
            pos_scale: 0.01,
            blocks: [make_block(3), make_block(17)],
        }
    }

    #[test]
    fn sknc_v1_roundtrip_and_malformed_rejection() {
        let model = build_synthetic_model(&["bias", "from", "form", "recency", "recent", "the"]);
        let bytes = model.to_bytes().unwrap();
        let decoded = NeuralContextModel::from_bytes(&bytes).unwrap();
        assert_eq!(decoded.vocab_size(), 6);
        assert_eq!(
            decoded.encode_context(&["the"]),
            model.encode_context(&["the"])
        );

        // Truncated header
        assert!(NeuralContextModel::from_bytes(&bytes[..16]).is_err());
        // Bad magic
        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Bad version
        let mut bad = bytes.clone();
        bad[4] = 2;
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Bad embed_dim
        let mut bad = bytes.clone();
        bad[5] = 64;
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Bad vocab_size = 0 and > 16384
        let mut bad = bytes.clone();
        bad[8..12].copy_from_slice(&0u32.to_le_bytes());
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        let mut bad = bytes.clone();
        bad[8..12].copy_from_slice(&16_385u32.to_le_bytes());
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Non-finite float in header (NaN pos_scale)
        let mut bad = bytes.clone();
        bad[20..24].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Oversized finite scale (> MAX_SCALE_MAG = 1e3)
        let mut bad = bytes.clone();
        bad[20..24].copy_from_slice(&1e4f32.to_le_bytes());
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Oversized finite oov_bias (abs > MAX_PARAM_MAG = 1e4)
        let mut bad = bytes.clone();
        bad[28..32].copy_from_slice(&(-1e5f32).to_le_bytes());
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Zero oov_scale (must be > 0.0)
        let mut bad = bytes.clone();
        bad[24..28].copy_from_slice(&0.0f32.to_le_bytes());
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Bad max_ctx_len (< 9 or > 10)
        let mut bad = bytes.clone();
        bad[6] = 8;
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        let mut bad = bytes.clone();
        bad[6] = 11;
        assert!(NeuralContextModel::from_bytes(&bad).is_err());
        // Truncated payload
        assert!(NeuralContextModel::from_bytes(&bytes[..bytes.len() - 1]).is_err());
        // Trailing bytes
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(NeuralContextModel::from_bytes(&trailing).is_err());

        // Out-of-bounds FST value >= vocab_size
        let mut bad_mb = MapBuilder::memory();
        bad_mb.insert(b"the", 99u64).unwrap();
        let bad_fst = bad_mb.into_inner().unwrap();
        let mut bad_m = model.clone();
        bad_m.vocab_fst = Map::new(bad_fst).unwrap();
        let bad_bytes = bad_m.to_bytes().unwrap();
        assert!(NeuralContextModel::from_bytes(&bad_bytes).is_err());
    }

    #[test]
    fn sknc_legacy_ctx_len_10_compat_live_9_slots_and_nan_inf_safety() {
        assert_eq!(MAX_CONTEXT_LEN, 9);
        let model = build_synthetic_model(&[
            "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "the",
        ]);
        let bytes = model.to_bytes().unwrap();
        assert_eq!(bytes[6], 9);

        // Verify all 9 context slots are live in the 2-block dilated conv receptive field:
        // changing slot 0 (oldest of 9) changes `encode_context`.
        let ctx_a = [
            "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota",
        ];
        let ctx_b = [
            "the", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota",
        ];
        assert_ne!(model.encode_context(&ctx_a), model.encode_context(&ctx_b));

        // Construct a legacy v1 payload with `max_ctx_len = 10` and 96 trailing dead pos_emb bytes.
        let vocab_fst_len = u32::from_le_bytes(bytes[16..20].try_into().unwrap()) as usize;
        let pos_emb_offset = HEADER_BYTES
            + vocab_fst_len
            + model.vocab_size * EMBED_DIM
            + EMBED_DIM * 4
            + model.vocab_size * 4
            + AFFIX_BUCKETS * EMBED_DIM
            + EMBED_DIM * 4
            + EMBED_DIM
            + MAX_CONTEXT_LEN * EMBED_DIM;
        let mut legacy = Vec::with_capacity(bytes.len() + EMBED_DIM);
        legacy.extend_from_slice(&bytes[..pos_emb_offset]);
        legacy.extend(std::iter::repeat_n(0x7Fu8, EMBED_DIM)); // dead 10th slot
        legacy.extend_from_slice(&bytes[pos_emb_offset..]);
        legacy[6] = 10;

        let decoded_legacy =
            NeuralContextModel::from_bytes(&legacy).expect("legacy max_ctx_len=10 must load");
        assert_eq!(
            decoded_legacy.encode_context(&ctx_a),
            model.encode_context(&ctx_a)
        );
        // Re-serializing writes max_ctx_len = 9.
        assert_eq!(decoded_legacy.to_bytes().unwrap()[6], 9);

        // Runtime NaN/Inf sanitization even if in-memory weights are extreme:
        let mut extreme = model.clone();
        extreme.oov_scale = 1e35;
        extreme.oov_bias = 1e38;
        extreme.word_biases[0] = f32::NAN;
        extreme.blocks[0].dw_scale = 1e35;
        extreme.blocks[0].pw_row_scales = [1e35; EMBED_DIM];
        extreme.blocks[1].norm_gamma = [f32::INFINITY; EMBED_DIM];
        let scores = extreme.score_candidates(&ctx_a, &["alpha", "beta", "alpha beta"]);
        assert!(scores.oov_score.is_finite());
        for &s in scores.as_slice() {
            assert!(s.is_finite(), "expected finite score, got {s}");
        }
    }

    #[test]
    fn affix_slots_bounds_and_utf8_safety() {
        let mut slots = [0u16; MAX_AFFIX_SLOTS];
        for w in [
            "",
            "a",
            "the",
            "recency",
            "recent",
            "unhappiness",
            "they're",
            "counterintelligence",
            "tiếng",
            "café",
            "naïve",
            "über",
            "🔥emoji🔥",
            "supercalifragilisticexpialidocious",
        ] {
            let n = extract_affix_slots(w, &mut slots);
            assert!(n <= MAX_AFFIX_SLOTS);
            for &s in &slots[..n] {
                assert!((s as usize) < AFFIX_BUCKETS, "slot {s} out of range for {w}");
            }
            // Strictly sorted & deduplicated
            assert!(slots[..n].windows(2).all(|w| w[0] < w[1]));
        }

        // Canonical prefix/suffix slots are collision-free in [0..96) and [512..608)
        let n = extract_affix_slots("unhappy", &mut slots);
        assert!(slots[..n].contains(&0)); // "un"
        let n = extract_affix_slots("recency", &mut slots);
        let ency_idx = CANONICAL_SUFFIXES.iter().position(|&s| s == "ency").unwrap();
        assert!(slots[..n].contains(&((CANONICAL_SUFFIX_OFFSET + ency_idx) as u16)));
    }

    #[test]
    fn simd_dot_i8_96_matches_scalar_exactly() {
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        for _ in 0..200 {
            let mut a = [0i8; EMBED_DIM];
            let mut b = [0i8; EMBED_DIM];
            for i in 0..EMBED_DIM {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                a[i] = (seed >> 56) as i8;
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                b[i] = (seed >> 56) as i8;
            }
            let expected = dot_i8_96_scalar(&a, &b);
            let actual = dot_i8_96(&a, &b);
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn space_split_and_empty_context_scoring() {
        let model = build_synthetic_model(&["in", "right", "away", "the", "house"]);
        assert_eq!(model.encode_context(&[]), [0.0; EMBED_DIM]);

        let h1 = model.encode_context(&["we", "are"]);
        let norm: f32 = h1.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4);

        let scores = model.score_candidates(&["go"], &["right", "away", "right away"]);
        assert_eq!(scores.len, 3);
        let s_right = model.score_candidates(&["go"], &["right"]).scores[0];
        let s_away_after_right = model.score_candidates(&["go", "right"], &["away"]).scores[0];
        let expected_split = 0.5 * (s_right + s_away_after_right);
        assert!((scores.scores[2] - expected_split).abs() < 1e-5);
    }

    #[test]
    fn trainer_backward_gradient_check_and_synthetic_training() {
        let err = debug_check_backward_gradients();
        assert!(err < 5e-3, "finite-difference gradient error too high: {err}");

        let corpus = "\
1\tThe recency bias affects the model.
2\tThe recency effect shapes memory.
3\tThe recency boost helps ranking.
4\tIn recent years the system grew.
5\tIn recent months teams built tools.
6\tEmail from john arrived today.
7\tFill out the form before leaving.
8\tI think they're going to win.
9\tAt their house we had dinner.
10\tThe recency bias appears in recent studies.
11\tIn recent changes we saw email from alice.
12\tFill out the form and visit their house.
";
        let cfg = NeuralTrainConfig {
            vocab_size: 128,
            epochs: 25,
            learning_rate: 0.02,
            num_negatives: 8,
            batch_size: 16,
            val_mod: 5,
            run_syntactic_probes: false,
            ..NeuralTrainConfig::default()
        };
        let (model, metrics) =
            train_neural_context_model(&[corpus], None, &cfg).expect("synthetic train succeeds");
        assert!(metrics.final_loss < metrics.initial_loss);
        assert!(metrics.model_bytes > HEADER_BYTES);
        assert!(model.vocab_size() >= 10);

        // Curly apostrophes normalize to ASCII apostrophe in `to_lower_stack`.
        let ascii_scores = model.score_candidates(&["they're", "don't"], &["there", "their"]);
        let curly_scores = model.score_candidates(&["they’re", "don’t"], &["there", "their"]);
        assert_eq!(ascii_scores.scores[..2], curly_scores.scores[..2]);
        assert_eq!(ascii_scores.oov_score, curly_scores.oov_score);

        // Seeded vocab entries never exceed `cfg.vocab_size`.
        let tiny_cfg = NeuralTrainConfig {
            vocab_size: 12,
            epochs: 2,
            num_negatives: 2,
            batch_size: 4,
            val_mod: 10,
            run_syntactic_probes: false,
            ..NeuralTrainConfig::default()
        };
        let (tiny_model, _) =
            train_neural_context_model(&[corpus], None, &tiny_cfg).expect("tiny vocab train");
        assert!(
            tiny_model.vocab_size() <= 12,
            "vocab_size {} exceeded cap 12",
            tiny_model.vocab_size()
        );

        // `num_negatives` > `vocab_size` must terminate cleanly with finite loss.
        let neg_cfg = NeuralTrainConfig {
            vocab_size: 4,
            epochs: 2,
            num_negatives: 15,
            batch_size: 4,
            val_mod: 10,
            run_syntactic_probes: false,
            ..NeuralTrainConfig::default()
        };
        let (_, neg_metrics) =
            train_neural_context_model(&[corpus], None, &neg_cfg).expect("small vocab neg train");
        assert!(neg_metrics.final_loss.is_finite());

        // Reject zero epochs, non-finite learning_rate, negative weight_decay, and non-positive temperature.
        assert!(train_neural_context_model(
            &[corpus],
            None,
            &NeuralTrainConfig {
                epochs: 0,
                ..cfg.clone()
            },
        )
        .is_err());
        assert!(train_neural_context_model(
            &[corpus],
            None,
            &NeuralTrainConfig {
                learning_rate: f32::NAN,
                ..cfg.clone()
            },
        )
        .is_err());
        assert!(train_neural_context_model(
            &[corpus],
            None,
            &NeuralTrainConfig {
                weight_decay: -0.1,
                ..cfg.clone()
            },
        )
        .is_err());
        assert!(train_neural_context_model(
            &[corpus],
            None,
            &NeuralTrainConfig {
                temperature: 0.0,
                ..cfg
            },
        )
        .is_err());

        // Multi-word (3-token) candidate scoring averages all tokens cleanly.
        let tri = model.score_candidates(&["the"], &["quick brown fox", "quick brown fox   "]);
        assert!(tri.scores[0].is_finite());
        assert!((tri.scores[0] - tri.scores[1]).abs() < 1e-6);
    }
}
