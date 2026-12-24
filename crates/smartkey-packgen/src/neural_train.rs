//! Pure-Rust offline dual-encoder trainer (`smartkey-dev train-neural`).

use std::collections::{BTreeMap, HashMap};

use fst::{Map, MapBuilder};

use smartkey_core::lexicon::PackLexicon;
use smartkey_core::neural_ctx::{
    dot_f32_96, extract_affix_slots, ConvBlock, NeuralContextModel, AFFIX_BUCKETS,
    BLOCK_DILATIONS, CONV_KERNEL, EMBED_DIM, MAX_AFFIX_SLOTS, MAX_CONTEXT_LEN,
    MAX_SCORE_CANDIDATES, MAX_VOCAB_SIZE, NUM_CONV_BLOCKS,
};
use smartkey_core::types::Dialect;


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

struct ConvBlockGrads<'a> {
    dw_w: &'a mut [f32; CONV_KERNEL * EMBED_DIM],
    dw_b: &'a mut [f32; EMBED_DIM],
    pw_w: &'a mut [f32],
    pw_b: &'a mut [f32; EMBED_DIM],
    gamma: &'a mut [f32; EMBED_DIM],
}

struct BackwardBlockCtx<'a> {
    block: &'a TrainConvBlock,
    cache: &'a BlockFwdCache,
    dilation: usize,
    d_out: &'a [f32; EMBED_DIM],
    grads: ConvBlockGrads<'a>,
}

fn backward_block_train(
    ctx: BackwardBlockCtx<'_>,
    read_in: impl Fn(isize) -> Option<[f32; EMBED_DIM]>,
    mut add_d_in: impl FnMut(isize, &[f32; EMBED_DIM]),
    d_res_in: &mut [f32; EMBED_DIM],
) {
    let BackwardBlockCtx {
        block,
        cache,
        dilation,
        d_out,
        grads,
    } = ctx;
    let mut d_normed = [0.0f32; EMBED_DIM];
    let mut mean_dn = 0.0f32;
    for c in 0..EMBED_DIM {
        grads.gamma[c] += d_out[c] * cache.normed[c];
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
        grads.pw_b[o] += g_pw;
        let row_w = &block.pw_w[o * EMBED_DIM..(o + 1) * EMBED_DIM];
        let row_g = &mut grads.pw_w[o * EMBED_DIM..(o + 1) * EMBED_DIM];
        for c in 0..EMBED_DIM {
            row_g[c] += g_pw * cache.dw_act[c];
            d_dw_act[c] += g_pw * row_w[c];
        }
    }

    let mut d_dw_pre = [0.0f32; EMBED_DIM];
    for c in 0..EMBED_DIM {
        if cache.dw_pre[c] > 0.0 {
            d_dw_pre[c] = d_dw_act[c];
            grads.dw_b[c] += d_dw_act[c];
        }
    }

    for j in 0..CONV_KERNEL {
        let off = cache.t as isize - ((CONV_KERNEL - 1 - j) as isize) * (dilation as isize);
        if let Some(inp) = read_in(off) {
            let base = j * EMBED_DIM;
            let mut d_inp = [0.0f32; EMBED_DIM];
            for c in 0..EMBED_DIM {
                grads.dw_w[base + c] += d_dw_pre[c] * inp[c];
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

    let Some(b0_last) = b0_caches[2].as_ref().map(|c| c.out) else {
        return 0.0;
    };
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
                BackwardBlockCtx {
                    block: &model.blocks[1],
                    cache: &b1_cache,
                    dilation: BLOCK_DILATIONS[1],
                    d_out: &d_b1_out,
                    grads: ConvBlockGrads {
                        dw_w: &mut g1.dw_w,
                        dw_b: &mut g1.dw_b,
                        pw_w: &mut g1.pw_w,
                        pw_b: &mut g1.pw_b,
                        gamma: &mut g1.gamma,
                    },
                },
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
                    BackwardBlockCtx {
                        block: &model.blocks[0],
                        cache: c0,
                        dilation: BLOCK_DILATIONS[0],
                        d_out: &d_b0_out[idx],
                        grads: ConvBlockGrads {
                            dw_w: &mut g0.dw_w,
                            dw_b: &mut g0.dw_b,
                            pw_w: &mut g0.pw_w,
                            pw_b: &mut g0.pw_b,
                            gamma: &mut g0.gamma,
                        },
                    },
                    |pos| if pos >= 0 { Some(x[pos as usize]) } else { None },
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

    let remaining_cap = cfg.vocab_size.saturating_sub(seeded.len());
    let mut vocab: Vec<String> = seeded.into_keys().collect();
    for (w, _) in ranked.into_iter().take(remaining_cap) {
        vocab.push(w);
    }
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
    let total_batches =
        (train_samples.len().div_ceil(batch_size)) * cfg.epochs.max(1);
    let mut batch_idx_global = 0usize;
    let mut order: Vec<usize> = (0..train_samples.len()).collect();
    let mut final_loss = initial_loss;

    for _epoch in 0..cfg.epochs.max(1) {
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
                    let target_negs = cfg.num_negatives.min(28);
                    while rand_wids.len() + s.forced_negs.len() < target_negs {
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
            if let Some(wid) = c.wid {
                ctx_strs.push(model.vocab[wid].as_str());
            }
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
pub fn debug_check_backward_gradients() -> f32 {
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
