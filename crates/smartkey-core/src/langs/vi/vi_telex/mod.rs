mod compose;
mod dict;
mod rescue;

pub use crate::kernel::casing::project_shorthand_case;
pub use compose::{
    has_any_vietnamese_rune, is_impossible_standalone_vi_syllable, is_vietnamese_rune,
    simulate_lotus_word, simulate_lotus_word_with_dict, simulate_lotus_word_with_options,
    LotusOptions, LotusSimulation, ViInputMethod, W2uMode,
};
pub use dict::{
    diff_syllable_sets, has_dict_prefix_in, has_vietnamese_dict_prefix, is_dict_word_in,
    is_vietnamese_dict_word, is_vietnamese_slang_word, load_lotus_dict_from_path,
    lookup_vietnamese_shorthand, resolve_lotus_dict_path,
};
pub use rescue::{
    backspace_telex_keys, backspace_telex_word, rescue_telex_typo, rescue_telex_typo_ranked_with_dict,
    rescue_telex_typo_with_dict, rescue_telex_typo_with_options, TelexRescue, VI_MIN_RESCUE_SCORE,
    VI_RESCUE_MARGIN,
};
pub(crate) use rescue::has_vietnamese_mark;

#[cfg(test)]
mod tests;
