use std::collections::BTreeSet;
use std::io;

use smartkey_core::{
    normalize_program_id, AppProfile, ConfidenceTier, DiagnosticEvent, LangId,
    LoggedDiagnosticRecord, MatchKind, RuleOrigin, RuleStore, UndoResolution,
};

use super::labels::{kind_label, manual_outcome_label, profile_label};
use super::types::{
    ActionItem, ActivityRow, ChangeEntry, ChangeKind, RowAction, RuleEntry, RuleKind, StoreOp,
    Tone,
};

impl StoreOp {
    /// Applies the op and returns an inverse `StoreOp` when the change can be undone.
    pub fn apply(&self, store: &mut RuleStore) -> Result<Option<StoreOp>, String> {
        let e = |err: io::Error| err.to_string();
        Ok(match self {
            Self::AddWord { lang, word } => {
                store.reload_if_modified();
                let lower = word.to_lowercase();
                let stat_key = RuleStore::stat_key_word(lang.as_str(), &lower);
                let prev_stat = store.state().rule_stats.get(&stat_key).cloned();
                let prev_canon = store
                    .lookup_explicit_personal_canonical(lang, &lower)
                    .map(str::to_string);
                if store.add_user_personal_word(lang, word).map_err(e)? {
                    if let Some(old) = prev_canon.filter(|old| old != word) {
                        Some(Self::Batch(vec![
                            Self::RemoveWord {
                                lang: lang.clone(),
                                word: lower,
                                canonical: word.clone(),
                            },
                            Self::AddWord {
                                lang: lang.clone(),
                                word: old,
                            },
                            Self::RestoreRuleStat {
                                stat_key,
                                stat: prev_stat,
                            },
                        ]))
                    } else {
                        Some(Self::RemoveWord {
                            lang: lang.clone(),
                            word: lower,
                            canonical: word.clone(),
                        })
                    }
                } else {
                    None
                }
            }
            Self::RemoveWord {
                lang,
                word,
                canonical,
            } => store
                .remove_user_personal_word(lang, word)
                .map_err(e)?
                .then(|| Self::AddWord {
                    lang: lang.clone(),
                    word: canonical.clone(),
                }),
            Self::SetFix { lang, typed, fixed } => {
                store.reload_if_modified();
                let stat_key =
                    RuleStore::stat_key_fix(lang.as_str(), &typed.trim().to_lowercase());
                let prev_stat = store.state().rule_stats.get(&stat_key).cloned();
                match store.set_user_correction(lang, typed, fixed).map_err(e)? {
                    Some(prev) if prev == *fixed => None,
                    Some(prev) => {
                        let inv = Self::SetFix {
                            lang: lang.clone(),
                            typed: typed.clone(),
                            fixed: prev,
                        };
                        Some(Self::Batch(vec![
                            inv,
                            Self::RestoreRuleStat {
                                stat_key,
                                stat: prev_stat,
                            },
                        ]))
                    }
                    None => Some(Self::RemoveFix {
                        lang: lang.clone(),
                        typed: typed.clone(),
                        fixed: fixed.clone(),
                    }),
                }
            }
            Self::RemoveFix { lang, typed, fixed } => store
                .remove_correction(lang, typed)
                .map_err(e)?
                .then(|| Self::SetFix {
                    lang: lang.clone(),
                    typed: typed.clone(),
                    fixed: fixed.clone(),
                }),
            Self::SetContext { prev, typed, fixed } => {
                store.reload_if_modified();
                let stat_key = RuleStore::stat_key_ctx(
                    &prev.trim().to_lowercase(),
                    &typed.trim().to_lowercase(),
                );
                let prev_stat = store.state().rule_stats.get(&stat_key).cloned();
                match store
                    .set_user_context_correction(prev, typed, fixed)
                    .map_err(e)?
                {
                    Some(old) if old == *fixed => None,
                    Some(old) => {
                        let inv = Self::SetContext {
                            prev: prev.clone(),
                            typed: typed.clone(),
                            fixed: old,
                        };
                        Some(Self::Batch(vec![
                            inv,
                            Self::RestoreRuleStat {
                                stat_key,
                                stat: prev_stat,
                            },
                        ]))
                    }
                    None => Some(Self::RemoveContext {
                        prev: prev.clone(),
                        typed: typed.clone(),
                        fixed: fixed.clone(),
                    }),
                }
            }
            Self::RemoveContext { prev, typed, fixed } => store
                .remove_context_correction(prev, typed)
                .map_err(e)?
                .then(|| Self::SetContext {
                    prev: prev.clone(),
                    typed: typed.clone(),
                    fixed: fixed.clone(),
                }),
            Self::SetSnippet { trigger, expansion } => {
                store.reload_if_modified();
                match store.set_snippet(trigger, expansion).map_err(e)? {
                    Some(old) if old == *expansion => None,
                    Some(old) => Some(Self::SetSnippet {
                        trigger: trigger.clone(),
                        expansion: old,
                    }),
                    None => Some(Self::RemoveSnippet {
                        trigger: trigger.clone(),
                        expansion: expansion.clone(),
                    }),
                }
            }
            Self::RemoveSnippet { trigger, expansion } => store
                .remove_snippet(trigger)
                .map_err(e)?
                .then(|| Self::SetSnippet {
                    trigger: trigger.clone(),
                    expansion: expansion.clone(),
                }),
            Self::AddBlock { typed, rejected } => {
                let typed_l = typed.trim().to_lowercase();
                let rejected_l = rejected.trim().to_lowercase();
                store.reload_if_modified();
                let blk_stat_key = RuleStore::stat_key_block(&typed_l, &rejected_l);
                let prev_blk_stat = store.state().rule_stats.get(&blk_stat_key).cloned();

                let mut saved_fixes = Vec::new();
                if let Some(t) = store.compiled().corrections.get(&typed_l).filter(|t| {
                    t.eq_ignore_ascii_case(&rejected_l) || t.to_lowercase() == rejected_l
                }) {
                    let sk = RuleStore::stat_key_fix("en", &typed_l);
                    saved_fixes.push((
                        "en".to_string(),
                        t.clone(),
                        store.state().rule_stats.get(&sk).cloned(),
                    ));
                }
                for (lang_key, map) in &store.compiled().lang_corrections {
                    if let Some(t) = map
                        .get(&typed_l)
                        .filter(|t| t.to_lowercase() == rejected_l)
                    {
                        let sk = RuleStore::stat_key_fix(lang_key, &typed_l);
                        saved_fixes.push((
                            lang_key.clone(),
                            t.clone(),
                            store.state().rule_stats.get(&sk).cloned(),
                        ));
                    }
                }
                let mut saved_ctxs = Vec::new();
                for ((prev, orig), target) in &store.compiled().context_corrections {
                    if orig == &typed_l && target.to_lowercase() == rejected_l {
                        let sk = RuleStore::stat_key_ctx(prev, &typed_l);
                        saved_ctxs.push((
                            prev.clone(),
                            target.clone(),
                            store.state().rule_stats.get(&sk).cloned(),
                        ));
                    }
                }
                let pair_suffix = format!(":{typed_l}->{rejected_l}");
                let ctx_suffix = format!("|{typed_l}->{rejected_l}");
                let corr_keys: Vec<String> = store
                    .state()
                    .staged_corrections
                    .keys()
                    .filter(|k| k.ends_with(&pair_suffix))
                    .cloned()
                    .collect();
                let ctx_keys: Vec<String> = store
                    .state()
                    .staged_context
                    .keys()
                    .filter(|k| k.ends_with(&ctx_suffix))
                    .cloned()
                    .collect();
                let mut saved_staged = Vec::new();
                for k in corr_keys {
                    if let Some(snap) = store.snapshot_staged_entry("fix", &k) {
                        saved_staged.push(("fix".to_string(), k, snap));
                    }
                }
                for k in ctx_keys {
                    if let Some(snap) = store.snapshot_staged_entry("context", &k) {
                        saved_staged.push(("context".to_string(), k, snap));
                    }
                }

                let deleted_any = !saved_fixes.is_empty()
                    || !saved_ctxs.is_empty()
                    || !saved_staged.is_empty();
                let added = store.add_user_blocklist_pair(typed, rejected).map_err(e)?;
                if !added && !deleted_any {
                    None
                } else {
                    let mut inv = Vec::new();
                    if added {
                        inv.push(Self::RemoveBlock {
                            typed: typed_l.clone(),
                            rejected: rejected_l.clone(),
                        });
                    } else {
                        inv.push(Self::RestoreRuleStat {
                            stat_key: blk_stat_key,
                            stat: prev_blk_stat,
                        });
                    }
                    for (lang_id, target, prev_stat) in saved_fixes {
                        let sk = RuleStore::stat_key_fix(&lang_id, &typed_l);
                        inv.push(Self::SetFix {
                            lang: LangId(lang_id),
                            typed: typed_l.clone(),
                            fixed: target,
                        });
                        inv.push(Self::RestoreRuleStat {
                            stat_key: sk,
                            stat: prev_stat,
                        });
                    }
                    for (prev, target, prev_stat) in saved_ctxs {
                        let sk = RuleStore::stat_key_ctx(&prev, &typed_l);
                        inv.push(Self::SetContext {
                            prev,
                            typed: typed_l.clone(),
                            fixed: target,
                        });
                        inv.push(Self::RestoreRuleStat {
                            stat_key: sk,
                            stat: prev_stat,
                        });
                    }
                    for (queue, key, snapshot) in saved_staged {
                        inv.push(Self::RestoreStaged {
                            queue,
                            key,
                            snapshot,
                        });
                    }
                    Some(if inv.len() == 1 {
                        inv.pop().unwrap()
                    } else {
                        Self::Batch(inv)
                    })
                }
            }
            Self::RemoveBlock { typed, rejected } => store
                .remove_blocklist_pair(typed, rejected)
                .map_err(e)?
                .then(|| Self::AddBlock {
                    typed: typed.clone(),
                    rejected: rejected.clone(),
                }),
            Self::AddPassthrough { raw } => store
                .add_user_telex_passthrough(raw)
                .map_err(e)?
                .then(|| Self::RemovePassthrough {
                    raw: raw.to_lowercase(),
                }),
            Self::RemovePassthrough { raw } => store
                .remove_telex_passthrough(raw)
                .map_err(e)?
                .then(|| Self::AddPassthrough { raw: raw.clone() }),
            Self::SetSetting { key, value } => {
                store.reload_if_modified();
                let before = store.get_setting(key);
                let (canon, saved) = store.set_setting(key, value).map_err(e)?;
                match before {
                    Some(old) if old != saved => Some(Self::SetSetting {
                        key: canon.to_string(),
                        value: old,
                    }),
                    _ => None,
                }
            }
            Self::SetAppProfile { app, profile } => {
                store.reload_if_modified();
                let norm_app = normalize_program_id(app);
                let prev_entries = store
                    .compiled()
                    .app_profiles
                    .matching_override_entries(app);
                let already_exact = match profile {
                    None => prev_entries.is_empty(),
                    Some(p) => {
                        prev_entries.len() == 1
                            && prev_entries[0].0 == *p
                            && prev_entries[0].1 == norm_app
                    }
                };
                if already_exact {
                    return Ok(None);
                }
                let mut removed = Vec::new();
                for (old_p, old_entry) in prev_entries {
                    match store.remove_app_profile_override(Some(old_p), &old_entry) {
                        Ok(true) => removed.push((old_p, old_entry)),
                        Ok(false) => {}
                        Err(err) => {
                            for (rb_p, rb_entry) in removed.into_iter().rev() {
                                let _ = store.add_app_profile_override(rb_p, &rb_entry);
                            }
                            return Err(e(err));
                        }
                    }
                }
                if let Some(p) = profile {
                    if let Err(err) = store.add_app_profile_override(*p, app) {
                        for (rb_p, rb_entry) in removed.into_iter().rev() {
                            let _ = store.add_app_profile_override(rb_p, &rb_entry);
                        }
                        return Err(e(err));
                    }
                }
                let mut inv = Vec::new();
                if profile.is_some() && !removed.iter().any(|(_, entry)| entry == &norm_app) {
                    inv.push(Self::SetAppProfile {
                        app: norm_app,
                        profile: None,
                    });
                }
                for (old_p, old_entry) in removed {
                    inv.push(Self::SetAppProfile {
                        app: old_entry,
                        profile: Some(old_p),
                    });
                }
                if inv.is_empty() {
                    None
                } else if inv.len() == 1 {
                    Some(inv.pop().unwrap())
                } else {
                    Some(Self::Batch(inv))
                }
            }
            Self::KeepRule { stat_key, inner } => {
                store.reload_if_modified();
                let prev_stat = stat_key
                    .as_ref()
                    .and_then(|k| store.state().rule_stats.get(k).cloned());
                let inner_inv = inner.apply(store)?;
                match (stat_key, inner_inv) {
                    (Some(k), Some(inv)) => Some(Self::Batch(vec![
                        Self::RestoreRuleStat {
                            stat_key: k.clone(),
                            stat: prev_stat,
                        },
                        inv,
                    ])),
                    (Some(k), None) => Some(Self::RestoreRuleStat {
                        stat_key: k.clone(),
                        stat: prev_stat,
                    }),
                    (None, inv) => inv,
                }
            }
            Self::DeleteRule { stat_key, inner } => {
                store.reload_if_modified();
                let prev_stat = stat_key
                    .as_ref()
                    .and_then(|k| store.state().rule_stats.get(k).cloned());
                let Some(inner_inv) = inner.apply(store)? else {
                    return Ok(None);
                };
                match stat_key {
                    Some(k) => Some(Self::Batch(vec![
                        inner_inv,
                        Self::RestoreRuleStat {
                            stat_key: k.clone(),
                            stat: prev_stat,
                        },
                    ])),
                    None => Some(inner_inv),
                }
            }
            Self::RestoreRuleStat { stat_key, stat } => {
                let prev = store
                    .restore_rule_stat(stat_key, stat.clone())
                    .map_err(e)?;
                Some(Self::RestoreRuleStat {
                    stat_key: stat_key.clone(),
                    stat: prev,
                })
            }
            Self::PromoteStaged {
                queue,
                key,
                canonical,
            } => {
                store.reload_if_modified();
                let add_op = staged_to_add_op(queue, key, canonical.as_deref())?;
                let mut snapshot = store.snapshot_staged_entry(queue, key);
                if let Some(ref mut snap) = snapshot {
                    if snap.canonical.is_none() {
                        snap.canonical = canonical.clone();
                    }
                }
                let mut inv = Vec::new();
                if let Some(op_inv) = add_op.apply(store)? {
                    inv.push(op_inv);
                }
                let dismissed = match store.dismiss_staged_entry(queue, key) {
                    Ok(d) => d,
                    Err(err) => {
                        for rb in inv.into_iter().rev() {
                            let _ = rb.apply(store);
                        }
                        return Err(e(err));
                    }
                };
                if dismissed {
                    if let Some(snapshot) = snapshot {
                        inv.push(Self::RestoreStaged {
                            queue: queue.clone(),
                            key: key.clone(),
                            snapshot,
                        });
                    }
                }
                inv.reverse();
                if inv.is_empty() {
                    None
                } else {
                    Some(Self::Batch(inv))
                }
            }
            Self::DismissStaged { queue, key } => {
                store.reload_if_modified();
                let snapshot = store.snapshot_staged_entry(queue, key);
                let dismissed = store.dismiss_staged_entry(queue, key).map_err(e)?;
                if dismissed {
                    snapshot.map(|snapshot| Self::RestoreStaged {
                        queue: queue.clone(),
                        key: key.clone(),
                        snapshot,
                    })
                } else {
                    None
                }
            }
            Self::RestoreStaged {
                queue,
                key,
                snapshot,
            } => {
                if store
                    .restore_staged_entry(queue, key, snapshot)
                    .map_err(e)?
                {
                    Some(Self::DismissStaged {
                        queue: queue.clone(),
                        key: key.clone(),
                    })
                } else {
                    None
                }
            }
            Self::Batch(ops) => {
                let mut inv = Vec::new();
                for op in ops {
                    match op.apply(store) {
                        Ok(Some(back)) => inv.push(back),
                        Ok(None) => {}
                        Err(err) => {
                            for rollback_op in inv.into_iter().rev() {
                                let _ = rollback_op.apply(store);
                            }
                            return Err(err);
                        }
                    }
                }
                inv.reverse();
                if inv.is_empty() {
                    None
                } else {
                    Some(Self::Batch(inv))
                }
            }
        })
    }
}

fn staged_to_add_op(queue: &str, key: &str, canonical: Option<&str>) -> Result<StoreOp, String> {
    match queue {
        "fix" => {
            let (lang, pair) = key
                .split_once(':')
                .ok_or_else(|| format!("Malformed staged fix '{key}'"))?;
            let (typed, fixed) = pair
                .split_once("->")
                .ok_or_else(|| format!("Malformed staged fix '{key}'"))?;
            Ok(StoreOp::SetFix {
                lang: LangId(lang.to_string()),
                typed: typed.to_string(),
                fixed: fixed.to_string(),
            })
        }
        "case_fix" => {
            let rest = key.strip_prefix("case:").unwrap_or(key);
            let (lang, word) = rest
                .split_once(':')
                .ok_or_else(|| format!("Malformed staged word '{key}'"))?;
            Ok(StoreOp::AddWord {
                lang: LangId(lang.to_string()),
                word: canonical.unwrap_or(word).to_string(),
            })
        }
        "case_upgrade" => {
            let rest = key.strip_prefix("case_upgrade:").unwrap_or(key);
            let (lang, word) = rest
                .split_once(':')
                .ok_or_else(|| format!("Malformed staged word '{key}'"))?;
            Ok(StoreOp::AddWord {
                lang: LangId(lang.to_string()),
                word: canonical.unwrap_or(word).to_string(),
            })
        }
        "context" => {
            let (lhs, fixed) = key
                .split_once("->")
                .ok_or_else(|| format!("Malformed staged fix '{key}'"))?;
            let (prev, typed) = lhs
                .split_once('|')
                .ok_or_else(|| format!("Malformed staged fix '{key}'"))?;
            Ok(StoreOp::SetContext {
                prev: prev.to_string(),
                typed: typed.to_string(),
                fixed: fixed.to_string(),
            })
        }
        "untouched_word" => {
            let (lang, word) = key
                .split_once(':')
                .ok_or_else(|| format!("Malformed staged word '{key}'"))?;
            Ok(StoreOp::AddWord {
                lang: LangId(lang.to_string()),
                word: canonical.unwrap_or(word).to_string(),
            })
        }
        "telex_passthrough" => Ok(StoreOp::AddPassthrough {
            raw: key.to_string(),
        }),
        other => Err(format!(
            "SmartKey can't learn '{other}' entries early; remove it instead"
        )),
    }
}

impl RuleEntry {
    pub fn delete_op(&self) -> StoreOp {
        let inner = match self.kind {
            RuleKind::Fix => StoreOp::RemoveFix {
                lang: self.lang.clone(),
                typed: self.a.clone(),
                fixed: self.b.clone(),
            },
            RuleKind::Context => StoreOp::RemoveContext {
                prev: self.prev.clone(),
                typed: self.a.clone(),
                fixed: self.b.clone(),
            },
            RuleKind::Snippet => StoreOp::RemoveSnippet {
                trigger: self.a.clone(),
                expansion: self.b.clone(),
            },
            RuleKind::Word => StoreOp::RemoveWord {
                lang: self.lang.clone(),
                word: self.a.clone(),
                canonical: self.b.clone(),
            },
            RuleKind::Block => StoreOp::RemoveBlock {
                typed: self.a.clone(),
                rejected: self.b.clone(),
            },
            RuleKind::Passthrough => StoreOp::RemovePassthrough {
                raw: self.a.clone(),
            },
        };
        StoreOp::DeleteRule {
            stat_key: self.stat_key.clone(),
            inner: Box::new(inner),
        }
    }

    pub fn keep_op(&self) -> StoreOp {
        let inner = match self.kind {
            RuleKind::Fix => StoreOp::SetFix {
                lang: self.lang.clone(),
                typed: self.a.clone(),
                fixed: self.b.clone(),
            },
            RuleKind::Context => StoreOp::SetContext {
                prev: self.prev.clone(),
                typed: self.a.clone(),
                fixed: self.b.clone(),
            },
            RuleKind::Snippet => StoreOp::SetSnippet {
                trigger: self.a.clone(),
                expansion: self.b.clone(),
            },
            RuleKind::Word => StoreOp::AddWord {
                lang: self.lang.clone(),
                word: self.b.clone(),
            },
            RuleKind::Block => StoreOp::AddBlock {
                typed: self.a.clone(),
                rejected: self.b.clone(),
            },
            RuleKind::Passthrough => StoreOp::AddPassthrough {
                raw: self.a.clone(),
            },
        };
        StoreOp::KeepRule {
            stat_key: self.stat_key.clone(),
            inner: Box::new(inner),
        }
    }

    pub fn title(&self) -> String {
        let base = self.item_label();
        if self.lang.as_str() != "en" && matches!(self.kind, RuleKind::Fix | RuleKind::Word) {
            format!("{base}  ({})", self.lang.as_str())
        } else {
            base
        }
    }

    pub fn item_label(&self) -> String {
        match self.kind {
            RuleKind::Fix | RuleKind::Block | RuleKind::Snippet => {
                format!("{} → {}", self.a, self.b)
            }
            RuleKind::Context => format!("{} {} → {}", self.prev, self.a, self.b),
            RuleKind::Word => self.b.clone(),
            RuleKind::Passthrough => self.a.clone(),
        }
    }

    pub fn type_badge(&self) -> String {
        match self.kind {
            RuleKind::Word => format!("Word ({})", self.lang.as_str()),
            RuleKind::Fix => format!("Typo fix ({})", self.lang.as_str()),
            RuleKind::Context => "Phrase fix".to_string(),
            RuleKind::Snippet => "Snippet".to_string(),
            RuleKind::Block => "Never-fix block".to_string(),
            RuleKind::Passthrough => "Telex keep (vi)".to_string(),
        }
    }

    pub fn kind_noun(&self) -> &'static str {
        match self.kind {
            RuleKind::Word => "Word",
            RuleKind::Fix => "Fix",
            RuleKind::Context => "Phrase fix",
            RuleKind::Snippet => "Snippet",
            RuleKind::Block => "Block",
            RuleKind::Passthrough => "Telex keep",
        }
    }

    pub fn added_by(&self) -> &'static str {
        if self.pinned {
            return "you (pinned)";
        }
        match self.origin {
            None => "rules.toml",
            Some(RuleOrigin::Manual) => "you",
            Some(RuleOrigin::ManualFix2x) => "learned: fixed 2×",
            Some(RuleOrigin::UndoReject) => "learned: undo",
            Some(RuleOrigin::Untouched3x) => "learned: typed 3×",
        }
    }

    pub fn source_text(&self) -> &'static str {
        if self.pinned {
            return "Pinned manually";
        }
        match self.origin {
            None => "Edited by hand in rules.toml",
            Some(RuleOrigin::Manual) => "Added by you",
            Some(RuleOrigin::ManualFix2x) => "Fixed by hand 2× (graduated)",
            Some(RuleOrigin::UndoReject) => "Blocked after Backspace undo",
            Some(RuleOrigin::Untouched3x) => "Typed 3× without fixing",
        }
    }

    pub fn learned_detail(&self) -> String {
        let how = match self.origin {
            Some(RuleOrigin::ManualFix2x) => "learned from your edits",
            Some(RuleOrigin::UndoReject) => "blocked when you undid it",
            Some(RuleOrigin::Untouched3x) => "typed 3× unfixed",
            _ => "in rules.toml",
        };
        let mut parts = vec![how.to_string()];
        if self.kind != RuleKind::Block {
            parts.push(if self.hits == 0 {
                "never used since".to_string()
            } else {
                format!("used {}×", self.hits)
            });
        }
        if self.strikes > 0 {
            parts.push(format!("undone {}×", self.strikes));
        }
        parts.join(" · ")
    }

    pub fn problem_diagnosis(&self) -> String {
        if self.strikes >= 2 {
            let total = self.hits.saturating_add(self.strikes);
            let pct = (u64::from(self.strikes) * 100) / u64::from(total.max(1));
            return format!("Undone {} of {} uses ({}%)", self.strikes, total, pct);
        }
        if self.strikes == 1 {
            return "Undone once after firing".to_string();
        }
        if self.kind == RuleKind::Block {
            return "Auto-blocked after you undid this correction".to_string();
        }
        if self.kind == RuleKind::Word
            && self.lang.as_str() == "vi"
            && self.a.is_ascii()
            && self.hits == 0
        {
            return "Saved in Vietnamese (vi) despite ASCII letters · never used since (0×)"
                .to_string();
        }
        if self.kind == RuleKind::Word && self.hits == 0 {
            return "Saved automatically after 3 untouched uses · never used since (0×)"
                .to_string();
        }
        if self.origin == Some(RuleOrigin::ManualFix2x) && self.hits < 3 {
            return format!(
                "Learned automatically after 2 fixes · low usage ({}×)",
                self.hits
            );
        }
        "Waiting for confirmation".to_string()
    }

    pub fn keep_effect(&self) -> String {
        match self.kind {
            RuleKind::Word => format!("Stays in {} dictionary", self.lang.as_str()),
            RuleKind::Block => "Block permanently".to_string(),
            RuleKind::Fix | RuleKind::Context => "Save permanent fix".to_string(),
            RuleKind::Passthrough => "Keep raw in Telex".to_string(),
            RuleKind::Snippet => "Keep snippet".to_string(),
        }
    }

    pub fn remove_effect(&self) -> String {
        match self.kind {
            RuleKind::Word => "Delete; allow auto-fix".to_string(),
            RuleKind::Block => "Unblock; allow again".to_string(),
            RuleKind::Fix | RuleKind::Context => "Delete; stop fixing".to_string(),
            RuleKind::Passthrough => "Stop Telex exception".to_string(),
            RuleKind::Snippet => "Delete snippet".to_string(),
        }
    }

    pub fn warning_tag(&self) -> Option<&'static str> {
        if self.strikes >= 2 {
            Some("often undone")
        } else if self.kind == RuleKind::Word && self.lang.as_str() == "vi" && self.a.is_ascii() {
            Some("ASCII in vi")
        } else {
            None
        }
    }

    pub fn tokens(&self) -> [&str; 2] {
        [self.a.as_str(), self.b.as_str()]
    }
}

pub fn collect_seen_apps(records: &[LoggedDiagnosticRecord], tokens: &[&str]) -> Vec<String> {
    let mut apps = Vec::new();
    for r in records.iter().rev() {
        let Some(app) = r.app.as_deref().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let hit = match &r.event {
            DiagnosticEvent::AutocorrectApplied { typed, applied, .. } => {
                tokens_match(tokens, typed, Some(applied))
            }
            DiagnosticEvent::BackspaceUndo {
                typed, rejected, ..
            } => tokens_match(tokens, typed, Some(rejected)),
            DiagnosticEvent::ManualBackspaceFix { orig, fixed, .. } => {
                tokens_match(tokens, orig, Some(fixed))
            }
            DiagnosticEvent::UnfixedUnknown { word, .. }
            | DiagnosticEvent::WordUnchanged { word, .. }
            | DiagnosticEvent::RealWordDeclined { word, .. } => tokens_match(tokens, word, None),
            DiagnosticEvent::RuleLearned { rule, .. } => tokens
                .iter()
                .any(|t| !t.is_empty() && rule.eq_ignore_ascii_case(t)),
            _ => false,
        };
        if hit && !apps.iter().any(|existing| existing == app) {
            apps.push(app.to_string());
            if apps.len() >= 4 {
                break;
            }
        }
    }
    apps
}

fn tokens_match(tokens: &[&str], a: &str, b: Option<&str>) -> bool {
    tokens.iter().any(|t| {
        !t.is_empty()
            && (t.eq_ignore_ascii_case(a) || b.is_some_and(|other| t.eq_ignore_ascii_case(other)))
    })
}

pub fn humanize_rule(rule: &str) -> String {
    if let Some(w) = rule.strip_prefix("personal_dict:") {
        format!("new word \"{w}\"")
    } else if let Some(w) = rule.strip_prefix("telex_passthrough:") {
        format!("Telex keeps \"{w}\"")
    } else if let Some(pair) = rule.strip_prefix("block:") {
        format!("never {}", pair.replace("->", " → "))
    } else {
        rule.replace("->", " → ")
    }
}

/// Builds normalized lookup keys for active rules, adding `word_cased:<lang>:<lower>` when a
/// personal-dict entry already holds canonical uppercase so pending case upgrades remain visible.
pub fn build_active_rule_keys(rules: &[RuleEntry]) -> BTreeSet<String> {
    let mut active = BTreeSet::new();
    for r in rules {
        match r.kind {
            RuleKind::Fix => {
                active.insert(format!(
                    "fix:{}:{}->{}",
                    r.lang.as_str(),
                    r.a,
                    r.b.to_lowercase()
                ));
            }
            RuleKind::Context => {
                active.insert(format!("ctx:{}|{}->{}", r.prev, r.a, r.b.to_lowercase()));
            }
            RuleKind::Word => {
                active.insert(format!("word:{}:{}", r.lang.as_str(), r.a));
                if r.b.chars().any(char::is_uppercase) {
                    active.insert(format!("word_cased:{}:{}", r.lang.as_str(), r.a));
                }
            }
            RuleKind::Passthrough => {
                active.insert(format!("pt:{}", r.a));
            }
            _ => {}
        }
    }
    active
}

/// Staging counters keep ticking after a rule graduates; hide ones that are already active rules.
pub fn staged_already_active(queue: &str, key: &str, active: &BTreeSet<String>) -> bool {
    let probe = match queue {
        "fix" => key.split_once("->").and_then(|(lhs, rhs)| {
            lhs.split_once(':').map(|(lang, typed)| {
                format!(
                    "fix:{lang}:{}->{}",
                    typed.to_lowercase(),
                    rhs.to_lowercase()
                )
            })
        }),
        "context" => key
            .split_once("->")
            .map(|(lhs, rhs)| format!("ctx:{}->{}", lhs.to_lowercase(), rhs.to_lowercase())),
        "untouched_word" => key
            .split_once(':')
            .map(|(lang, w)| format!("word:{lang}:{}", w.to_lowercase())),
        "case_fix" => key
            .strip_prefix("case:")
            .and_then(|r| r.split_once(':'))
            .map(|(lang, w)| format!("word_cased:{lang}:{}", w.to_lowercase())),
        "case_upgrade" => key
            .strip_prefix("case_upgrade:")
            .and_then(|r| r.split_once(':'))
            .map(|(lang, w)| format!("word_cased:{lang}:{}", w.to_lowercase())),
        "telex_passthrough" => Some(format!("pt:{key}")),
        _ => None,
    };
    probe.is_some_and(|p| active.contains(&p))
}

pub struct StagedViewMeta {
    pub type_badge: String,
    pub kind_noun: &'static str,
    pub title: String,
    pub item_label: String,
    pub lang: String,
    pub problem: String,
    pub source: String,
    pub detail: String,
    pub keep_effect: String,
    pub remove_effect: String,
    pub tokens: Vec<String>,
}

pub fn describe_staged_rich(
    queue: &str,
    key: &str,
    canonical: Option<&str>,
    count: u32,
    threshold: u32,
) -> Option<StagedViewMeta> {
    let progress = if count >= threshold {
        format!("{count}× (not learned yet)")
    } else {
        format!("{count} of {threshold} times")
    };
    match queue {
        "fix" => {
            let (lang, pair) = key.split_once(':')?;
            let (typed, fixed) = pair.split_once("->")?;
            let item_label = format!("{typed} → {fixed}");
            let title = if lang == "en" {
                item_label.clone()
            } else {
                format!("{item_label}  ({lang})")
            };
            Some(StagedViewMeta {
                type_badge: format!("Pending fix ({lang})"),
                kind_noun: "Fix",
                title,
                item_label: item_label.clone(),
                lang: lang.to_string(),
                problem: if count >= threshold {
                    format!("Corrected by hand {count}× without auto-graduating yet")
                } else {
                    format!("Corrected by hand {count} of {threshold} times")
                },
                source: format!("Staging counter ({count}/{threshold})"),
                detail: format!("you fixed this {progress}"),
                keep_effect: format!("Learn into {lang} fixes"),
                remove_effect: "Reset staged count".to_string(),
                tokens: vec![typed.to_string(), fixed.to_string()],
            })
        }
        "context" => {
            let (lhs, fixed) = key.split_once("->")?;
            let (prev, typed) = lhs.split_once('|')?;
            let item_label = format!("{prev} {typed} → {fixed}");
            Some(StagedViewMeta {
                type_badge: "Pending phrase fix".to_string(),
                kind_noun: "Phrase",
                title: item_label.clone(),
                item_label: item_label.clone(),
                lang: "en".to_string(),
                problem: format!(
                    "Corrected in phrase \"{prev} {typed}\" {count} of {threshold} times"
                ),
                source: format!("Staging counter ({count}/{threshold})"),
                detail: format!("you fixed this {progress}"),
                keep_effect: "Learn phrase fix now".to_string(),
                remove_effect: "Reset staged count".to_string(),
                tokens: vec![typed.to_string(), fixed.to_string()],
            })
        }
        "untouched_word" => {
            let (lang, word) = key.split_once(':')?;
            let shown = canonical.unwrap_or(word);
            let title = if lang == "en" {
                shown.to_string()
            } else {
                format!("{shown}  ({lang})")
            };
            Some(StagedViewMeta {
                type_badge: format!("Pending word ({lang})"),
                kind_noun: "Word",
                title,
                item_label: shown.to_string(),
                lang: lang.to_string(),
                problem: format!("Typed {count} of {threshold} times without fixing"),
                source: format!("Staging counter ({count}/{threshold})"),
                detail: format!("typed {progress} without fixing"),
                keep_effect: format!("Add to {lang} dictionary"),
                remove_effect: "Forget staged count".to_string(),
                tokens: vec![word.to_string(), shown.to_string()],
            })
        }
        "case_fix" | "case_upgrade" => {
            let rest = key
                .strip_prefix("case:")
                .or_else(|| key.strip_prefix("case_upgrade:"))?;
            let (lang, word) = rest.split_once(':')?;
            let shown = canonical.unwrap_or(word);
            Some(StagedViewMeta {
                type_badge: format!("Pending casing ({lang})"),
                kind_noun: "Word",
                title: shown.to_string(),
                item_label: shown.to_string(),
                lang: lang.to_string(),
                problem: format!("Capitalisation adjusted {count} of {threshold} times"),
                source: format!("Staging counter ({count}/{threshold})"),
                detail: format!("capitalisation fixed {progress}"),
                keep_effect: format!("Add to {lang} dictionary"),
                remove_effect: "Forget staged count".to_string(),
                tokens: vec![word.to_string(), shown.to_string()],
            })
        }
        "telex_passthrough" => {
            let sim = smartkey_core::simulate_lotus_word(key);
            let problem = if sim.is_composed_vietnamese {
                format!(
                    "Kept as raw ASCII {count}× in Telex (collides with Vietnamese \"{}\")",
                    sim.committed_at_break
                )
            } else {
                format!("Kept as raw ASCII {count}× in Telex")
            };
            Some(StagedViewMeta {
                type_badge: "Pending Telex keep (vi)".to_string(),
                kind_noun: "Telex",
                title: key.to_string(),
                item_label: key.to_string(),
                lang: "vi".to_string(),
                problem,
                source: format!("Review-only ({count}× observed)"),
                detail: format!("kept as typed in Telex {count}×"),
                keep_effect: "Keep raw in Telex".to_string(),
                remove_effect: "Forget staged count".to_string(),
                tokens: vec![key.to_string()],
            })
        }
        _ => None,
    }
}

pub fn collect_rules(store: &RuleStore) -> Vec<RuleEntry> {
    let c = store.compiled();
    let mut out = Vec::new();
    let mut push = |kind: RuleKind,
                    lang: LangId,
                    a: &str,
                    b: &str,
                    prev: &str,
                    stat_key: Option<String>,
                    pinned: bool| {
        let (tier, origin, hits, strikes, created_ms, last_hit_ms) = match &stat_key {
            Some(k) => {
                let (tier, stat, hits, strikes) = store.classify_rule_confidence(k);
                (
                    tier,
                    stat.map(|s| s.origin),
                    hits,
                    strikes,
                    stat.map(|s| s.created_epoch_ms).unwrap_or(0),
                    stat.and_then(|s| s.last_hit_epoch_ms),
                )
            }
            None => (
                ConfidenceTier::Manual,
                Some(RuleOrigin::Manual),
                0,
                0,
                0,
                None,
            ),
        };
        out.push(RuleEntry {
            kind,
            lang,
            a: a.to_string(),
            b: b.to_string(),
            prev: prev.to_string(),
            tier,
            origin,
            pinned,
            hits,
            strikes,
            created_ms,
            last_hit_ms,
            stat_key,
        });
    };

    for (typed, fixed) in &c.corrections {
        push(
            RuleKind::Fix,
            LangId::en(),
            typed,
            fixed,
            "",
            Some(RuleStore::stat_key_fix("en", typed)),
            false,
        );
    }
    for (lk, map) in &c.lang_corrections {
        for (typed, fixed) in map {
            push(
                RuleKind::Fix,
                LangId(lk.clone()),
                typed,
                fixed,
                "",
                Some(RuleStore::stat_key_fix(lk, typed)),
                false,
            );
        }
    }
    for ((prev, typed), fixed) in &c.context_corrections {
        push(
            RuleKind::Context,
            LangId::en(),
            typed,
            fixed,
            prev,
            Some(RuleStore::stat_key_ctx(prev, typed)),
            false,
        );
    }
    for (trigger, expansion) in &c.snippets {
        push(
            RuleKind::Snippet,
            LangId::en(),
            trigger,
            expansion,
            "",
            None,
            false,
        );
    }
    for w in &c.personal_dict {
        let canon = c
            .personal_dict_canonical
            .get(w)
            .map(String::as_str)
            .unwrap_or(w);
        push(
            RuleKind::Word,
            LangId::en(),
            w,
            canon,
            "",
            Some(RuleStore::stat_key_word("en", w)),
            c.pinned.contains(w),
        );
    }
    for (lk, set) in &c.lang_personal_dict {
        if lk == "en" {
            continue;
        }
        let canon_map = c.lang_personal_dict_canonical.get(lk);
        for w in set {
            let canon = canon_map
                .and_then(|m| m.get(w))
                .map(String::as_str)
                .unwrap_or(w);
            push(
                RuleKind::Word,
                LangId(lk.clone()),
                w,
                canon,
                "",
                Some(RuleStore::stat_key_word(lk, w)),
                false,
            );
        }
    }
    for (t, r) in &c.blocklist {
        push(
            RuleKind::Block,
            LangId::en(),
            t,
            r,
            "",
            Some(RuleStore::stat_key_block(t, r)),
            false,
        );
    }
    for w in &c.telex_passthrough {
        push(
            RuleKind::Passthrough,
            LangId::vi(),
            w,
            "",
            "",
            Some(RuleStore::stat_key_pt(w)),
            false,
        );
    }
    out
}

pub fn describe_event(ev: &DiagnosticEvent) -> (String, String, String, Tone) {
    match ev {
        DiagnosticEvent::AutocorrectApplied {
            typed,
            applied,
            kind,
            total_count,
        } => (
            format!("{typed} → {applied}"),
            kind_label(*kind).to_string(),
            if *total_count > 1 {
                format!("{total_count}× so far")
            } else {
                String::new()
            },
            Tone::Normal,
        ),
        DiagnosticEvent::BackspaceUndo {
            typed,
            rejected,
            resolution,
            ..
        } => {
            let note = match resolution {
                UndoResolution::Triggered => String::new(),
                UndoResolution::KeptVerbatim => "kept what you typed".to_string(),
                UndoResolution::EditedToThird { final_word } => format!("you wrote {final_word}"),
                UndoResolution::SelfConfirmCancelled => "you retyped the fix".to_string(),
                UndoResolution::ClauseErased => "you erased it".to_string(),
            };
            (
                format!("{typed} → {rejected}"),
                "you undid it".to_string(),
                note,
                Tone::Warn,
            )
        }
        DiagnosticEvent::ManualBackspaceFix {
            orig,
            fixed,
            outcome,
            ..
        } => (
            format!("{orig} → {fixed}"),
            "you fixed it".to_string(),
            manual_outcome_label(outcome),
            Tone::Normal,
        ),
        DiagnosticEvent::UnfixedUnknown {
            word,
            best_candidate,
            ..
        } => (
            word.clone(),
            match best_candidate {
                Some(c) => format!("left alone (maybe {c}?)"),
                None => "unknown word".to_string(),
            },
            String::new(),
            Tone::Muted,
        ),
        DiagnosticEvent::RealWordDeclined {
            word,
            prev,
            candidate,
            ..
        } => (
            format!("{prev} {word}"),
            format!("left alone ({candidate} too risky)"),
            String::new(),
            Tone::Muted,
        ),
        DiagnosticEvent::AppBypass {
            app,
            profile,
            reason,
        } => (
            app.clone(),
            if *profile == AppProfile::Bypass {
                "SmartKey off here".to_string()
            } else {
                format!("treated as {}", profile_label(*profile))
            },
            reason.replace(['-', '_'], " "),
            Tone::Muted,
        ),
        DiagnosticEvent::RuleLearned {
            rule,
            stage,
            previous,
        } => (
            humanize_rule(rule),
            "SmartKey learned this".to_string(),
            match (stage.as_str(), previous) {
                ("graduated_2x", _) => "after 2 fixes".to_string(),
                ("superseded", Some(old)) => format!("replaces {old}"),
                ("block_permanent", _) => "after you undid it".to_string(),
                (s, _) if s.contains("untouched") => "typed 3× unfixed".to_string(),
                (s, _) => s.replace('_', " "),
            },
            Tone::Normal,
        ),
        DiagnosticEvent::WordUnchanged { word, reason } => (
            word.clone(),
            format!("kept ({})", kind_label(*reason)),
            String::new(),
            Tone::Muted,
        ),
        DiagnosticEvent::PackNotice { notice, detail } => (
            notice.replace('_', " "),
            detail.clone(),
            String::new(),
            Tone::Warn,
        ),
    }
}

pub fn explain_target(ev: &DiagnosticEvent) -> Option<(Option<String>, String)> {
    match ev {
        DiagnosticEvent::AutocorrectApplied { typed, .. }
        | DiagnosticEvent::BackspaceUndo { typed, .. } => Some((None, typed.clone())),
        DiagnosticEvent::ManualBackspaceFix { orig, .. } => Some((None, orig.clone())),
        DiagnosticEvent::UnfixedUnknown { word, .. }
        | DiagnosticEvent::WordUnchanged { word, .. } => Some((None, word.clone())),
        DiagnosticEvent::RealWordDeclined { word, prev, .. } => {
            Some((Some(prev.clone()), word.clone()))
        }
        _ => None,
    }
}

fn is_single_word(s: &str) -> bool {
    !s.trim().is_empty() && !s.trim().contains(char::is_whitespace)
}

pub fn activity_actions(row: &ActivityRow) -> Vec<ActionItem> {
    let lang = if row.lang.is_empty() || row.lang == "-" {
        LangId::en()
    } else {
        LangId(row.lang.clone())
    };
    let mut items = Vec::new();
    let mut add = |key: char, label: String, hint: String, action: RowAction| {
        items.push(ActionItem {
            key,
            label,
            hint,
            action,
        });
    };
    let word_item = |word: &str| RowAction::Ops {
        kind: ChangeKind::Added,
        ops: vec![StoreOp::AddWord {
            lang: lang.clone(),
            word: word.to_string(),
        }],
        msg: format!("Added \"{word}\" to your words"),
    };
    match &row.event {
        DiagnosticEvent::AutocorrectApplied {
            typed,
            applied,
            kind,
            ..
        } => {
            add(
                'b',
                "Never do this again".to_string(),
                format!("blocks {typed} → {applied}"),
                RowAction::Ops {
                    kind: ChangeKind::Blocked,
                    ops: vec![StoreOp::AddBlock {
                        typed: typed.clone(),
                        rejected: applied.clone(),
                    }],
                    msg: format!("Blocked {typed} → {applied}"),
                },
            );
            if *kind != MatchKind::UserCorrectionRule {
                add(
                    'a',
                    "Always fix it this way".to_string(),
                    "saves it as your fix".to_string(),
                    RowAction::Ops {
                        kind: ChangeKind::Added,
                        ops: vec![StoreOp::SetFix {
                            lang: lang.clone(),
                            typed: typed.clone(),
                            fixed: applied.clone(),
                        }],
                        msg: format!("Saved fix {typed} → {applied}"),
                    },
                );
            }
            if is_single_word(typed) {
                add(
                    'w',
                    format!("\"{typed}\" is a real word"),
                    "adds it to your words".to_string(),
                    word_item(typed),
                );
            }
        }
        DiagnosticEvent::BackspaceUndo {
            typed, rejected, ..
        } => {
            add(
                'b',
                "Never do this again".to_string(),
                format!("blocks {typed} → {rejected}"),
                RowAction::Ops {
                    kind: ChangeKind::Blocked,
                    ops: vec![StoreOp::AddBlock {
                        typed: typed.clone(),
                        rejected: rejected.clone(),
                    }],
                    msg: format!("Blocked {typed} → {rejected}"),
                },
            );
            if is_single_word(typed) {
                add(
                    'w',
                    format!("\"{typed}\" is a real word"),
                    "adds it to your words".to_string(),
                    word_item(typed),
                );
            }
        }
        DiagnosticEvent::ManualBackspaceFix { orig, fixed, .. } => {
            add(
                'a',
                format!("Always fix {orig} → {fixed}"),
                "saves it now instead of waiting".to_string(),
                RowAction::Ops {
                    kind: ChangeKind::Added,
                    ops: vec![StoreOp::SetFix {
                        lang: lang.clone(),
                        typed: orig.clone(),
                        fixed: fixed.clone(),
                    }],
                    msg: format!("Saved fix {orig} → {fixed}"),
                },
            );
        }
        DiagnosticEvent::UnfixedUnknown {
            word,
            best_candidate,
            ..
        } => {
            if is_single_word(word) {
                add(
                    'w',
                    format!("\"{word}\" is a real word"),
                    "stops it showing as missed".to_string(),
                    word_item(word),
                );
            }
            if let Some(c) = best_candidate {
                add(
                    'a',
                    format!("Always fix {word} → {c}"),
                    "saves it as your fix".to_string(),
                    RowAction::Ops {
                        kind: ChangeKind::Added,
                        ops: vec![StoreOp::SetFix {
                            lang: lang.clone(),
                            typed: word.clone(),
                            fixed: c.clone(),
                        }],
                        msg: format!("Saved fix {word} → {c}"),
                    },
                );
            }
        }
        DiagnosticEvent::RealWordDeclined {
            word,
            prev,
            candidate,
            ..
        } => {
            add(
                'a',
                format!("Fix \"{word}\" → \"{candidate}\" after \"{prev}\""),
                "only in this phrase".to_string(),
                RowAction::Ops {
                    kind: ChangeKind::Added,
                    ops: vec![StoreOp::SetContext {
                        prev: prev.clone(),
                        typed: word.clone(),
                        fixed: candidate.clone(),
                    }],
                    msg: format!("Saved fix {prev} {word} → {candidate}"),
                },
            );
        }
        DiagnosticEvent::RuleLearned { .. } => {
            add(
                'v',
                "Review learned rules".to_string(),
                "opens the Review screen".to_string(),
                RowAction::GoReview,
            );
        }
        _ => {}
    }
    if let Some((prev, token)) = explain_target(&row.event) {
        add(
            'x',
            "Why did this happen?".to_string(),
            "scores and other guesses".to_string(),
            RowAction::Explain {
                lang: lang.clone(),
                prev,
                token,
            },
        );
    }
    let app = match &row.event {
        DiagnosticEvent::AppBypass { app, .. } => Some(app.clone()),
        _ => row.app.clone(),
    };
    if let Some(app) = app.filter(|a| !a.trim().is_empty()) {
        add(
            'p',
            format!("App mode for {app}"),
            "off, browser, chat, or prose".to_string(),
            RowAction::PickApp { app },
        );
    }
    items
}

/// Emits normalized resource keys touched by `op` for change-supersession detection.
pub fn op_target_keys(op: &StoreOp, out: &mut Vec<String>) {
    match op {
        StoreOp::AddWord { lang, word } | StoreOp::RemoveWord { lang, word, .. } => {
            out.push(format!("word:{}:{}", lang.as_str(), word.to_lowercase()));
        }
        StoreOp::SetFix { lang, typed, .. } | StoreOp::RemoveFix { lang, typed, .. } => {
            out.push(format!("fix:{}:{}", lang.as_str(), typed.to_lowercase()));
        }
        StoreOp::SetContext { prev, typed, .. }
        | StoreOp::RemoveContext { prev, typed, .. } => {
            out.push(format!(
                "ctx:{}|{}",
                prev.to_lowercase(),
                typed.to_lowercase()
            ));
        }
        StoreOp::SetSnippet { trigger, .. } | StoreOp::RemoveSnippet { trigger, .. } => {
            out.push(format!("snip:{trigger}"));
        }
        StoreOp::AddBlock { typed, rejected } | StoreOp::RemoveBlock { typed, rejected } => {
            out.push(format!(
                "blk:{}->{}",
                typed.to_lowercase(),
                rejected.to_lowercase()
            ));
        }
        StoreOp::AddPassthrough { raw } | StoreOp::RemovePassthrough { raw } => {
            out.push(format!("pt:{}", raw.to_lowercase()));
        }
        StoreOp::SetSetting { key, .. } => {
            out.push(format!("set:{key}"));
        }
        StoreOp::SetAppProfile { app, .. } => {
            out.push(format!("app:{}", normalize_program_id(app)));
        }
        StoreOp::KeepRule { stat_key, inner } | StoreOp::DeleteRule { stat_key, inner } => {
            if let Some(k) = stat_key {
                out.push(format!("stat:{k}"));
            }
            op_target_keys(inner, out);
        }
        StoreOp::RestoreRuleStat { stat_key, .. } => {
            out.push(format!("stat:{stat_key}"));
        }
        StoreOp::PromoteStaged {
            queue,
            key,
            canonical,
        } => {
            out.push(format!("staged:{queue}:{key}"));
            if let Ok(promoted_op) = staged_to_add_op(queue, key, canonical.as_deref()) {
                op_target_keys(&promoted_op, out);
            }
        }
        StoreOp::DismissStaged { queue, key } | StoreOp::RestoreStaged { queue, key, .. } => {
            out.push(format!("staged:{queue}:{key}"));
        }
        StoreOp::Batch(ops) => {
            for inner in ops {
                op_target_keys(inner, out);
            }
        }
    }
}

/// Returns true if a history entry's target was overwritten by a later active entry,
/// blocking both stale Revert and stale Reapply.
pub fn is_change_superseded(history: &[ChangeEntry], hist_idx: usize) -> bool {
    let Some(entry) = history.get(hist_idx) else {
        return false;
    };
    let entry_ops = if entry.forward_ops.is_empty() {
        &entry.inverse_ops
    } else {
        &entry.forward_ops
    };
    if entry_ops.is_empty() {
        return false;
    }
    let mut keys = Vec::new();
    for op in entry_ops {
        op_target_keys(op, &mut keys);
    }
    if keys.is_empty() {
        return false;
    }
    history[hist_idx + 1..].iter().any(|later| {
        if later.reverted {
            return false;
        }
        let later_ops = if later.forward_ops.is_empty() {
            &later.inverse_ops
        } else {
            &later.forward_ops
        };
        let mut later_keys = Vec::new();
        for op in later_ops {
            op_target_keys(op, &mut later_keys);
        }
        later_keys.iter().any(|k| keys.contains(k))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use smartkey_core::Preset;

    #[test]
    fn add_word_case_upgrade_undo_restores_lowercase_instead_of_deleting() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        let en = LangId::en();
        store.add_user_personal_word(&en, "domixi").unwrap();

        let op = StoreOp::AddWord {
            lang: en.clone(),
            word: "Domixi".to_string(),
        };
        let inv = op.apply(&mut store).unwrap().expect("expected inverse op");
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("Domixi")
        );

        let redo = inv.apply(&mut store).unwrap().expect("expected redo op");
        assert!(store.compiled().personal_dict.contains("domixi"));
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("domixi")
        );

        let _ = redo.apply(&mut store).unwrap();
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("Domixi")
        );
    }

    #[test]
    fn dismiss_staged_telex_repairs_undo_restores_repairs_map_only() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        store
            .state_mut()
            .staged_telex_repairs
            .insert("test".to_string(), 2);
        store.flush_state().unwrap();

        let inv = StoreOp::DismissStaged {
            queue: "telex_passthrough".to_string(),
            key: "test".to_string(),
        }
        .apply(&mut store)
        .unwrap()
        .expect("expected inverse");
        assert!(!store.state().staged_telex_repairs.contains_key("test"));

        let _ = inv.apply(&mut store).unwrap();
        assert_eq!(store.state().staged_telex_repairs.get("test").copied(), Some(2));
        assert!(!store.state().staged_telex_passthrough.contains_key("test"));
    }

    #[test]
    fn case_upgrade_visible_when_lowercase_active_and_promotes() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        let en = LangId::en();
        store.add_user_personal_word(&en, "domixi").unwrap();
        let active = build_active_rule_keys(&collect_rules(&store));
        assert!(active.contains("word:en:domixi"));
        assert!(!active.contains("word_cased:en:domixi"));
        assert!(!staged_already_active(
            "case_upgrade",
            "case_upgrade:en:domixi",
            &active
        ));
        assert!(describe_staged_rich(
            "case_upgrade",
            "case_upgrade:en:domixi",
            Some("Domixi"),
            2,
            2
        )
        .is_some());

        store
            .state_mut()
            .untouched_unknowns
            .insert("case_upgrade:en:domixi".to_string(), 2);
        store
            .state_mut()
            .staged_personal_canonical
            .insert("case_upgrade:en:domixi".to_string(), "Domixi".to_string());
        let inv = StoreOp::PromoteStaged {
            queue: "case_upgrade".to_string(),
            key: "case_upgrade:en:domixi".to_string(),
            canonical: Some("Domixi".to_string()),
        }
        .apply(&mut store)
        .unwrap()
        .expect("expected inverse");
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("Domixi")
        );
        let active_after = build_active_rule_keys(&collect_rules(&store));
        assert!(staged_already_active(
            "case_upgrade",
            "case_upgrade:en:domixi",
            &active_after
        ));

        let _ = inv.apply(&mut store).unwrap();
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "domixi"),
            Some("domixi")
        );
    }

    #[test]
    fn supersession_tracks_promoted_rules_and_case_sensitive_snippets() {
        let mk_entry = |id: u64, ops: Vec<StoreOp>| ChangeEntry {
            id,
            ts_ms: 0,
            screen: crate::types::Screen::Review,
            kind: ChangeKind::Added,
            summary: String::new(),
            forward_ops: ops,
            inverse_ops: Vec::new(),
            reverted: false,
        };
        let history = vec![
            mk_entry(
                1,
                vec![StoreOp::PromoteStaged {
                    queue: "fix".to_string(),
                    key: "en:teh->the".to_string(),
                    canonical: None,
                }],
            ),
            mk_entry(
                2,
                vec![StoreOp::RemoveFix {
                    lang: LangId::en(),
                    typed: "teh".to_string(),
                    fixed: "the".to_string(),
                }],
            ),
            mk_entry(
                3,
                vec![StoreOp::SetSnippet {
                    trigger: "brb".to_string(),
                    expansion: "be right back".to_string(),
                }],
            ),
            mk_entry(
                4,
                vec![StoreOp::SetSnippet {
                    trigger: "BRB".to_string(),
                    expansion: "BE RIGHT BACK".to_string(),
                }],
            ),
        ];
        assert!(is_change_superseded(&history, 0));
        assert!(!is_change_superseded(&history, 2));
    }

    #[test]
    fn batch_mid_error_rolls_back_prior_delete_and_reverted_entry_is_superseded_by_newer_change() {
        let mut store = RuleStore::in_memory(Preset::Balanced);
        store.add_user_telex_passthrough("aur").unwrap();
        let stat_key = RuleStore::stat_key_pt("aur");
        store.state_mut().rule_stats.insert(
            stat_key.clone(),
            smartkey_core::RuleStat {
                origin: smartkey_core::RuleOrigin::Manual,
                created_epoch_ms: 1000,
                last_hit_epoch_ms: Some(2000),
                hits: 4,
            },
        );
        let del = StoreOp::DeleteRule {
            stat_key: Some(stat_key.clone()),
            inner: Box::new(StoreOp::RemovePassthrough {
                raw: "aur".to_string(),
            }),
        };
        let bad_add = StoreOp::AddPassthrough {
            raw: "nước".to_string(),
        };
        assert!(StoreOp::Batch(vec![del, bad_add]).apply(&mut store).is_err());
        assert!(store.compiled().telex_passthrough.contains("aur"));
        assert_eq!(store.state().rule_stats.get(&stat_key).map(|s| s.hits), Some(4));

        let mk_entry = |id: u64, reverted: bool, ops: Vec<StoreOp>| ChangeEntry {
            id,
            ts_ms: 0,
            screen: crate::types::Screen::Review,
            kind: ChangeKind::Added,
            summary: String::new(),
            forward_ops: ops,
            inverse_ops: Vec::new(),
            reverted,
        };
        let history = vec![
            mk_entry(
                1,
                true,
                vec![StoreOp::SetSetting {
                    key: "settings.enabled".to_string(),
                    value: "false".to_string(),
                }],
            ),
            mk_entry(
                2,
                false,
                vec![StoreOp::SetSetting {
                    key: "settings.enabled".to_string(),
                    value: "true".to_string(),
                }],
            ),
        ];
        assert!(is_change_superseded(&history, 0));
    }

    #[test]
    fn cycle11_ops_preserve_stats_restore_blocked_fixes_downgrade_case_and_segment_reset() {
        use smartkey_core::UserRuleView;
        let mut store = RuleStore::in_memory(Preset::Balanced);
        let en = LangId::en();

        // 1. AddWord allows manual uppercase -> lowercase downgrade with reversible undo
        //    and preserves prior RuleStat (origin + hits).
        store.add_user_personal_word(&en, "GitHub").unwrap();
        let word_sk = RuleStore::stat_key_word("en", "github");
        store.state_mut().rule_stats.insert(
            word_sk.clone(),
            smartkey_core::RuleStat {
                origin: smartkey_core::RuleOrigin::Untouched3x,
                created_epoch_ms: 500,
                last_hit_epoch_ms: Some(1500),
                hits: 11,
            },
        );
        let down = StoreOp::AddWord {
            lang: en.clone(),
            word: "github".to_string(),
        }
        .apply(&mut store)
        .unwrap()
        .expect("downgrade inverse");
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "github"),
            Some("github")
        );
        let _ = down.apply(&mut store).unwrap();
        assert_eq!(
            store.lookup_explicit_personal_canonical(&en, "github"),
            Some("GitHub")
        );
        let restored_word_stat = store.state().rule_stats.get(&word_sk).unwrap();
        assert_eq!(
            restored_word_stat.origin,
            smartkey_core::RuleOrigin::Untouched3x
        );
        assert_eq!(restored_word_stat.hits, 11);

        // 2. SetFix undo restores learned origin and hit count.
        store.add_correction(&en, "hte", "the");
        let fix_sk = RuleStore::stat_key_fix("en", "hte");
        store.state_mut().rule_stats.insert(
            fix_sk.clone(),
            smartkey_core::RuleStat {
                origin: smartkey_core::RuleOrigin::ManualFix2x,
                created_epoch_ms: 1000,
                last_hit_epoch_ms: Some(2000),
                hits: 7,
            },
        );
        let fix_inv = StoreOp::SetFix {
            lang: en.clone(),
            typed: "hte".to_string(),
            fixed: "they".to_string(),
        }
        .apply(&mut store)
        .unwrap()
        .expect("set fix inverse");
        let _ = fix_inv.apply(&mut store).unwrap();
        assert_eq!(store.lookup_correction("hte"), Some("the"));
        let restored = store.state().rule_stats.get(&fix_sk).unwrap();
        assert_eq!(restored.origin, smartkey_core::RuleOrigin::ManualFix2x);
        assert_eq!(restored.hits, 7);

        // 3. AddBlock undo restores deleted fix and its RuleStat.
        let blk_inv = StoreOp::AddBlock {
            typed: "hte".to_string(),
            rejected: "the".to_string(),
        }
        .apply(&mut store)
        .unwrap()
        .expect("add block inverse");
        assert!(store.lookup_correction("hte").is_none());
        let _ = blk_inv.apply(&mut store).unwrap();
        assert!(!store.is_pair_blocked("hte", "the"));
        assert_eq!(store.lookup_correction("hte"), Some("the"));
        assert_eq!(store.state().rule_stats.get(&fix_sk).unwrap().hits, 7);

        // 4. SetAppProfile resets segment-matched override and undo restores the segment rule.
        store
            .add_app_profile_override(smartkey_core::AppProfile::Bypass, "firefox")
            .unwrap();
        let app_inv = StoreOp::SetAppProfile {
            app: "org.mozilla.firefox".to_string(),
            profile: None,
        }
        .apply(&mut store)
        .unwrap()
        .expect("segment reset inverse");
        assert_eq!(
            store
                .compiled()
                .app_profiles
                .classify_explicit_override("org.mozilla.firefox"),
            None
        );
        let _ = app_inv.apply(&mut store).unwrap();
        assert_eq!(
            store
                .compiled()
                .app_profiles
                .classify_explicit_override("org.mozilla.firefox"),
            Some(smartkey_core::AppProfile::Bypass)
        );

        // 5. staged_already_active compares target too (`teh->tea` stays visible when `teh->the` active).
        let active = build_active_rule_keys(&collect_rules(&store));
        assert!(staged_already_active("fix", "en:hte->the", &active));
        assert!(!staged_already_active("fix", "en:hte->tea", &active));

        // 6. is_change_superseded falls back to inverse_ops when forward_ops is empty (partial batch).
        let history = vec![
            ChangeEntry {
                id: 1,
                ts_ms: 0,
                screen: crate::types::Screen::Review,
                kind: ChangeKind::Removed,
                summary: String::new(),
                forward_ops: Vec::new(),
                inverse_ops: vec![StoreOp::AddPassthrough {
                    raw: "aur".to_string(),
                }],
                reverted: false,
            },
            ChangeEntry {
                id: 2,
                ts_ms: 0,
                screen: crate::types::Screen::Review,
                kind: ChangeKind::Added,
                summary: String::new(),
                forward_ops: vec![StoreOp::AddPassthrough {
                    raw: "aur".to_string(),
                }],
                inverse_ops: Vec::new(),
                reverted: false,
            },
        ];
        assert!(is_change_superseded(&history, 0));
    }
}
