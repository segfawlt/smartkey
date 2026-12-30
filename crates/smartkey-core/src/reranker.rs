//! Pure-Rust compact monotonic Gradient Boosted Decision Tree (GBDT) reranker.
//!
//! Zero external ML dependencies. Stores up to 32 depth-4 binary trees in a flat `~8 KB`
//! little-endian binary format (`SKGB` v1/v2) with hard monotonicity guarantees across
//! frequency, motor edit cost, context, heuristic gap, and damped neural context features.

use std::cmp::Ordering;

pub const RERANKER_MAGIC: [u8; 4] = *b"SKGB";
pub const RERANKER_VERSION_V1: u8 = 1;
pub const RERANKER_VERSION: u8 = 2;
pub const NUM_FEATURES_V1: usize = 22;
pub const NUM_FEATURES: usize = 25;
pub const MAX_TREES: usize = 32;
pub const MAX_DEPTH: usize = 4;
const MAX_BASE_SCORE_ABS: f32 = 100.0;
const MAX_LEARNING_RATE: f32 = 10.0;
const MAX_LEAF_ABS: f32 = 100.0;
const MAX_THRESHOLD_ABS: f32 = 1e4;

pub type FeatureVec = [f32; NUM_FEATURES];

/// Per-feature monotonicity direction for `SPEC.md` §5.3 / §5.6:
/// - `+1`: higher feature value may never decrease predicted logit
/// - `-1`: higher feature value may never increase predicted logit
/// - `0`: unconstrained
pub const FEATURE_MONOTONICITY: [i8; NUM_FEATURES] = [
    1,  // [0]  freq_norm
    -1, // [1]  raw_edit_cost
    -1, // [2]  damped_edit_cost
    0,  // [3]  length_damping
    0,  // [4]  char_len_norm
    0,  // [5]  len_diff
    -1, // [6]  abs_len_diff
    1,  // [7]  multiset_overlap
    1,  // [8]  same_first_char
    1,  // [9]  same_last_char
    -1, // [10] dl_dist
    1,  // [11] damped_bigram_score
    1,  // [12] damped_trigram_score
    0,  // [13] damped_context_margin
    1,  // [14] is_known_typo
    0,  // [15] is_chatter
    0,  // [16] is_smash_rescue
    0,  // [17] is_space_split
    0,  // [18] is_anagram
    0,  // [19] pool_size_inv
    -1, // [20] motor_excess_vs_min
    1,  // [21] heuristic_gap_vs_second
    1,  // [22] damped_neural_margin
    1,  // [23] damped_neural_prob
    1,  // [24] damped_neural_vs_oov
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlatNode {
    /// `0..NUM_FEATURES` for internal splits; `-1` for leaf nodes.
    pub feature_idx: i8,
    /// Split threshold (`x[f] <= threshold -> left, else right`) or leaf weight.
    pub threshold_or_leaf: f32,
    pub left_child: u16,
    pub right_child: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonotonicTree {
    pub nodes: Vec<FlatNode>,
}

impl MonotonicTree {
    #[inline]
    pub fn eval(&self, features: &FeatureVec) -> f32 {
        if self.nodes.is_empty() {
            return 0.0;
        }
        let mut idx = 0usize;
        // Depth is bounded (`<= MAX_DEPTH`), and `from_bytes` validates forward-only edges,
        // so capping steps at `self.nodes.len()` guarantees termination even on manually constructed trees.
        for _ in 0..self.nodes.len() {
            let node = self.nodes[idx];
            if node.feature_idx < 0 {
                return if node.threshold_or_leaf.is_finite() {
                    node.threshold_or_leaf
                } else {
                    0.0
                };
            }
            let f_idx = node.feature_idx as usize;
            let val = features.get(f_idx).copied().unwrap_or(0.0);
            if !val.is_finite() || !node.threshold_or_leaf.is_finite() {
                return 0.0;
            }
            let next = if val <= node.threshold_or_leaf {
                node.left_child as usize
            } else {
                node.right_child as usize
            };
            if next >= self.nodes.len() || next <= idx {
                return 0.0;
            }
            idx = next;
        }
        0.0
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonotonicGbdt {
    pub version: u8,
    pub max_depth: u8,
    pub num_features: u8,
    pub base_score: f32,
    pub learning_rate: f32,
    pub trees: Vec<MonotonicTree>,
}

impl MonotonicGbdt {
    pub fn neutral() -> Self {
        Self {
            version: RERANKER_VERSION,
            max_depth: MAX_DEPTH as u8,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: Vec::new(),
        }
    }

    #[inline]
    pub fn predict(&self, features: &FeatureVec) -> f32 {
        let mut sum = if self.base_score.is_finite() {
            self.base_score
        } else {
            0.0
        };
        let lr = if self.learning_rate.is_finite() {
            self.learning_rate
        } else {
            0.0
        };
        for tree in &self.trees {
            let t = tree.eval(features);
            if t.is_finite() {
                sum += lr * t;
            }
        }
        if sum.is_finite() {
            sum
        } else {
            0.0
        }
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, String> {
        if self.trees.len() > u8::MAX as usize {
            return Err("too many trees for binary header".to_string());
        }
        let total_nodes: usize = self.trees.iter().map(|t| t.nodes.len()).sum();
        let mut out = Vec::with_capacity(16 + self.trees.len() * 2 + total_nodes * 9);
        out.extend_from_slice(&RERANKER_MAGIC);
        out.push(self.version);
        out.push(self.trees.len() as u8);
        out.push(self.max_depth);
        out.push(self.num_features);
        out.extend_from_slice(&self.base_score.to_le_bytes());
        out.extend_from_slice(&self.learning_rate.to_le_bytes());
        for tree in &self.trees {
            if tree.nodes.len() > u16::MAX as usize {
                return Err("tree exceeds u16 node count".to_string());
            }
            out.extend_from_slice(&(tree.nodes.len() as u16).to_le_bytes());
            for node in &tree.nodes {
                out.push(node.feature_idx as u8);
                out.extend_from_slice(&node.threshold_or_leaf.to_le_bytes());
                out.extend_from_slice(&node.left_child.to_le_bytes());
                out.extend_from_slice(&node.right_child.to_le_bytes());
            }
        }
        Ok(out)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 16 {
            return Err("reranker buffer shorter than 16-byte header".to_string());
        }
        if bytes[0..4] != RERANKER_MAGIC {
            return Err("invalid reranker magic".to_string());
        }
        let version = bytes[4];
        let expected_features = match version {
            RERANKER_VERSION_V1 => NUM_FEATURES_V1,
            RERANKER_VERSION => NUM_FEATURES,
            _ => return Err(format!("unsupported reranker version {version}")),
        };
        let num_trees = bytes[5] as usize;
        if num_trees > MAX_TREES {
            return Err(format!(
                "reranker tree count {num_trees} exceeds MAX_TREES ({MAX_TREES})"
            ));
        }
        let max_depth = bytes[6];
        if max_depth as usize > MAX_DEPTH {
            return Err(format!(
                "reranker max_depth {max_depth} exceeds MAX_DEPTH ({MAX_DEPTH})"
            ));
        }
        let max_nodes_per_tree = (1usize << (max_depth as usize + 1)) - 1;
        let num_features = bytes[7];
        if num_features as usize != expected_features {
            return Err(format!(
                "reranker v{version} expects {expected_features} features, got {num_features}"
            ));
        }
        let base_score = f32::from_le_bytes(bytes[8..12].try_into().unwrap());
        let learning_rate = f32::from_le_bytes(bytes[12..16].try_into().unwrap());
        if !base_score.is_finite()
            || base_score.abs() > MAX_BASE_SCORE_ABS
            || !learning_rate.is_finite()
            || learning_rate < 0.0
            || learning_rate > MAX_LEARNING_RATE
        {
            return Err("invalid or out-of-bounds reranker header float".to_string());
        }

        let mut cursor = 16usize;
        let mut trees = Vec::with_capacity(num_trees);
        for t_idx in 0..num_trees {
            if cursor + 2 > bytes.len() {
                return Err(format!("truncated node count for tree {t_idx}"));
            }
            let node_count = u16::from_le_bytes(bytes[cursor..cursor + 2].try_into().unwrap()) as usize;
            cursor += 2;
            if node_count == 0 || node_count > max_nodes_per_tree {
                return Err(format!(
                    "invalid node_count {node_count} for max_depth {max_depth} in tree {t_idx}"
                ));
            }
            let needed = node_count
                .checked_mul(9)
                .ok_or_else(|| "node byte count overflow".to_string())?;
            if cursor + needed > bytes.len() {
                return Err(format!("truncated nodes for tree {t_idx}"));
            }
            let mut nodes = Vec::with_capacity(node_count);
            for n_idx in 0..node_count {
                let feature_idx = bytes[cursor] as i8;
                let threshold_or_leaf =
                    f32::from_le_bytes(bytes[cursor + 1..cursor + 5].try_into().unwrap());
                let left_child =
                    u16::from_le_bytes(bytes[cursor + 5..cursor + 7].try_into().unwrap());
                let right_child =
                    u16::from_le_bytes(bytes[cursor + 7..cursor + 9].try_into().unwrap());
                cursor += 9;

                if !threshold_or_leaf.is_finite() {
                    return Err("non-finite threshold/leaf in reranker".to_string());
                }
                if feature_idx < -1 || feature_idx >= num_features as i8 {
                    return Err(format!("invalid feature_idx {feature_idx} in tree {t_idx}"));
                }
                if feature_idx < 0 && threshold_or_leaf.abs() > MAX_LEAF_ABS {
                    return Err(format!(
                        "leaf magnitude {} exceeds bound {MAX_LEAF_ABS} in tree {t_idx}",
                        threshold_or_leaf
                    ));
                }
                if feature_idx >= 0 && threshold_or_leaf.abs() > MAX_THRESHOLD_ABS {
                    return Err(format!(
                        "threshold magnitude {} exceeds bound {MAX_THRESHOLD_ABS} in tree {t_idx}",
                        threshold_or_leaf
                    ));
                }
                if feature_idx >= 0
                    && ((left_child as usize) >= node_count
                        || (right_child as usize) >= node_count
                        || (left_child as usize) <= n_idx
                        || (right_child as usize) <= n_idx)
                {
                    return Err(format!(
                        "invalid child indices ({left_child}, {right_child}) at node {n_idx} in tree {t_idx}"
                    ));
                }
                nodes.push(FlatNode {
                    feature_idx,
                    threshold_or_leaf,
                    left_child,
                    right_child,
                });
            }
            let mut stack = vec![(0usize, 0usize)];
            while let Some((idx, depth)) = stack.pop() {
                if depth > max_depth as usize {
                    return Err(format!(
                        "tree {t_idx} exceeds declared max_depth {max_depth}"
                    ));
                }
                let node = nodes[idx];
                if node.feature_idx >= 0 {
                    stack.push((node.left_child as usize, depth + 1));
                    stack.push((node.right_child as usize, depth + 1));
                }
            }
            trees.push(MonotonicTree { nodes });
        }
        if cursor != bytes.len() {
            return Err(format!(
                "trailing {} bytes after reranker trees",
                bytes.len() - cursor
            ));
        }
        Ok(Self {
            version,
            max_depth,
            num_features,
            base_score,
            learning_rate,
            trees,
        })
    }
}

#[cfg(feature = "bundled-en")]
const BUNDLED_EN_RERANKER_BYTES: &[u8] = include_bytes!("../assets/en_reranker.bin");

/// Returns the embedded English GBDT reranker when compiled with the `bundled-en` feature.
pub fn bundled_en_reranker() -> Option<&'static MonotonicGbdt> {
    #[cfg(feature = "bundled-en")]
    {
        static MODEL: std::sync::OnceLock<Option<MonotonicGbdt>> = std::sync::OnceLock::new();
        MODEL
            .get_or_init(|| MonotonicGbdt::from_bytes(BUNDLED_EN_RERANKER_BYTES).ok())
            .as_ref()
    }
    #[cfg(not(feature = "bundled-en"))]
    {
        None
    }
}

/// Offline monotonic logistic-loss GBDT trainer.
pub mod train {
    use super::*;

    #[derive(Debug, Clone)]
    pub struct TrainConfig {
        pub num_trees: usize,
        pub max_depth: usize,
        pub learning_rate: f32,
        pub l2_reg: f32,
        pub min_child_hessian: f32,
        pub min_split_gain: f32,
        pub w_fp: f32,
        pub w_fn: f32,
        pub max_leaf_abs: f32,
    }

    impl Default for TrainConfig {
        fn default() -> Self {
            Self {
                num_trees: MAX_TREES,
                max_depth: MAX_DEPTH,
                learning_rate: 0.10,
                l2_reg: 6.0,
                min_child_hessian: 2.0,
                min_split_gain: 0.10,
                w_fp: 4.0,
                w_fn: 1.0,
                max_leaf_abs: 2.0,
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    pub struct TrainMetrics {
        pub samples: usize,
        pub positives: usize,
        pub negatives: usize,
        pub initial_loss: f64,
        pub final_loss: f64,
        pub model_bytes: usize,
    }

    #[inline]
    fn sigmoid(z: f32) -> f32 {
        let zc = z.clamp(-20.0, 20.0);
        1.0 / (1.0 + (-zc).exp())
    }

    #[inline]
    fn leaf_value(sum_g: f64, sum_h: f64, l2_reg: f64, bound_min: f32, bound_max: f32) -> f32 {
        let raw = (-sum_g / (sum_h + l2_reg)) as f32;
        raw.clamp(bound_min, bound_max)
    }

    #[inline]
    fn quadratic_obj(sum_g: f64, sum_h: f64, l2_reg: f64, leaf: f32) -> f64 {
        let v = leaf as f64;
        sum_g * v + 0.5 * (sum_h + l2_reg) * v * v
    }

    fn weighted_log_loss(
        samples: &[(FeatureVec, bool)],
        logits: &[f32],
        w_fp: f32,
        w_fn: f32,
    ) -> f64 {
        let mut loss = 0.0f64;
        let mut w_sum = 0.0f64;
        for ((_, y), &z) in samples.iter().zip(logits.iter()) {
            let w = if *y { w_fn as f64 } else { w_fp as f64 };
            let p = (sigmoid(z) as f64).clamp(1e-7, 1.0 - 1e-7);
            loss += if *y { -w * p.ln() } else { -w * (1.0 - p).ln() };
            w_sum += w;
        }
        if w_sum > 0.0 {
            loss / w_sum
        } else {
            0.0
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_node(
        indices: &mut [usize],
        samples: &[(FeatureVec, bool)],
        grads: &[f32],
        hessians: &[f32],
        depth: usize,
        bound_min: f32,
        bound_max: f32,
        cfg: &TrainConfig,
        nodes: &mut Vec<FlatNode>,
    ) -> u16 {
        let mut sum_g = 0.0f64;
        let mut sum_h = 0.0f64;
        for &idx in indices.iter() {
            sum_g += grads[idx] as f64;
            sum_h += hessians[idx] as f64;
        }
        let l2 = cfg.l2_reg as f64;
        let parent_leaf = leaf_value(sum_g, sum_h, l2, bound_min, bound_max);
        let my_idx = nodes.len() as u16;

        if depth >= cfg.max_depth || indices.len() < 4 || sum_h < (cfg.min_child_hessian as f64) * 2.0
        {
            nodes.push(FlatNode {
                feature_idx: -1,
                threshold_or_leaf: parent_leaf,
                left_child: 0,
                right_child: 0,
            });
            return my_idx;
        }

        let parent_obj = quadratic_obj(sum_g, sum_h, l2, parent_leaf);
        let mut best_gain = cfg.min_split_gain as f64;
        let mut best_feat: Option<usize> = None;
        let mut best_thresh = 0.0f32;
        let mut best_left_leaf = parent_leaf;
        let mut best_right_leaf = parent_leaf;

        let mut work_indices = indices.to_vec();
        for (f_idx, &mono) in FEATURE_MONOTONICITY.iter().enumerate() {
            work_indices.sort_by(|&a, &b| {
                samples[a].0[f_idx]
                    .partial_cmp(&samples[b].0[f_idx])
                    .unwrap_or(Ordering::Equal)
            });

            let mut left_g = 0.0f64;
            let mut left_h = 0.0f64;
            for pos in 0..(work_indices.len() - 1) {
                let s_idx = work_indices[pos];
                let next_idx = work_indices[pos + 1];
                left_g += grads[s_idx] as f64;
                left_h += hessians[s_idx] as f64;

                let v_curr = samples[s_idx].0[f_idx];
                let v_next = samples[next_idx].0[f_idx];
                if (v_next - v_curr).abs() <= 1e-7 {
                    continue;
                }
                let right_h = sum_h - left_h;
                if left_h < cfg.min_child_hessian as f64 || right_h < cfg.min_child_hessian as f64 {
                    continue;
                }
                let right_g = sum_g - left_g;
                let l_leaf = leaf_value(left_g, left_h, l2, bound_min, bound_max);
                let r_leaf = leaf_value(right_g, right_h, l2, bound_min, bound_max);

                if (mono > 0 && l_leaf > r_leaf) || (mono < 0 && l_leaf < r_leaf) {
                    continue;
                }

                let split_obj =
                    quadratic_obj(left_g, left_h, l2, l_leaf) + quadratic_obj(right_g, right_h, l2, r_leaf);
                let gain = parent_obj - split_obj;
                if gain > best_gain {
                    best_gain = gain;
                    best_feat = Some(f_idx);
                    let mid = 0.5 * (v_curr + v_next);
                    best_thresh = if mid < v_next { mid } else { v_curr };
                    best_left_leaf = l_leaf;
                    best_right_leaf = r_leaf;
                }
            }
        }

        let Some(f_idx) = best_feat else {
            nodes.push(FlatNode {
                feature_idx: -1,
                threshold_or_leaf: parent_leaf,
                left_child: 0,
                right_child: 0,
            });
            return my_idx;
        };

        // Partition `indices` in-place around `best_thresh`.
        let mut split_at = 0usize;
        for i in 0..indices.len() {
            if samples[indices[i]].0[f_idx] <= best_thresh {
                indices.swap(i, split_at);
                split_at += 1;
            }
        }
        if split_at == 0 || split_at == indices.len() {
            nodes.push(FlatNode {
                feature_idx: -1,
                threshold_or_leaf: parent_leaf,
                left_child: 0,
                right_child: 0,
            });
            return my_idx;
        }

        let mono = FEATURE_MONOTONICITY[f_idx];
        let (l_min, l_max, r_min, r_max) = if mono > 0 {
            let mid = 0.5 * (best_left_leaf + best_right_leaf);
            (bound_min, bound_max.min(mid), bound_min.max(mid), bound_max)
        } else if mono < 0 {
            let mid = 0.5 * (best_left_leaf + best_right_leaf);
            (bound_min.max(mid), bound_max, bound_min, bound_max.min(mid))
        } else {
            (bound_min, bound_max, bound_min, bound_max)
        };

        nodes.push(FlatNode {
            feature_idx: f_idx as i8,
            threshold_or_leaf: best_thresh,
            left_child: 0,
            right_child: 0,
        });
        let (left_slice, right_slice) = indices.split_at_mut(split_at);
        let left_child = build_node(
            left_slice,
            samples,
            grads,
            hessians,
            depth + 1,
            l_min,
            l_max,
            cfg,
            nodes,
        );
        let right_child = build_node(
            right_slice,
            samples,
            grads,
            hessians,
            depth + 1,
            r_min,
            r_max,
            cfg,
            nodes,
        );
        nodes[my_idx as usize].left_child = left_child;
        nodes[my_idx as usize].right_child = right_child;
        my_idx
    }

    pub fn train_monotonic_gbdt(
        samples: &[(FeatureVec, bool)],
        cfg: &TrainConfig,
    ) -> Result<(MonotonicGbdt, TrainMetrics), String> {
        if samples.is_empty() {
            return Err("cannot train monotonic GBDT with zero samples".to_string());
        }
        if cfg.max_depth > MAX_DEPTH {
            return Err(format!(
                "max_depth {} exceeds MAX_DEPTH ({MAX_DEPTH})",
                cfg.max_depth
            ));
        }
        if !cfg.learning_rate.is_finite()
            || !(0.0..=MAX_LEARNING_RATE).contains(&cfg.learning_rate)
        {
            return Err("learning_rate must be finite and within 0.0..=10.0".to_string());
        }
        if !cfg.max_leaf_abs.is_finite()
            || cfg.max_leaf_abs <= 0.0
            || cfg.max_leaf_abs > MAX_LEAF_ABS
        {
            return Err("max_leaf_abs must be finite and within (0.0, 100.0]".to_string());
        }
        if !cfg.l2_reg.is_finite()
            || cfg.l2_reg < 0.0
            || !cfg.min_child_hessian.is_finite()
            || cfg.min_child_hessian < 0.0
            || !cfg.min_split_gain.is_finite()
            || cfg.min_split_gain < 0.0
        {
            return Err("regularization and split hyperparameters must be finite non-negative numbers".to_string());
        }
        if samples.iter().any(|(feats, _)| {
            feats
                .iter()
                .any(|&v| !v.is_finite() || v.abs() > MAX_THRESHOLD_ABS)
        }) {
            return Err(format!(
                "training sample features must be finite and within [-{MAX_THRESHOLD_ABS}, {MAX_THRESHOLD_ABS}]"
            ));
        }
        let mut pos = 0usize;
        let mut neg = 0usize;
        let mut pos_w = 0.0f64;
        let mut neg_w = 0.0f64;
        for (_, y) in samples {
            if *y {
                pos += 1;
                pos_w += cfg.w_fn as f64;
            } else {
                neg += 1;
                neg_w += cfg.w_fp as f64;
            }
        }
        if pos == 0 || neg == 0 {
            return Err(format!(
                "training set needs both positives and negatives (pos={pos}, neg={neg})"
            ));
        }
        if !pos_w.is_finite() || !neg_w.is_finite() || pos_w <= 0.0 || neg_w <= 0.0 {
            return Err("training weights w_fp and w_fn must be positive finite numbers".to_string());
        }
        let base_score = ((pos_w / neg_w).ln() as f32).clamp(-4.0, 4.0);
        let mut logits = vec![base_score; samples.len()];
        let initial_loss = weighted_log_loss(samples, &logits, cfg.w_fp, cfg.w_fn);

        let mut grads = vec![0.0f32; samples.len()];
        let mut hessians = vec![0.0f32; samples.len()];
        let mut all_indices: Vec<usize> = (0..samples.len()).collect();
        let mut trees = Vec::with_capacity(cfg.num_trees.min(MAX_TREES));

        for _ in 0..cfg.num_trees.min(MAX_TREES) {
            for (i, ((_, y), &z)) in samples.iter().zip(logits.iter()).enumerate() {
                let p = sigmoid(z);
                let target = if *y { 1.0 } else { 0.0 };
                let w = if *y { cfg.w_fn } else { cfg.w_fp };
                grads[i] = w * (p - target);
                hessians[i] = (w * p * (1.0 - p)).max(1e-6);
            }
            let mut nodes = Vec::with_capacity(31);
            build_node(
                &mut all_indices,
                samples,
                &grads,
                &hessians,
                0,
                -cfg.max_leaf_abs,
                cfg.max_leaf_abs,
                cfg,
                &mut nodes,
            );
            let tree = MonotonicTree { nodes };
            for (i, (feat, _)) in samples.iter().enumerate() {
                logits[i] += cfg.learning_rate * tree.eval(feat);
            }
            let is_trivial_leaf = tree.nodes.len() == 1
                && tree.nodes[0].feature_idx < 0
                && tree.nodes[0].threshold_or_leaf.abs() < 1e-6;
            trees.push(tree);
            if is_trivial_leaf {
                break;
            }
        }

        let final_loss = weighted_log_loss(samples, &logits, cfg.w_fp, cfg.w_fn);
        // Partially compensate for the global `-ln(w_fp / w_fn)` log-odds shift introduced by
        // asymmetric sample weights during training so `logit = 0.0` remains centered as a
        // conservative residual while preserving all FP-weighted tree splits and strict monotonicity.
        let asym_shift = if cfg.w_fp > 0.0 && cfg.w_fn > 0.0 {
            0.62 * (cfg.w_fp / cfg.w_fn).ln()
        } else {
            0.0
        };
        let calibrated_base = (base_score + asym_shift).clamp(-4.0, 4.0);
        let model = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: cfg.max_depth as u8,
            num_features: NUM_FEATURES as u8,
            base_score: calibrated_base,
            learning_rate: cfg.learning_rate,
            trees,
        };
        let bytes = model.to_bytes()?;
        let metrics = TrainMetrics {
            samples: samples.len(),
            positives: pos,
            negatives: neg,
            initial_loss,
            final_loss,
            model_bytes: bytes.len(),
        };
        Ok((model, metrics))
    }
}

#[cfg(test)]
mod tests {
    use super::train::{train_monotonic_gbdt, TrainConfig};
    use super::*;

    fn synthetic_training_dataset(count: usize) -> Vec<(FeatureVec, bool)> {
        let mut seed: u64 = 0x5EED_CAFE_1234_5678;
        let mut next_f32 = || -> f32 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((seed >> 40) as f32) / ((1u32 << 24) as f32)
        };

        let mut rows = Vec::with_capacity(count);
        for _ in 0..count {
            let mut feat = [0.0f32; NUM_FEATURES];
            feat[0] = next_f32(); // freq_norm (+)
            feat[1] = next_f32() * 1.8; // raw_edit_cost (-)
            feat[2] = feat[1] * 0.85; // damped_edit_cost (-)
            feat[3] = 0.7 + 0.3 * next_f32();
            feat[4] = (3.0 + 10.0 * next_f32()) / 16.0;
            feat[5] = (next_f32() - 0.5) * 2.0;
            feat[6] = feat[5].abs(); // abs_len_diff (-)
            feat[7] = 0.5 + 0.5 * next_f32(); // multiset_overlap (+)
            feat[8] = if next_f32() > 0.3 { 1.0 } else { 0.0 }; // same_first (+)
            feat[9] = if next_f32() > 0.4 { 1.0 } else { 0.0 }; // same_last (+)
            feat[10] = (next_f32() * 3.0).floor(); // dl_dist (-)
            feat[11] = next_f32(); // damped_bigram (+)
            feat[12] = next_f32() * 0.5; // damped_trigram (+)
            feat[13] = feat[11] - 0.3;
            feat[14] = if next_f32() > 0.8 { 1.0 } else { 0.0 }; // is_known_typo (+)
            feat[19] = 1.0 / (1.0 + (next_f32() * 8.0).floor());
            feat[20] = (feat[1] - 0.5).max(0.0); // motor_excess (-)
            feat[21] = (next_f32() - 0.3) * 0.8; // heuristic_gap (+)
            feat[22] = (next_f32() - 0.3) * 1.6; // damped_neural_margin (+)
            feat[23] = next_f32(); // damped_neural_prob (+)
            feat[24] = (next_f32() - 0.2) * 1.5; // damped_neural_vs_oov (+)

            let score = 1.2 * feat[0]
                - 1.3 * feat[1]
                + 0.7 * feat[11]
                + 0.5 * feat[14]
                + 0.9 * feat[21]
                + 0.6 * feat[22]
                + 0.8 * feat[23]
                + 0.5 * feat[24]
                + 0.15 * (next_f32() - 0.5);
            rows.push((feat, score > 0.85));
        }
        rows
    }

    #[test]
    fn test_gbdt_serialization_roundtrip_and_malformed_rejection() {
        let data = synthetic_training_dataset(400);
        let cfg = TrainConfig::default();
        let (model, metrics) = train_monotonic_gbdt(&data, &cfg).expect("train should succeed");
        assert_eq!(model.version, RERANKER_VERSION);
        assert_eq!(model.num_features, NUM_FEATURES as u8);
        assert!(metrics.final_loss < metrics.initial_loss);
        assert!(metrics.model_bytes <= 16_384, "model too big: {}", metrics.model_bytes);

        let bytes = model.to_bytes().unwrap();
        let decoded = MonotonicGbdt::from_bytes(&bytes).unwrap();
        assert_eq!(model, decoded);

        // Corrupt magic, version, and feature count must fail gracefully:
        let mut bad_magic = bytes.clone();
        bad_magic[0] = b'X';
        assert!(MonotonicGbdt::from_bytes(&bad_magic).is_err());

        let mut bad_version = bytes.clone();
        bad_version[4] = 99;
        assert!(MonotonicGbdt::from_bytes(&bad_version).is_err());

        let mut bad_feats = bytes.clone();
        bad_feats[7] = NUM_FEATURES_V1 as u8;
        assert!(MonotonicGbdt::from_bytes(&bad_feats).is_err());

        // v2 model with feature_idx == 25 (out of 0..25) must be rejected:
        let bad_v2_feat_idx = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree {
                nodes: vec![
                    FlatNode {
                        feature_idx: NUM_FEATURES as i8,
                        threshold_or_leaf: 0.5,
                        left_child: 1,
                        right_child: 2,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: -0.2,
                        left_child: 0,
                        right_child: 0,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 0.2,
                        left_child: 0,
                        right_child: 0,
                    },
                ],
            }],
        };
        let bad_v2_bytes = bad_v2_feat_idx.to_bytes().unwrap();
        assert!(MonotonicGbdt::from_bytes(&bad_v2_bytes).is_err());

        // Trailing bytes must be rejected:
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert!(MonotonicGbdt::from_bytes(&trailing).is_err());
    }

    #[test]
    fn test_gbdt_v1_backwards_compat_roundtrip_and_malformed_rejection() {
        let v1_model = MonotonicGbdt {
            version: RERANKER_VERSION_V1,
            max_depth: 1,
            num_features: NUM_FEATURES_V1 as u8,
            base_score: -0.25,
            learning_rate: 0.1,
            trees: vec![MonotonicTree {
                nodes: vec![
                    FlatNode {
                        feature_idx: (NUM_FEATURES_V1 - 1) as i8, // [21] heuristic_gap_vs_second
                        threshold_or_leaf: 0.1,
                        left_child: 1,
                        right_child: 2,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: -0.4,
                        left_child: 0,
                        right_child: 0,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 0.6,
                        left_child: 0,
                        right_child: 0,
                    },
                ],
            }],
        };

        let v1_bytes = v1_model.to_bytes().unwrap();
        assert_eq!(v1_bytes[4], RERANKER_VERSION_V1);
        assert_eq!(v1_bytes[7], NUM_FEATURES_V1 as u8);

        let decoded = MonotonicGbdt::from_bytes(&v1_bytes).unwrap();
        assert_eq!(decoded, v1_model);
        assert_eq!(decoded.to_bytes().unwrap(), v1_bytes);

        let mut low = [0.0f32; NUM_FEATURES];
        low[21] = 0.05;
        low[22] = 5.0; // v1 model ignores [22..25]
        let mut high = [0.0f32; NUM_FEATURES];
        high[21] = 0.50;
        assert!((decoded.predict(&low) - (-0.25 + 0.1 * -0.4)).abs() < 1e-6);
        assert!((decoded.predict(&high) - (-0.25 + 0.1 * 0.6)).abs() < 1e-6);

        // v1 header claiming 25 features must be rejected:
        let mut bad_v1_num_feats = v1_bytes.clone();
        bad_v1_num_feats[7] = NUM_FEATURES as u8;
        assert!(MonotonicGbdt::from_bytes(&bad_v1_num_feats).is_err());

        // v1 model referencing feature_idx >= 22 (e.g. 22 or 24) must be rejected:
        let bad_v1_feat_idx = MonotonicGbdt {
            version: RERANKER_VERSION_V1,
            max_depth: 1,
            num_features: NUM_FEATURES_V1 as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree {
                nodes: vec![
                    FlatNode {
                        feature_idx: NUM_FEATURES_V1 as i8,
                        threshold_or_leaf: 0.0,
                        left_child: 1,
                        right_child: 2,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: -0.1,
                        left_child: 0,
                        right_child: 0,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 0.1,
                        left_child: 0,
                        right_child: 0,
                    },
                ],
            }],
        };
        let bad_v1_bytes = bad_v1_feat_idx.to_bytes().unwrap();
        assert!(MonotonicGbdt::from_bytes(&bad_v1_bytes).is_err());
    }

    #[test]
    fn test_gbdt_strict_monotonicity_across_all_constrained_features() {
        let data = synthetic_training_dataset(600);
        let cfg = TrainConfig::default();
        let (model, _) = train_monotonic_gbdt(&data, &cfg).expect("train should succeed");

        for (row_idx, (base, _)) in data.iter().enumerate().take(120) {
            let base = *base;
            let base_pred = model.predict(&base);
            for (f_idx, &mono) in FEATURE_MONOTONICITY.iter().enumerate() {
                if mono == 0 {
                    continue;
                }
                for delta in [0.05f32, 0.25, 0.75] {
                    let mut up = base;
                    up[f_idx] += delta;
                    let up_pred = model.predict(&up);
                    if mono > 0 {
                        assert!(
                            up_pred + 1e-6 >= base_pred,
                            "row {row_idx} feat[{f_idx}] (+1): {up_pred} < {base_pred}"
                        );
                    } else {
                        assert!(
                            up_pred <= base_pred + 1e-6,
                            "row {row_idx} feat[{f_idx}] (-1): {up_pred} > {base_pred}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn test_bundled_en_reranker_feature_gate() {
        assert_eq!(
            bundled_en_reranker().is_some(),
            cfg!(feature = "bundled-en"),
            "bundled_en_reranker presence must match bundled-en feature flag"
        );
    }

    #[test]
    fn test_gbdt_bounds_and_nan_feature_safety() {
        let valid_tree = MonotonicTree {
            nodes: vec![
                FlatNode {
                    feature_idx: 0,
                    threshold_or_leaf: 0.5,
                    left_child: 1,
                    right_child: 2,
                },
                FlatNode {
                    feature_idx: -1,
                    threshold_or_leaf: -0.4,
                    left_child: 0,
                    right_child: 0,
                },
                FlatNode {
                    feature_idx: -1,
                    threshold_or_leaf: 0.8,
                    left_child: 0,
                    right_child: 0,
                },
            ],
        };

        // NaN or Inf feature must return 0.0 instead of routing to right_child (0.8).
        let mut nan_feat = [0.0f32; NUM_FEATURES];
        nan_feat[0] = f32::NAN;
        assert_eq!(valid_tree.eval(&nan_feat), 0.0);
        nan_feat[0] = f32::INFINITY;
        assert_eq!(valid_tree.eval(&nan_feat), 0.0);

        let model = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.25,
            learning_rate: 0.5,
            trees: vec![valid_tree],
        };
        // Base score stays intact while NaN tree contribution becomes 0.0.
        assert!((model.predict(&nan_feat) - 0.25).abs() < 1e-6);

        // Out-of-bounds header and node floats must be rejected by from_bytes:
        for (base_score, lr, thresh, leaf) in [
            (101.0, 0.1, 0.5, 0.2),
            (0.0, -0.1, 0.5, 0.2),
            (0.0, 10.5, 0.5, 0.2),
            (0.0, 0.1, 1e5, 0.2),
            (0.0, 0.1, 0.5, 101.0),
            (0.0, 0.1, 0.5, -101.0),
        ] {
            let bad = MonotonicGbdt {
                version: RERANKER_VERSION,
                max_depth: 1,
                num_features: NUM_FEATURES as u8,
                base_score,
                learning_rate: lr,
                trees: vec![MonotonicTree {
                    nodes: vec![
                        FlatNode {
                            feature_idx: 0,
                            threshold_or_leaf: thresh,
                            left_child: 1,
                            right_child: 2,
                        },
                        FlatNode {
                            feature_idx: -1,
                            threshold_or_leaf: leaf,
                            left_child: 0,
                            right_child: 0,
                        },
                        FlatNode {
                            feature_idx: -1,
                            threshold_or_leaf: 0.0,
                            left_child: 0,
                            right_child: 0,
                        },
                    ],
                }],
            };
            let bytes = bad.to_bytes().unwrap();
            assert!(
                MonotonicGbdt::from_bytes(&bytes).is_err(),
                "expected rejection for base={base_score} lr={lr} thresh={thresh} leaf={leaf}"
            );
        }
    }

    #[test]
    fn train_monotonic_gbdt_rejects_zero_or_negative_weights() {
        let samples = vec![([0.0f32; NUM_FEATURES], true), ([1.0f32; NUM_FEATURES], false)];
        let cfg = train::TrainConfig {
            w_fp: 0.0,
            ..Default::default()
        };
        assert!(train::train_monotonic_gbdt(&samples, &cfg).is_err());
        let cfg = train::TrainConfig {
            w_fn: -1.0,
            ..Default::default()
        };
        assert!(train::train_monotonic_gbdt(&samples, &cfg).is_err());
    }

    #[test]
    fn gbdt_rejects_excess_trees_depth_node_count_and_bad_train_cfg() {
        let leaf = FlatNode {
            feature_idx: -1,
            threshold_or_leaf: 0.0,
            left_child: 0,
            right_child: 0,
        };
        let split_root = FlatNode {
            feature_idx: 0,
            threshold_or_leaf: 0.5,
            left_child: 1,
            right_child: 2,
        };

        // Neutral model (num_trees = 0) roundtrips cleanly.
        let neutral = MonotonicGbdt::neutral();
        assert_eq!(
            MonotonicGbdt::from_bytes(&neutral.to_bytes().unwrap()).unwrap(),
            neutral
        );

        // num_trees > MAX_TREES rejected.
        let too_many_trees = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree { nodes: vec![leaf] }; MAX_TREES + 1],
        };
        assert!(MonotonicGbdt::from_bytes(&too_many_trees.to_bytes().unwrap()).is_err());

        // max_depth > MAX_DEPTH rejected.
        let too_deep = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: (MAX_DEPTH + 1) as u8,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree { nodes: vec![leaf] }],
        };
        assert!(MonotonicGbdt::from_bytes(&too_deep.to_bytes().unwrap()).is_err());

        // node_count == 0 rejected.
        let empty_tree = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree { nodes: Vec::new() }],
        };
        assert!(MonotonicGbdt::from_bytes(&empty_tree.to_bytes().unwrap()).is_err());

        // node_count == 4 with max_depth == 1 (max 3 nodes) rejected.
        let overfull_tree = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree {
                nodes: vec![split_root, leaf, leaf, leaf],
            }],
        };
        assert!(MonotonicGbdt::from_bytes(&overfull_tree.to_bytes().unwrap()).is_err());

        // Trainer rejects max_depth > MAX_DEPTH and NaN learning_rate.
        let samples = vec![([0.0f32; NUM_FEATURES], true), ([1.0f32; NUM_FEATURES], false)];
        let bad_depth = train::TrainConfig {
            max_depth: MAX_DEPTH + 1,
            ..Default::default()
        };
        assert!(train::train_monotonic_gbdt(&samples, &bad_depth).is_err());
        let bad_lr = train::TrainConfig {
            learning_rate: f32::NAN,
            ..Default::default()
        };
        assert!(train::train_monotonic_gbdt(&samples, &bad_lr).is_err());

        // Depth-2 linear chain claiming max_depth = 1 (3 nodes <= 3) must be rejected.
        let deep_chain = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree {
                nodes: vec![
                    FlatNode {
                        feature_idx: 0,
                        threshold_or_leaf: 0.5,
                        left_child: 1,
                        right_child: 1,
                    },
                    FlatNode {
                        feature_idx: 0,
                        threshold_or_leaf: 0.8,
                        left_child: 2,
                        right_child: 2,
                    },
                    leaf,
                ],
            }],
        };
        assert!(MonotonicGbdt::from_bytes(&deep_chain.to_bytes().unwrap()).is_err());

        // Trainer rejects negative min_split_gain and NaN/out-of-bounds sample features.
        let bad_gain = train::TrainConfig {
            min_split_gain: -0.1,
            ..Default::default()
        };
        assert!(train::train_monotonic_gbdt(&samples, &bad_gain).is_err());
        let mut nan_feat = [0.0f32; NUM_FEATURES];
        nan_feat[0] = f32::NAN;
        assert!(
            train::train_monotonic_gbdt(&[(nan_feat, true), ([1.0f32; NUM_FEATURES], false)], &Default::default())
                .is_err()
        );
        let mut huge_feat = [0.0f32; NUM_FEATURES];
        huge_feat[0] = 1e6;
        assert!(
            train::train_monotonic_gbdt(&[(huge_feat, true), ([1.0f32; NUM_FEATURES], false)], &Default::default())
                .is_err()
        );
    }
}
