//! Offline monotonic logistic-loss GBDT trainer.

use std::cmp::Ordering;

use smartkey_core::reranker::{
    FeatureVec, FlatNode, MonotonicGbdt, MonotonicTree, FEATURE_MONOTONICITY, MAX_DEPTH,
    MAX_TREES, NUM_FEATURES, RERANKER_VERSION,
};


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

struct TreeBuildInput<'a> {
    samples: &'a [(FeatureVec, bool)],
    grads: &'a [f32],
    hessians: &'a [f32],
    cfg: &'a TrainConfig,
}

fn build_node(
    input: &TreeBuildInput<'_>,
    indices: &mut [usize],
    depth: usize,
    bound_min: f32,
    bound_max: f32,
    nodes: &mut Vec<FlatNode>,
) -> Result<u16, String> {
    let mut sum_g = 0.0f64;
    let mut sum_h = 0.0f64;
    for &idx in indices.iter() {
        sum_g += input.grads[idx] as f64;
        sum_h += input.hessians[idx] as f64;
    }
    let l2 = input.cfg.l2_reg as f64;
    let parent_leaf = leaf_value(sum_g, sum_h, l2, bound_min, bound_max);
    let my_idx = u16::try_from(nodes.len())
        .map_err(|_| format!("reranker tree node count exceeds u16::MAX ({})", nodes.len()))?;

    if depth >= input.cfg.max_depth
        || indices.len() < 4
        || sum_h < (input.cfg.min_child_hessian as f64) * 2.0
    {
        nodes.push(FlatNode {
            feature_idx: -1,
            threshold_or_leaf: parent_leaf,
            left_child: 0,
            right_child: 0,
        });
        return Ok(my_idx);
    }

    let parent_obj = quadratic_obj(sum_g, sum_h, l2, parent_leaf);
    let mut best_gain = input.cfg.min_split_gain as f64;
    let mut best_feat: Option<usize> = None;
    let mut best_thresh = 0.0f32;
    let mut best_left_leaf = parent_leaf;
    let mut best_right_leaf = parent_leaf;

    let mut work_indices = indices.to_vec();
    for (f_idx, &mono) in FEATURE_MONOTONICITY.iter().enumerate() {
        work_indices.sort_by(|&a, &b| {
            input.samples[a].0[f_idx]
                .partial_cmp(&input.samples[b].0[f_idx])
                .unwrap_or(Ordering::Equal)
        });

        let mut left_g = 0.0f64;
        let mut left_h = 0.0f64;
        for pos in 0..(work_indices.len() - 1) {
            let s_idx = work_indices[pos];
            let next_idx = work_indices[pos + 1];
            left_g += input.grads[s_idx] as f64;
            left_h += input.hessians[s_idx] as f64;

            let v_curr = input.samples[s_idx].0[f_idx];
            let v_next = input.samples[next_idx].0[f_idx];
            if (v_next - v_curr).abs() <= 1e-7 {
                continue;
            }
            let right_h = sum_h - left_h;
            if left_h < input.cfg.min_child_hessian as f64
                || right_h < input.cfg.min_child_hessian as f64
            {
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
                best_thresh = 0.5 * (v_curr + v_next);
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
        return Ok(my_idx);
    };

    // Partition `indices` in-place around `best_thresh`.
    let mut split_at = 0usize;
    for i in 0..indices.len() {
        if input.samples[indices[i]].0[f_idx] <= best_thresh {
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
        return Ok(my_idx);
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

    let feat_i8 = i8::try_from(f_idx)
        .map_err(|_| format!("feature index {f_idx} exceeds i8::MAX"))?;
    nodes.push(FlatNode {
        feature_idx: feat_i8,
        threshold_or_leaf: best_thresh,
        left_child: 0,
        right_child: 0,
    });
    let (left_slice, right_slice) = indices.split_at_mut(split_at);
    let left_child = build_node(input, left_slice, depth + 1, l_min, l_max, nodes)?;
    let right_child = build_node(input, right_slice, depth + 1, r_min, r_max, nodes)?;
    nodes[my_idx as usize].left_child = left_child;
    nodes[my_idx as usize].right_child = right_child;
    Ok(my_idx)
}

pub fn train_monotonic_gbdt(
    samples: &[(FeatureVec, bool)],
    cfg: &TrainConfig,
) -> Result<(MonotonicGbdt, TrainMetrics), String> {
    if cfg.max_depth == 0 || cfg.max_depth > MAX_DEPTH {
        return Err(format!(
            "invalid reranker max_depth {} (expected 1..={MAX_DEPTH})",
            cfg.max_depth
        ));
    }
    if cfg.num_trees == 0 {
        return Err("invalid reranker num_trees 0 (expected >= 1)".to_string());
    }
    if !cfg.learning_rate.is_finite() || cfg.learning_rate <= 0.0 {
        return Err(format!(
            "invalid reranker learning_rate {} (expected finite > 0.0)",
            cfg.learning_rate
        ));
    }
    if !cfg.max_leaf_abs.is_finite() || cfg.max_leaf_abs <= 0.0 {
        return Err(format!(
            "invalid reranker max_leaf_abs {} (expected finite > 0.0)",
            cfg.max_leaf_abs
        ));
    }
    if samples.is_empty() {
        return Err("cannot train monotonic GBDT with zero samples".to_string());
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
        let input = TreeBuildInput {
            samples,
            grads: &grads,
            hessians: &hessians,
            cfg,
        };
        build_node(
            &input,
            &mut all_indices,
            0,
            -cfg.max_leaf_abs,
            cfg.max_leaf_abs,
            &mut nodes,
        )?;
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
    let max_depth = u8::try_from(cfg.max_depth)
        .map_err(|_| format!("max_depth {} exceeds u8::MAX", cfg.max_depth))?;
    let num_features = u8::try_from(NUM_FEATURES)
        .map_err(|_| format!("NUM_FEATURES {NUM_FEATURES} exceeds u8::MAX"))?;
    let model = MonotonicGbdt {
        version: RERANKER_VERSION,
        max_depth,
        num_features,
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
