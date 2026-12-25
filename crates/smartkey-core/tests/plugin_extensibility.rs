use std::any::Any;
use std::sync::Arc;

use smartkey_core::lexicon::PackLexicon;
use smartkey_core::session::{KeyInput, LexiconRegistry, SessionAction};
use smartkey_core::traits::{
    EvalContext, LanguagePlugin, UnavailableVocabOracle, UserRuleView, VocabularyOracle,
};
use smartkey_core::types::{
    Candidate, EvalOutcome, Explanation, LangId, MatchKind, ScorerConfig,
};
use smartkey_core::{RuleStore, SmartKeyEngine, SmartKeySession};

struct EsperantoPlugin;

impl LanguagePlugin for EsperantoPlugin {
    fn lang_id(&self) -> &str {
        "eo"
    }

    fn ml_capability_rank(&self) -> u8 {
        0
    }

    fn lexicon(&self) -> Option<&PackLexicon> {
        None
    }

    fn vocab_oracle(&self) -> &dyn VocabularyOracle {
        &UnavailableVocabOracle
    }

    fn evaluate(
        &self,
        token: &str,
        _ctx: &EvalContext<'_>,
        _config: &ScorerConfig,
        _rules: &dyn UserRuleView,
    ) -> EvalOutcome {
        if token == "salton" {
            EvalOutcome::Autocorrect {
                replacement: "saluton".to_string(),
                kind: MatchKind::KnownTypoDict,
                score: 0.99,
                margin: 0.50,
            }
        } else {
            EvalOutcome::Unchanged {
                reason: MatchKind::ValidWord,
                do_not_learn: false,
            }
        }
    }

    fn explain(
        &self,
        token: &str,
        ctx: &EvalContext<'_>,
        config: &ScorerConfig,
        rules: &dyn UserRuleView,
    ) -> Explanation {
        let outcome = self.evaluate(token, ctx, config, rules);
        let top_candidates = if token == "salton" {
            vec![Candidate {
                replacement: "saluton".to_string(),
                edit_cost: 1.0,
                freq: 200,
                bigram_boost: 0.0,
                score: 0.99,
                kind: MatchKind::KnownTypoDict,
            }]
        } else {
            Vec::new()
        };
        Explanation {
            input: token.to_string(),
            prev_word: ctx.prev_word.map(str::to_string),
            boundary_punct: ctx.boundary_punct,
            outcome,
            top_candidates,
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[test]
fn custom_esperanto_plugin_runs_end_to_end() {
    let mut registry = LexiconRegistry::new();
    registry.register_plugin(Arc::new(EsperantoPlugin));
    let store = RuleStore::in_memory(smartkey_core::Preset::Balanced);
    let mut engine = SmartKeyEngine::from_registry(registry, store);
    let mut session = SmartKeySession::new();
    session.set_lang(LangId("eo".to_string()));

    let mut now = 1000_u64;
    for ch in "salton".chars() {
        let _ = session.process_key(&mut engine, KeyInput::Char(ch), now);
        now += 80;
    }
    let out = session.process_key(&mut engine, KeyInput::Char(' '), now);
    match &out.action {
        SessionAction::Replace { insert, .. } => {
            assert_eq!(insert, "saluton ", "expected 'salton ' -> 'saluton ', got {out:?}");
        }
        other => panic!("expected Replace action for 'salton ', got {other:?}"),
    }

    let ctx = EvalContext::default();
    let exp = engine.explain_token_for_lang("eo", "salton", &ctx);
    assert!(
        exp.top_candidates.iter().any(|c| c.replacement == "saluton"),
        "expected 'saluton' in explain top_candidates, got {:?}",
        exp.top_candidates
    );
}

#[cfg(feature = "bundled-vi")]
#[test]
fn vi_explain_isolates_from_english_fuzzy_candidates() {
    let engine = SmartKeyEngine::new_bundled(RuleStore::in_memory(smartkey_core::Preset::Balanced))
        .expect("bundled engine");
    let ctx = EvalContext::default();
    let exp = engine.explain_token_for_lang("vi", "nuocs", &ctx);
    assert!(
        exp.top_candidates.iter().any(|c| c.replacement == "nước"),
        "expected 'nước' in vi explain top_candidates, got {:?}",
        exp.top_candidates
    );
    assert!(
        exp.top_candidates.iter().all(|c| !c.replacement.is_ascii()),
        "expected no ASCII/English fuzzy candidates in vi explain, got {:?}",
        exp.top_candidates
    );
    let mut engine_off =
        SmartKeyEngine::new_bundled(RuleStore::in_memory(smartkey_core::Preset::Balanced))
            .expect("bundled engine");
    engine_off
        .store_mut()
        .set_plugin_enabled("vi-lotus", false)
        .unwrap();
    let exp_off = engine_off.explain_token_for_lang("vi", "nuocs", &ctx);
    assert!(
        matches!(exp_off.outcome, EvalOutcome::Unchanged { .. })
            && exp_off.top_candidates.is_empty(),
        "disabled vi-lotus explain must not rescue: {exp_off:?}"
    );
}

#[cfg(all(feature = "lang-vi", feature = "bundled-vi"))]
#[test]
fn lotus_conf_hot_reload_and_runtime_options_survive_reload_dicts() {
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "smartkey_lotus_hot_reload_{}_{}",
        std::process::id(),
        nonce
    ));
    let smartkey_dir = dir.join("smartkey");
    let lotus_dir = dir.join("fcitx5/conf");
    fs::create_dir_all(&smartkey_dir).unwrap();
    fs::create_dir_all(&lotus_dir).unwrap();

    let rules_path = smartkey_dir.join("rules.toml");
    let state_path = smartkey_dir.join("learner_state.json");
    let lotus_conf = lotus_dir.join("lotus.conf");
    fs::write(&lotus_conf, "ModernStyle=True\n").unwrap();

    let store = RuleStore::load_or_init(rules_path, state_path, smartkey_core::Preset::Balanced)
        .expect("load store");
    let mut engine = SmartKeyEngine::new_bundled(store).expect("bundled engine");
    let mut session = SmartKeySession::new();
    session.set_lang(LangId::vi());

    assert!(engine.effective_lotus_options().modern_style);
    let sim_before = engine
        .registry()
        .plugin("vi")
        .and_then(|p| p.preedit_adapter())
        .expect("vi adapter")
        .simulate_word("hoas");
    assert_eq!(sim_before.preedit_before_break, "hoá");

    // Use a larger content change so FileStamp (size/mtime) changes even on coarse filesystems.
    fs::write(&lotus_conf, "ModernStyle=False\n# changed\n").unwrap();
    session.reset(&mut engine);

    assert!(!engine.effective_lotus_options().modern_style);
    let sim_after_disk = engine
        .registry()
        .plugin("vi")
        .and_then(|p| p.preedit_adapter())
        .expect("vi adapter")
        .simulate_word("hoas");
    assert_eq!(sim_after_disk.preedit_before_break, "hóa");

    let mut forced = engine.effective_lotus_options();
    forced.modern_style = true;
    engine.store_mut().set_lotus_options(forced);
    assert!(engine.effective_lotus_options().modern_style);
    let sim_after_store = engine
        .registry()
        .plugin("vi")
        .and_then(|p| p.preedit_adapter())
        .expect("vi adapter")
        .simulate_word("hoas");
    assert_eq!(sim_after_store.preedit_before_break, "hoá");

    let mut rt = engine.effective_lotus_options();
    rt.modern_style = false;
    engine.set_runtime_lotus_options(Some(rt));
    assert!(!engine.effective_lotus_options().modern_style);
    let _ = engine.reload_dicts();
    assert!(!engine.effective_lotus_options().modern_style);
    let sim_after_reload = engine
        .registry()
        .plugin("vi")
        .and_then(|p| p.preedit_adapter())
        .expect("vi adapter")
        .simulate_word("hoas");
    assert_eq!(sim_after_reload.preedit_before_break, "hóa");

    let _ = fs::remove_dir_all(&dir);
}
