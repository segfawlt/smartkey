//! Pure-Rust lazy `d = 96` word + deterministic-affix causal-conv dual-encoder (`SKNC` v1).
//!
//! Zero C/C++ `-sys` ML dependencies. Designed to run strictly in Step 5 for non-trivial
//! fuzzy candidates with `0.0 µs` overhead on Steps 0–4b fast paths and zero heap allocations
//! in runtime inference (`encode_context`, `score_candidates`).


use fst::{Map, Streamer};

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
pub const BLOCK_DILATIONS: [usize; NUM_CONV_BLOCKS] = [1, 3];
pub const MAX_AFFIX_SLOTS: usize = 128;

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
pub fn extract_affix_slots(lower_word: &str, slots: &mut [u16; MAX_AFFIX_SLOTS]) -> usize {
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
pub struct ConvBlock {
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
    pub vocab_size: usize,
    pub vocab_fst: Map<Vec<u8>>,
    pub word_emb: Vec<i8>,
    pub word_channel_scales: [f32; EMBED_DIM],
    pub word_biases: Vec<f32>,
    pub affix_emb: Vec<i8>,
    pub affix_channel_scales: [f32; EMBED_DIM],
    pub oov_vec: [i8; EMBED_DIM],
    pub oov_scale: f32,
    pub oov_bias: f32,
    pub pos_emb: [i8; MAX_CONTEXT_LEN * EMBED_DIM],
    pub pos_scale: f32,
    pub blocks: [ConvBlock; NUM_CONV_BLOCKS],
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
    #[cfg(not(target_arch = "aarch64"))]
    {
        dot_i8_96_scalar(a, b)
    }
}

#[inline]
pub fn dot_f32_96(a: &[f32; EMBED_DIM], b: &[f32; EMBED_DIM]) -> f32 {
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
            let raw_score = if let Some((w1, w2_raw)) = cand.split_once(' ') {
                let w2 = w2_raw.trim();
                let s1 = self.score_single_encoded(&h_ctx, w1);
                let mut shifted = [""; MAX_CONTEXT_LEN];
                let tail_len = m.min(MAX_CONTEXT_LEN - 1);
                let src_start = m - tail_len;
                shifted[..tail_len].copy_from_slice(&ctx_slice[src_start..m]);
                shifted[tail_len] = w1;
                let h_ctx2 = self.encode_context(&shifted[..tail_len + 1]);
                let s2 = self.score_single_encoded(&h_ctx2, w2);
                0.5 * (s1 + s2)
            } else {
                self.score_single_encoded(&h_ctx, cand)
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



#[cfg(test)]
mod tests {
    use super::*;

    fn build_synthetic_model(vocab: &[&str]) -> NeuralContextModel {
        let mut sorted: Vec<&str> = vocab.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        use fst::MapBuilder;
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
        use fst::MapBuilder;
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

}
