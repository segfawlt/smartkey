use std::sync::Arc;

use super::*;
use super::dict::{cached_env_lotus_dict, resolve_default_vi_syllables};

#[test]
fn test_dict_lookup_and_prefix() {
    assert!(is_vietnamese_dict_word("tiếng"));
    assert!(is_vietnamese_dict_word("những"));
    assert!(is_vietnamese_dict_word("việt"));
    assert!(is_vietnamese_dict_word("không"));
    assert!(is_vietnamese_dict_word("được"));
    assert!(is_vietnamese_dict_word("người"));
    assert!(is_vietnamese_dict_word("anh"));
    assert!(is_vietnamese_dict_word("em"));
    assert!(is_vietnamese_dict_word("nha"));
    assert!(has_vietnamese_dict_prefix("tiê"));
    assert!(!is_vietnamese_dict_word("ttieengs"));
}

#[test]
fn test_lotus_screen_chars_simulation() {
    // Valid Vietnamese word:
    let sim_ok = simulate_lotus_word("tieengs");
    assert_eq!(sim_ok.committed_at_break, "tiếng");
    assert!(sim_ok.is_valid_vietnamese);
    assert!(sim_ok.is_composed_vietnamese);

    // 2x initial consonant `ttieengs` -> 8 ASCII chars on screen:
    let sim_tt = simulate_lotus_word("ttieengs");
    assert_eq!(sim_tt.preedit_before_break, "ttieengs");
    assert_eq!(sim_tt.screen_chars, 8);
    assert!(!sim_tt.is_valid_vietnamese);

    // 3x vowel mark `tieeengs` -> 3rd `e` undoes `ê -> ee`, leaving 7 ASCII chars ("tieengs") on screen!
    let sim_eee = simulate_lotus_word("tieeengs");
    assert_eq!(sim_eee.preedit_before_break, "tieengs");
    assert_eq!(sim_eee.screen_chars, 7);
    assert!(!sim_eee.is_valid_vietnamese);

    // 2x tone key `tieengss` -> 2nd `s` undoes acute tone leaving `ê`, triggering EnglishMode fallback -> 8 chars!
    let sim_ss = simulate_lotus_word("tieengss");
    assert_eq!(sim_ss.preedit_before_break, "tieengss");
    assert_eq!(sim_ss.screen_chars, 8);
    assert!(!sim_ss.is_valid_vietnamese);

    // 3x `d` (`dddi`) -> 3rd `d` undoes `đ -> dd`, leaving 3 ASCII chars ("ddi") on screen!
    let sim_ddd = simulate_lotus_word("dddi");
    assert_eq!(sim_ddd.preedit_before_break, "ddi");
    assert_eq!(sim_ddd.screen_chars, 3);
    assert!(!sim_ddd.is_valid_vietnamese);
}

#[test]
fn test_rescue_telex_typos() {
    let r1 = rescue_telex_typo("ttieengs").expect("should rescue ttieengs");
    assert_eq!(r1.replacement, "tiếng");
    assert_eq!(r1.screen_chars, 8);

    let r2 = rescue_telex_typo("tieenngs").expect("should rescue tieenngs");
    assert_eq!(r2.replacement, "tiếng");
    assert_eq!(r2.screen_chars, 8);

    let r3 = rescue_telex_typo("tieeengs").expect("should rescue tieeengs");
    assert_eq!(r3.replacement, "tiếng");
    assert_eq!(r3.screen_chars, 7);

    let r4 = rescue_telex_typo("tieengss").expect("should rescue tieengss");
    assert_eq!(r4.replacement, "tiếng");
    assert_eq!(r4.screen_chars, 8);

    let r5 = rescue_telex_typo("hnuxng").expect("should rescue hnuxng");
    assert_eq!(r5.replacement, "nhũng");
    assert_eq!(r5.screen_chars, 6);

    let r5b = rescue_telex_typo("hnuwngx").expect("should rescue hnuwngx");
    assert_eq!(r5b.replacement, "những");
    assert_eq!(r5b.screen_chars, 7);

    let r5c = rescue_telex_typo("hnwxng").expect("should rescue hnwxng");
    assert_eq!(r5c.replacement, "những");
    assert_eq!(r5c.screen_chars, 6);

    let r6 = rescue_telex_typo("dddi").expect("should rescue dddi");
    assert_eq!(r6.replacement, "đi");
    assert_eq!(r6.screen_chars, 3);

    let r7 = rescue_telex_typo("khhoong").expect("should rescue khhoong");
    assert_eq!(r7.replacement, "không");

    let r8 = rescue_telex_typo("khooong").expect("should rescue khooong");
    assert_eq!(r8.replacement, "không");

    let r9 = rescue_telex_typo("vieetjj").expect("should rescue vieetjj");
    assert_eq!(r9.replacement, "việt");

    let r10 = rescue_telex_typo("tieegns").expect("should rescue tieegns");
    assert_eq!(r10.replacement, "tiếng");

    let r11 = rescue_telex_typo("hoagnf").expect("should rescue hoagnf");
    assert_eq!(r11.replacement, "hoàng");
    assert_eq!(r11.screen_chars, 6);

    let r12 = rescue_telex_typo("hoafgn").expect("should rescue hoafgn");
    assert_eq!(r12.replacement, "hoàng");
    assert_eq!(r12.screen_chars, 6);

    let r13 = rescue_telex_typo("hoagfn").expect("should rescue hoagfn");
    assert_eq!(r13.replacement, "hoàng");
    assert_eq!(r13.screen_chars, 6);
    assert_eq!(rescue_telex_typo("Hoagfn").unwrap().replacement, "Hoàng");

    let r14 = rescue_telex_typo("tieegsn").expect("should rescue tieegsn");
    assert_eq!(r14.replacement, "tiếng");

    let r15 = rescue_telex_typo("lihjc").expect("should rescue lihjc");
    assert_eq!(r15.replacement, "lịch");

    let r16 = rescue_telex_typo("thahsn").expect("should rescue thahsn");
    assert_eq!(r16.replacement, "thánh");

    // Casing preservation:
    assert_eq!(rescue_telex_typo("Ttieengs").unwrap().replacement, "Tiếng");
    assert_eq!(rescue_telex_typo("TTieengs").unwrap().replacement, "Tiếng");
    assert_eq!(rescue_telex_typo("TTIEENGS").unwrap().replacement, "TIẾNG");
}

#[test]
fn test_english_words_never_falsely_rescued_to_toneless_vietnamese() {
    for word in [
        "inn", "see", "too", "off", "all", "add", "egg", "odd", "ill", "bee", "fee", "free",
        "tree", "feel", "need", "book", "look", "good", "food", "cool", "tool", "issue",
        "class", "glass", "grass", "pass", "less", "mess", "boss", "loss", "full", "pull",
        "dont", "cant", "wont", "teh", "chagnes", "github",
    ] {
        assert_eq!(
            rescue_telex_typo(word),
            None,
            "English word {word:?} should not be falsely converted to Vietnamese"
        );
    }
}

#[test]
fn test_rescue_single_key_substitution_on_uinput_restore() {
    // `duongx`: Lotus composes runic `duõng` mid-word, `mustFallbackToEnglish()` restores the
    // raw keys at the break (`needs_uinput_restore_on_break`). The user hit ONE wrong tone key
    // (`x` instead of `w`); substituting within Telex-functional keys reaches `duongw -> dương`.
    let r1 = rescue_telex_typo("duongx").expect("should rescue duongx -> dương");
    assert_eq!(r1.replacement, "dương");
    assert_eq!(r1.screen_chars, 5);

    // Casing preservation for the substitution class:
    assert_eq!(rescue_telex_typo("Duongx").unwrap().replacement, "Dương");

    // Restore-class words whose only fix is a wrong tone/mark key stay rescueable:
    assert_eq!(rescue_telex_typo("duongj").unwrap().replacement, "dương");
}

#[test]
fn test_no_substitution_rescue_outside_restore_class() {
    // Words Lotus never composed mid-word (no runes on screen, `needs_uinput_restore_on_break`
    // == false) must never enter the substitution strategy — the user may be typing English
    // or slang deliberately:
    assert_eq!(rescue_telex_typo("was"), None);
    assert_eq!(rescue_telex_typo("helo"), None);
    assert_eq!(rescue_telex_typo("ax"), None);
    // Already-valid dict words never rescue:
    assert_eq!(rescue_telex_typo("chàng"), None);
    assert_eq!(rescue_telex_typo("changf"), None);
    // Non-functional consonant positions are never rewritten (`duongj` rescues only via its
    // `j` tone key, never by rewriting the `g`), and no substitution may reach a dict word
    // from a non-restore token:
    assert_eq!(rescue_telex_typo("heloj"), None);
}

#[test]
fn test_rescue_omitted_ie_ye_circumflex_and_unique_mark_without_bare_ascii_fp() {
    // Strategy 5a: `tienf` previously hit Strategy 5 and mis-rescued to `tiẻn`; must rescue
    // to `tiền` (along with other omitted `ie`/`ye`+coda words) with casing preserved:
    assert_eq!(rescue_telex_typo("tienf").unwrap().replacement, "tiền");
    assert_eq!(rescue_telex_typo("Tienf").unwrap().replacement, "Tiền");
    assert_eq!(rescue_telex_typo("TIENF").unwrap().replacement, "TIỀN");
    assert_eq!(rescue_telex_typo("tiens").unwrap().replacement, "tiến");
    assert_eq!(rescue_telex_typo("tienj").unwrap().replacement, "tiện");
    assert_eq!(rescue_telex_typo("tienx").unwrap().replacement, "tiễn");
    assert_eq!(rescue_telex_typo("vietj").unwrap().replacement, "việt");
    assert_eq!(rescue_telex_typo("Vietj").unwrap().replacement, "Việt");
    assert_eq!(rescue_telex_typo("viets").unwrap().replacement, "viết");
    assert_eq!(rescue_telex_typo("chuyenf").unwrap().replacement, "chuyền");
    assert_eq!(rescue_telex_typo("nguyenx").unwrap().replacement, "nguyễn");
    assert_eq!(rescue_telex_typo("ddiemr").unwrap().replacement, "điểm");
    assert_eq!(rescue_telex_typo("ddienj").unwrap().replacement, "điện");
    // Rare single-candidate `ddiems -> điếm` (`freq=58`) falls below `VI_MIN_RESCUE_SCORE` in weighted mode,
    // while remaining rescueable in packless unweighted mode:
    assert_eq!(rescue_telex_typo("ddiems"), None);
    let packless_dict_s5a = resolve_default_vi_syllables();
    assert_eq!(
        rescue_telex_typo_ranked_with_dict(
            "ddiems",
            LotusOptions::default(),
            &packless_dict_s5a,
            None,
            None
        )
        .unwrap()
        .replacement,
        "điếm"
    );

    // Strategy 6: unambiguous 1-mark checked-coda & `ddFreeStyle` words rescue cleanly:
    assert_eq!(rescue_telex_typo("buocs").unwrap().replacement, "bước");
    assert_eq!(rescue_telex_typo("buocj").unwrap().replacement, "buộc");
    assert_eq!(rescue_telex_typo("dduocj").unwrap().replacement, "được");
    assert_eq!(rescue_telex_typo("cuops").unwrap().replacement, "cướp");

    // Weighted rescue resolves `nuocs -> nước`, `nguoif -> người`, `cuaj -> của`, `ddwojt -> đợt`
    // while packless unweighted mode preserves legacy unambiguous Strategy 6 behavior.
    assert_eq!(rescue_telex_typo("nuocs").unwrap().replacement, "nước");
    assert_eq!(rescue_telex_typo("nguoif").unwrap().replacement, "người");
    assert_eq!(rescue_telex_typo("cuaj").unwrap().replacement, "của");
    assert_eq!(rescue_telex_typo("ddwojt").unwrap().replacement, "đợt");

    let packless_dict = resolve_default_vi_syllables();
    for ambig in ["nuocs", "thuocs", "duocj", "luots", "truotj"] {
        assert_eq!(
            rescue_telex_typo_ranked_with_dict(
                ambig,
                LotusOptions::default(),
                &packless_dict,
                None,
                None
            ),
            None,
            "packless unweighted ambiguous 1-mark word {ambig:?} must stay untouched"
        );
    }

    // Bare toneless ASCII (names/unaccented words) and invalid `duonxg` stay untouched:
    for bare in [
        "duong", "Duong", "tien", "Tien", "nguyen", "Nguyen", "tuan", "moi", "duonxg",
    ] {
        assert_eq!(
            rescue_telex_typo(bare),
            None,
            "bare/non-restore word {bare:?} must stay untouched"
        );
    }
}

#[test]
fn test_rescue_dropped_n_before_trailing_g() {
    let r1 = rescue_telex_typo("nhuwg").expect("should rescue nhuwg -> nhưng");
    assert_eq!(r1.replacement, "nhưng");
    assert_eq!(r1.screen_chars, 5);
    assert_eq!(rescue_telex_typo("Nhuwg").unwrap().replacement, "Nhưng");

    let r2 = rescue_telex_typo("nhuwxg").expect("should rescue nhuwxg -> những");
    assert_eq!(r2.replacement, "những");
    assert_eq!(r2.screen_chars, 6);

    assert_eq!(rescue_telex_typo("duowg").unwrap().replacement, "dương");
    assert_eq!(rescue_telex_typo("hoafg").unwrap().replacement, "hoàng");
    assert_eq!(rescue_telex_typo("khoog").unwrap().replacement, "không");

    // Plain English `-g` words must never rescue:
    for eng in ["bag", "thing", "config", "frog", "dug", "blog"] {
        assert_eq!(
            rescue_telex_typo(eng),
            None,
            "English word {eng:?} must not rescue as dropped -ng"
        );
    }
}

#[test]
fn test_is_impossible_standalone_vi_syllable() {
    for impossible in ["ắ", "ằ", "ẳ", "ẵ", "ặ", "ấ", "ầ", "ẩ", "ẫ", "ậ", "chấ", "đẵ"] {
        assert!(
            is_impossible_standalone_vi_syllable(impossible),
            "{impossible:?} should be impossible standalone"
        );
    }
    for allowed in ["ă", "â", "đ", "kpă", "đi", "mã", "tét", "thí", "chấn", "đẵn"] {
        assert!(
            !is_impossible_standalone_vi_syllable(allowed),
            "{allowed:?} must NOT be treated as impossible standalone"
        );
    }
}

#[test]
fn test_interactive_backspace_telex_keys() {
    let bs = |raw: &str| backspace_telex_word(raw);
    let pre = |raw: &str| simulate_lotus_word(raw).preedit_before_break;

    // Preserve mark/tone keys on vowels when backspacing final consonant:
    let k1 = bs("vieetj");
    assert_eq!(k1, "vieej");
    assert_eq!(pre(&k1), "vịê");
    assert_eq!(simulate_lotus_word(&(k1 + "c")).committed_at_break, "việc");

    let k2 = bs("tieengs");
    assert_eq!(k2, "tieens");
    assert_eq!(pre(&k2), "tiến");
    let k3 = bs(&k2);
    assert_eq!(k3, "tiees");
    assert_eq!(pre(&k3), "tíê");
    let k4 = bs(&k3);
    assert_eq!(k4, "tis");
    assert_eq!(pre(&k4), "tí");
    assert_eq!(bs(&k4), "t");

    // Classic (non-modern) tone placement keeps tone on `ê`, so deleting `ê` leaves `"ti"`:
    let classic_opts = LotusOptions {
        modern_style: false,
        ..LotusOptions::default()
    };
    let dict = resolve_default_vi_syllables();
    let c1 = backspace_telex_keys("tieengs", classic_opts, &dict);
    assert_eq!(c1, "tieens");
    let c2 = backspace_telex_keys(&c1, classic_opts, &dict);
    assert_eq!(c2, "tiees");
    assert_eq!(
        simulate_lotus_word_with_dict(&c2, classic_opts, &dict).preedit_before_break,
        "tiế"
    );
    let c3 = backspace_telex_keys(&c2, classic_opts, &dict);
    assert_eq!(c3, "ti");

    // đ and 3x d undo:
    assert_eq!(bs("dd"), "");
    assert_eq!(bs("ddi"), "dd");
    assert_eq!(pre("dd"), "đ");
    assert_eq!(bs("ddd"), "d");

    // Double/triple undo & English passthrough fallback states:
    assert_eq!(bs("tieee"), "tie");
    assert_eq!(bs("issue"), "issu");
    assert_eq!(bs("iss"), "i");
    assert_eq!(bs("offf"), "off");
    assert_eq!(pre("off"), "of");

    // Uppercase + multi-mark diphthong:
    let v_bs = bs("Vieetj");
    assert_eq!(v_bs, "Vieej");
    assert_eq!(pre(&v_bs), "Vịê");
    assert_eq!(simulate_lotus_word(&(v_bs + "t")).committed_at_break, "Việt");

    let nu_bs = bs("nuwocs");
    assert_eq!(nu_bs, "nuwos");
    assert_eq!(simulate_lotus_word(&(nu_bs + "c")).committed_at_break, "nước");

    // Preserve `w + w -> w` raw escape when backspacing a trailing letter after `đ`:
    let ddww_bs = bs("ddwwa");
    assert_eq!(ddww_bs, "ddww");
    assert_eq!(pre(&ddww_bs), "đw");
}

#[test]
fn test_qu_and_gi_onset_glides_do_not_undo_telex_escapes() {
    assert_eq!(rescue_telex_typo("quass"), None);
    assert_eq!(rescue_telex_typo("giass"), None);
    assert_eq!(
        rescue_telex_typo("qquoocs").map(|r| r.replacement),
        Some("quốc".to_string())
    );
}

#[test]
fn test_single_candidate_enforces_vi_min_rescue_score() {
    use std::collections::BTreeMap;
    use crate::lexicon::{serialize_skdict_v3, PackHeader, PackLexicon, PackTier, SkdictV3Payload};

    // Synthetic VI pack with a single candidate `tiền` (`freq=40`, `score = 0.55*(40/255) - 0.10 = -0.0137 < 0.05`)
    // and context word `có` -> `tiền` bigram (`240`).
    let mut syls = vec!["có".to_string(), "tiền".to_string()];
    syls.sort();
    let i_co = syls.binary_search(&"có".to_string()).unwrap();
    let i_tien = syls.binary_search(&"tiền".to_string()).unwrap();

    let make_pack = |tien_freq: u8, bg_score: u8| -> PackLexicon {
        let mut freqs = vec![0u8; syls.len()];
        freqs[i_co] = 180;
        freqs[i_tien] = tien_freq;
        let mut bgs = BTreeMap::new();
        if bg_score > 0 {
            bgs.insert(((i_co as u32) << 16) | (i_tien as u32), bg_score);
        }
        let hdr = PackHeader {
            lang: "vi".to_string(),
            pack_version: [0, 4, 2],
            tier: PackTier::ImeBridge,
            variants: vec!["vi".to_string()],
            freq_slots: vec![0x01],
            default_variant_idx: 0,
            feature_flags: 0,
        };
        let bytes = serialize_skdict_v3(&SkdictV3Payload {
            header: &hdr,
            syllable_dict: &syls,
            syllable_freqs: &freqs,
            syllable_bigrams: &bgs,
            ..Default::default()
        });
        PackLexicon::from_owned_bytes(bytes).unwrap()
    };

    let low_pack = make_pack(40, 240);
    let dict = low_pack.syllable_dict();
    let opts = LotusOptions::default();

    // Single candidate below VI_MIN_RESCUE_SCORE must be rejected when no context lifts it:
    assert_eq!(
        rescue_telex_typo_ranked_with_dict("tienf", opts, dict, Some(&low_pack), None),
        None
    );

    // With strong bigram context (`có`), score exceeds VI_MIN_RESCUE_SCORE and succeeds:
    let with_ctx =
        rescue_telex_typo_ranked_with_dict("tienf", opts, dict, Some(&low_pack), Some("có"))
            .expect("context should lift single candidate above VI_MIN_RESCUE_SCORE");
    assert_eq!(with_ctx.replacement, "tiền");

    // Higher unigram frequency (`160`) clears VI_MIN_RESCUE_SCORE even without context:
    let high_pack = make_pack(160, 0);
    let cold_high = rescue_telex_typo_ranked_with_dict(
        "tienf",
        opts,
        high_pack.syllable_dict(),
        Some(&high_pack),
        None,
    )
    .expect("high-freq single candidate clears VI_MIN_RESCUE_SCORE");
    assert_eq!(cold_high.replacement, "tiền");
}

#[test]
fn f10_bracket_transform_disabled_values_and_env_cache() {
    assert!(!LotusOptions::from_fcitx5_conf_str("BracketTransform=0").bracket_transform);
    assert!(!LotusOptions::from_fcitx5_conf_str("BracketTransform=no").bracket_transform);
    assert!(LotusOptions::from_fcitx5_conf_str("BracketTransform=true").bracket_transform);

    let dir = std::env::temp_dir().join(format!("smartkey_f10_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let dict_path = dir.join("lotus.dict");
    std::fs::write(&dict_path, "an\n").unwrap();
    let first = cached_env_lotus_dict(&dict_path).unwrap();
    assert_eq!(first.iter().map(|s| s.as_ref()).collect::<Vec<_>>(), vec!["an"]);

    let hit = cached_env_lotus_dict(&dict_path).unwrap();
    assert!(Arc::ptr_eq(&first, &hit));

    std::fs::write(&dict_path, "an\nem\n").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(1050));
    let second = cached_env_lotus_dict(&dict_path).unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(
        second.iter().map(|s| s.as_ref()).collect::<Vec<_>>(),
        vec!["an", "em"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn test_vni_input_method_and_conf_parsing() {
    let opts = LotusOptions::from_fcitx5_conf_str("InputMethod=vni\n");
    assert_eq!(opts.input_method, ViInputMethod::Vni);
    let opts2 = LotusOptions::from_fcitx5_conf_str("InputMethod=2\n");
    assert_eq!(opts2.input_method, ViInputMethod::Vni);
    let opts_simple = LotusOptions::from_fcitx5_conf_str("InputMethod=simple_telex\n");
    assert_eq!(opts_simple.input_method, ViInputMethod::SimpleTelex);
    assert_eq!(
        simulate_lotus_word_with_options("vie65t", opts).committed_at_break,
        "việt"
    );
    assert_eq!(
        simulate_lotus_word_with_options("tie6ng1", opts).committed_at_break,
        "tiếng"
    );
    assert_eq!(
        simulate_lotus_word_with_options("d9u7o75c", opts).committed_at_break,
        "được"
    );
    assert_eq!(
        simulate_lotus_word_with_options("a81", opts).committed_at_break,
        "ắ"
    );
    assert_eq!(
        simulate_lotus_word_with_options("a10", opts).committed_at_break,
        "a"
    );
    assert_eq!(rescue_telex_typo_with_options("tieengss", opts), None);
    assert_eq!(
        simulate_lotus_word_with_options("window", opts).committed_at_break,
        "window"
    );
    assert_eq!(
        simulate_lotus_word_with_options("a66", opts).committed_at_break,
        "a6"
    );
    assert_eq!(
        simulate_lotus_word_with_options("d99", opts).committed_at_break,
        "d9"
    );
    let popped = backspace_telex_keys("vie6t5", opts, &[]);
    assert_eq!(popped, "vie65");
    assert_eq!(
        simulate_lotus_word_with_options(&popped, opts).preedit_before_break,
        "vịê"
    );
    assert_eq!(
        simulate_lotus_word_with_options(&(popped + "c"), opts).committed_at_break,
        "việc"
    );
    assert_eq!(
        simulate_lotus_word_with_options("w", opts_simple).committed_at_break,
        "w"
    );
    assert_eq!(
        simulate_lotus_word_with_options("aw", opts_simple).committed_at_break,
        "ă"
    );
}
