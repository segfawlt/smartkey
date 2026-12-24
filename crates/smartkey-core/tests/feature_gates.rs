//! Verifies core types and traits remain usable across every feature combination.

use smartkey_core::traits::{UnavailableVocabOracle, VocabularyOracle, WordValidity};
use smartkey_core::types::{AppProfile, LangId};

#[test]
fn unavailable_vocab_oracle_fails_closed() {
    let oracle = UnavailableVocabOracle;
    assert_eq!(oracle.check_word("hello"), WordValidity::Unavailable);
    assert_eq!(LangId::en().as_str(), "en");
    assert_eq!(AppProfile::default(), AppProfile::Prose);
}

#[cfg(feature = "lang-latin")]
#[test]
fn latin_feature_exposes_scorer_module() {
    let (min_score, min_margin) = smartkey_core::scorer::LatinScorer::thresholds(
        smartkey_core::types::Aggressiveness::Balanced,
    );
    assert!(
        min_score.is_finite() && min_margin.is_finite() && min_score > min_margin && min_margin > 0.0
    );
}

#[cfg(feature = "lang-vi")]
#[test]
fn vi_feature_exposes_vi_telex_module() {
    let opts = smartkey_core::vi_telex::LotusOptions::from_fcitx5_conf_str("InputMethod=vni\n");
    assert_eq!(opts.input_method, smartkey_core::vi_telex::ViInputMethod::Vni);
}
