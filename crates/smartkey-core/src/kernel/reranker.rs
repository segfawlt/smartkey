//! Pure-Rust compact monotonic Gradient Boosted Decision Tree (GBDT) reranker.
//!
//! Zero external ML dependencies. Stores up to 32 depth-4 binary trees in a flat `~8 KB`
//! little-endian binary format (`SKGB` v1/v2) with hard monotonicity guarantees across
//! frequency, motor edit cost, context, heuristic gap, and damped neural context features.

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
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree {
                nodes: vec![FlatNode {
                    feature_idx: -1,
                    threshold_or_leaf: 0.0,
                    left_child: 0,
                    right_child: 0,
                }],
            }],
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
        let max_depth = bytes[6];
        let num_features = bytes[7];
        if num_trees == 0 || num_trees > MAX_TREES {
            return Err(format!(
                "invalid reranker num_trees {num_trees} (expected 1..={MAX_TREES})"
            ));
        }
        if max_depth == 0 || max_depth as usize > MAX_DEPTH {
            return Err(format!(
                "invalid reranker max_depth {max_depth} (expected 1..={MAX_DEPTH})"
            ));
        }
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
            if node_count == 0 {
                return Err(format!("empty tree {t_idx} in reranker"));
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
            validate_tree_depth_and_monotonicity(&nodes, max_depth as usize, t_idx)?;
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

fn validate_tree_depth_and_monotonicity(
    nodes: &[FlatNode],
    max_depth: usize,
    t_idx: usize,
) -> Result<(), String> {
    fn visit(
        nodes: &[FlatNode],
        idx: usize,
        depth: usize,
        max_depth: usize,
        t_idx: usize,
    ) -> Result<(f32, f32), String> {
        let node = nodes[idx];
        if node.feature_idx < 0 {
            return Ok((node.threshold_or_leaf, node.threshold_or_leaf));
        }
        if depth >= max_depth {
            return Err(format!(
                "tree {t_idx} exceeds declared max_depth {max_depth} at node {idx}"
            ));
        }
        let (l_min, l_max) = visit(nodes, node.left_child as usize, depth + 1, max_depth, t_idx)?;
        let (r_min, r_max) = visit(nodes, node.right_child as usize, depth + 1, max_depth, t_idx)?;
        let mono = FEATURE_MONOTONICITY[node.feature_idx as usize];
        if mono > 0 && l_max > r_min {
            return Err(format!(
                "monotonicity violation (+1) on feature {} at node {idx} in tree {t_idx}: left_max={l_max} > right_min={r_min}",
                node.feature_idx
            ));
        }
        if mono < 0 && l_min < r_max {
            return Err(format!(
                "monotonicity violation (-1) on feature {} at node {idx} in tree {t_idx}: left_min={l_min} < right_max={r_max}",
                node.feature_idx
            ));
        }
        Ok((l_min.min(r_min), l_max.max(r_max)))
    }
    let _ = visit(nodes, 0, 0, max_depth, t_idx)?;
    Ok(())
}

#[cfg(feature = "bundled-en")]
const BUNDLED_EN_RERANKER_BYTES: &[u8] = include_bytes!("../../assets/en_reranker.bin");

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


#[cfg(test)]
mod tests {
    use super::*;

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
                        feature_idx: (NUM_FEATURES_V1 - 1) as i8,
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
        low[22] = 5.0;
        let mut high = [0.0f32; NUM_FEATURES];
        high[21] = 0.50;
        assert!((decoded.predict(&low) - (-0.25 + 0.1 * -0.4)).abs() < 1e-6);
        assert!((decoded.predict(&high) - (-0.25 + 0.1 * 0.6)).abs() < 1e-6);

        let mut bad_v1_num_feats = v1_bytes.clone();
        bad_v1_num_feats[7] = NUM_FEATURES as u8;
        assert!(MonotonicGbdt::from_bytes(&bad_v1_num_feats).is_err());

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
        assert!(MonotonicGbdt::from_bytes(&bad_v1_feat_idx.to_bytes().unwrap()).is_err());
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
        assert!((model.predict(&nan_feat) - 0.25).abs() < 1e-6);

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
    fn test_rf1_rejects_non_monotone_and_over_cap_skgb() {
        let inverted = MonotonicGbdt {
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
                        right_child: 2,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 1.5,
                        left_child: 0,
                        right_child: 0,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: -0.5,
                        left_child: 0,
                        right_child: 0,
                    },
                ],
            }],
        };
        assert!(MonotonicGbdt::from_bytes(&inverted.to_bytes().unwrap()).is_err());

        let leaf_tree = MonotonicTree {
            nodes: vec![FlatNode {
                feature_idx: -1,
                threshold_or_leaf: 0.1,
                left_child: 0,
                right_child: 0,
            }],
        };
        let over_cap = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![leaf_tree; 64],
        };
        assert!(MonotonicGbdt::from_bytes(&over_cap.to_bytes().unwrap()).is_err());

        let inverted_neg = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree {
                nodes: vec![
                    FlatNode {
                        feature_idx: 1,
                        threshold_or_leaf: 0.5,
                        left_child: 1,
                        right_child: 2,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: -0.5,
                        left_child: 0,
                        right_child: 0,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 1.5,
                        left_child: 0,
                        right_child: 0,
                    },
                ],
            }],
        };
        assert!(MonotonicGbdt::from_bytes(&inverted_neg.to_bytes().unwrap()).is_err());

        let too_deep = MonotonicGbdt {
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
                        right_child: 2,
                    },
                    FlatNode {
                        feature_idx: 0,
                        threshold_or_leaf: 0.25,
                        left_child: 3,
                        right_child: 4,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 0.5,
                        left_child: 0,
                        right_child: 0,
                    },
                    FlatNode {
                        feature_idx: -1,
                        threshold_or_leaf: 0.0,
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
        assert!(MonotonicGbdt::from_bytes(&too_deep.to_bytes().unwrap()).is_err());

        let empty_tree = MonotonicGbdt {
            version: RERANKER_VERSION,
            max_depth: 1,
            num_features: NUM_FEATURES as u8,
            base_score: 0.0,
            learning_rate: 0.1,
            trees: vec![MonotonicTree { nodes: Vec::new() }],
        };
        assert!(MonotonicGbdt::from_bytes(&empty_tree.to_bytes().unwrap()).is_err());
    }
}
