//! Offline lexicon pack compiler, homograph linter, and ML trainers for SmartKey.

pub mod fetch;
pub mod lint;
pub mod neural_train;
pub mod pack_builder;
pub mod reranker_train;

pub use lint::{lint_proper_nouns, ProperNounLint, PROPER_NOUN_MIN_CASE_GAP};
pub use neural_train::{train_neural_context_model, NeuralTrainConfig, NeuralTrainMetrics};
pub use pack_builder::{
    build_pack_from_dir, parse_pack_recipe, BuiltPack, PackBuildOptions, PackRecipe,
};
pub use reranker_train::{train_monotonic_gbdt, TrainConfig, TrainMetrics};
