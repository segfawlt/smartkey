use crate::trace::{record_matches_ev_out, TraceCursor};
use crate::traits::{
    ContentPurpose, ImBackend, ImKind, KeyChord, KeyInjector, ProbeOracle, ProbeSnapshot,
    ScenarioTag,
};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

fn type_ascii_pumped(
    injector: &mut dyn KeyInjector,
    probe: &mut dyn ProbeOracle,
    text: &str,
    per_key_pump_ms: u64,
) -> Result<(), String> {
    let mut buf = [0u8; 4];
    for ch in text.chars() {
        let s = ch.encode_utf8(&mut buf);
        injector.type_ascii(s, 0)?;
        if per_key_pump_ms > 0 {
            probe.pump(Duration::from_millis(per_key_pump_ms))?;
        }
    }
    Ok(())
}

fn wait_for_probe_text<F>(
    probe: &mut dyn ProbeOracle,
    timeout: Duration,
    mut pred: F,
) -> Result<ProbeSnapshot, String>
where
    F: FnMut(&ProbeSnapshot) -> bool,
{
    let deadline = Instant::now() + timeout;
    let slice = Duration::from_millis(15);
    loop {
        let snap = probe.snapshot()?;
        if pred(&snap) || Instant::now() >= deadline {
            return Ok(snap);
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        probe.pump(rem.min(slice))?;
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ScenarioDef {
    pub id: &'static str,
    pub tag: ScenarioTag,
    pub description: &'static str,
}

/// Canonical 8 core E2E scenarios covering synced autocorrect, stepwise undo + 150 ms reset guard,
/// 2x manual repair graduation, unsynced surrounding policy, dropped-delete circuit breaker,
/// cursor-jump undo disarm, bypass sentinels, and Vietnamese `fcitx5-lotus`.
pub const CORE_SCENARIOS: &[ScenarioDef] = &[
    ScenarioDef {
        id: "en_autocorrect_surround_sync",
        tag: ScenarioTag::CommonCore,
        description: "Type 'teh ' in Normal prose and assert 'the ' buffer output.",
    },
    ScenarioDef {
        id: "en_stepwise_undo_reset_guard",
        tag: ScenarioTag::CommonCore,
        description: "Stepwise 2-BackSpace undo from 'the ' to 'the' to 'teh' across 150 ms reset guard.",
    },
    ScenarioDef {
        id: "en_2x_manual_fix_learns_rule",
        tag: ScenarioTag::CommonCore,
        description: "Repair a novel non-dictionary typo twice and assert graduation in rules.toml.",
    },
    ScenarioDef {
        id: "unsynced_surrounding_policy",
        tag: ScenarioTag::UnsyncedPolicy,
        description: "Without surrounding_text, Fcitx5 commits 'the ' (15 ms delay) while IBus keeps 'teh '.",
    },
    ScenarioDef {
        id: "canvas_drop_delete_circuit_breaker",
        tag: ScenarioTag::CommonCore,
        description: "Drop delete_surrounding_text and assert dropped_delete_untrusted latches.",
    },
    ScenarioDef {
        id: "cursor_jump_disarms_undo",
        tag: ScenarioTag::CommonCore,
        description: "Displace cursor after >80 ms guard and assert BackSpace performs normal delete.",
    },
    ScenarioDef {
        id: "bypass_password_and_terminal",
        tag: ScenarioTag::CommonCore,
        description: "Positive prose sentinel then Password and Terminal bypass with zero trace rows.",
    },
    ScenarioDef {
        id: "vi_lotus_bilingual_and_echo_bs",
        tag: ScenarioTag::ViLotus,
        description: "With fcitx5-lotus PreferVirtualKeyboard=True, verify 0 ms pacer and >45 ms user BackSpace.",
    },
];

pub fn scenario_enabled(
    def: ScenarioDef,
    im: ImKind,
    lotus_enabled: bool,
    filter: Option<&str>,
) -> bool {
    if let Some(sub) = filter {
        if !def.id.contains(sub) {
            return false;
        }
    }
    match def.tag {
        ScenarioTag::CommonCore | ScenarioTag::UnsyncedPolicy => true,
        ScenarioTag::ViLotus => im == ImKind::Fcitx5 && lotus_enabled,
    }
}

pub fn run_ctrl_s_preflight(
    injector: &mut dyn KeyInjector,
    probe: &mut dyn ProbeOracle,
    ctrl_mod: u32,
    key_s_evdev: u32,
) -> Result<bool, String> {
    probe.reset("", ContentPurpose::Normal, true, false)?;
    injector.send_chord(KeyChord {
        mods: ctrl_mod,
        evdev_key: key_s_evdev,
        hold_ms: 20,
    })?;
    probe.pump(Duration::from_millis(80))?;
    Ok(probe.snapshot()?.last_ctrl_s_seen)
}

pub struct ScenarioRunConfig<'a> {
    pub im: ImKind,
    pub lotus_enabled: bool,
    pub filter: Option<&'a str>,
    pub log_dir: &'a Path,
    pub rules_path: &'a Path,
    pub backspace_evdev: u32,
}

pub fn run_all_scenarios(
    cfg: &ScenarioRunConfig<'_>,
    im_backend: &mut dyn ImBackend,
    injector: &mut dyn KeyInjector,
    probe: &mut dyn ProbeOracle,
) -> Result<Vec<&'static str>, String> {
    let im = cfg.im;
    let lotus_enabled = cfg.lotus_enabled;
    let filter = cfg.filter;
    let log_dir = cfg.log_dir;
    let rules_path = cfg.rules_path;
    let backspace_evdev = cfg.backspace_evdev;
    let mut cursor = TraceCursor::new();
    let mut passed = Vec::new();
    let mut active_im: Option<&'static str> = None;
    let wait_timeout = Duration::from_secs(3);

    for def in CORE_SCENARIOS {
        if !scenario_enabled(*def, im, lotus_enabled, filter) {
            continue;
        }
        if im == ImKind::Fcitx5 {
            let target_im = match def.tag {
                ScenarioTag::ViLotus => "lotus",
                ScenarioTag::CommonCore | ScenarioTag::UnsyncedPolicy => "keyboard-us",
            };
            if active_im != Some(target_im) {
                im_backend.switch_im(target_im)?;
                probe.pump(Duration::from_millis(40))?;
                active_im = Some(target_im);
            }
        }
        cursor.advance_to_end(log_dir);

        match def.id {
            "en_autocorrect_surround_sync" => {
                probe.reset("", ContentPurpose::Normal, true, false)?;
                injector.type_ascii("teh ", 10)?;
                if im == ImKind::Fcitx5 {
                    cursor.wait_for_record(log_dir, wait_timeout, |r| {
                        record_matches_ev_out(r, "replace", "delete_surround")
                            || record_matches_ev_out(r, "delayed_flush", "committed")
                    })?;
                }
                let snap = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "the "
                })?;
                if snap.text != "the " {
                    return Err(format!("{}: expected 'the ', got {:?}", def.id, snap.text));
                }
            }
            "en_stepwise_undo_reset_guard" => {
                probe.reset("", ContentPurpose::Normal, true, false)?;
                injector.type_ascii("teh ", 10)?;
                let _ = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "the "
                })?;
                std::thread::sleep(Duration::from_millis(65));
                injector.send_chord(KeyChord {
                    mods: 0,
                    evdev_key: backspace_evdev,
                    hold_ms: 0,
                })?;
                let first = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "the"
                })?
                .text;
                std::thread::sleep(Duration::from_millis(65));
                injector.send_chord(KeyChord {
                    mods: 0,
                    evdev_key: backspace_evdev,
                    hold_ms: 0,
                })?;
                let second = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "teh"
                })?
                .text;
                if first != "the" || second != "teh" {
                    return Err(format!(
                        "{}: expected ('the', 'teh'), got ({first:?}, {second:?})",
                        def.id
                    ));
                }

                // Verify 150 ms SelfReplaceResetGuard expiry disarms undo after context reset.
                probe.reset("", ContentPurpose::Normal, true, false)?;
                injector.type_ascii("teh ", 10)?;
                let corrected = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "the "
                })?;
                if corrected.text != "the " {
                    return Err(format!(
                        "{}: expected 'the ' before 150 ms guard check, got {:?}",
                        def.id, corrected.text
                    ));
                }
                std::thread::sleep(Duration::from_millis(160));
                probe.move_cursor(4)?;
                probe.pump(Duration::from_millis(60))?;
                injector.send_chord(KeyChord {
                    mods: 0,
                    evdev_key: backspace_evdev,
                    hold_ms: 0,
                })?;
                let after_guard = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "the"
                })?;
                if after_guard.text != "the" {
                    return Err(format!(
                        "{}: expected single-char delete 'the' after 160 ms reset guard, got {:?}",
                        def.id, after_guard.text
                    ));
                }
            }
            "en_2x_manual_fix_learns_rule" => {
                probe.reset("", ContentPurpose::Normal, true, false)?;
                for _ in 0..2 {
                    injector.type_ascii("flobx ", 10)?;
                    let _ = wait_for_probe_text(probe, Duration::from_millis(400), |s| {
                        s.text.ends_with("flobx ")
                    })?;
                    for _ in 0..6 {
                        std::thread::sleep(Duration::from_millis(30));
                        injector.send_chord(KeyChord {
                            mods: 0,
                            evdev_key: backspace_evdev,
                            hold_ms: 0,
                        })?;
                    }
                    let _ = wait_for_probe_text(probe, Duration::from_millis(400), |s| {
                        s.text.is_empty()
                    })?;
                    injector.type_ascii("floby ", 10)?;
                    let _ = wait_for_probe_text(probe, Duration::from_millis(400), |s| {
                        s.text.ends_with("floby ")
                    })?;
                }
                let rules = fs::read_to_string(rules_path).map_err(|e| {
                    format!("{}: failed reading {}: {e}", def.id, rules_path.display())
                })?;
                probe.reset("", ContentPurpose::Normal, true, false)?;
                injector.type_ascii("flobx ", 10)?;
                let snap = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "floby "
                })?;
                if !rules.contains("flobx") || snap.text != "floby " {
                    return Err(format!(
                        "{}: expected 2x manual repair graduation, got buffer={:?} has_rule={}",
                        def.id,
                        snap.text,
                        rules.contains("flobx")
                    ));
                }
            }
            "unsynced_surrounding_policy" => {
                probe.reset("", ContentPurpose::Normal, false, false)?;
                injector.type_ascii("teh ", 10)?;
                let expected = im.expected_unsynced_teh();
                let snap = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == expected
                })?;
                if snap.text != expected {
                    return Err(format!(
                        "{}: expected {expected:?} for {im:?}, got {:?}",
                        def.id, snap.text
                    ));
                }
            }
            "canvas_drop_delete_circuit_breaker" => {
                probe.reset("", ContentPurpose::Normal, true, true)?;
                injector.type_ascii("dont ", 10)?;
                if im == ImKind::Fcitx5 {
                    cursor.wait_for_record(log_dir, wait_timeout, |r| {
                        record_matches_ev_out(r, "surround", "dropped_delete_untrusted")
                    })?;
                }
                let first_snap = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    !s.text.is_empty()
                })?;
                if first_snap.text.is_empty() {
                    return Err(format!(
                        "{}: expected non-empty buffer after dropped delete",
                        def.id
                    ));
                }
                if im == ImKind::Fcitx5 {
                    cursor.advance_to_end(log_dir);
                    injector.type_ascii("dont ", 10)?;
                    let _ = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                        s.text.len() > first_snap.text.len()
                    })?;
                    let second_records = cursor.read_new_records(log_dir);
                    if second_records
                        .iter()
                        .any(|r| record_matches_ev_out(r, "replace", "delete_surround"))
                    {
                        return Err(format!(
                            "{}: replace/delete_surround fired while dropped_delete_untrusted was latched",
                            def.id
                        ));
                    }
                }
            }
            "cursor_jump_disarms_undo" => {
                probe.reset("", ContentPurpose::Normal, true, false)?;
                injector.type_ascii("teh ", 10)?;
                let _ = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "the "
                })?;
                std::thread::sleep(Duration::from_millis(100));
                probe.move_cursor(1)?;
                probe.pump(Duration::from_millis(80))?;
                std::thread::sleep(Duration::from_millis(65));
                injector.send_chord(KeyChord {
                    mods: 0,
                    evdev_key: backspace_evdev,
                    hold_ms: 0,
                })?;
                let snap = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "he "
                })?;
                if snap.text != "he " {
                    return Err(format!(
                        "{}: cursor jump did not disarm undo (expected 'he ', got {:?})",
                        def.id, snap.text
                    ));
                }
            }
            "bypass_password_and_terminal" => {
                for purpose in [ContentPurpose::Password, ContentPurpose::Terminal] {
                    probe.reset("", ContentPurpose::Normal, true, false)?;
                    injector.type_ascii("a", 10)?;
                    if im == ImKind::Fcitx5 {
                        cursor.wait_for_record(log_dir, wait_timeout, |r| {
                            r.get("ev").and_then(serde_json::Value::as_str) == Some("pre_key")
                        })?;
                    }
                    cursor.advance_to_end(log_dir);

                    probe.reset("", purpose, true, false)?;
                    injector.type_ascii("teh ", 10)?;
                    let snap = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                        s.text == "teh "
                    })?;
                    if snap.text != "teh " {
                        return Err(format!(
                            "{}: bypassed {purpose:?} mutated to {:?}",
                            def.id, snap.text
                        ));
                    }
                    if im == ImKind::Fcitx5 {
                        let leaked = cursor.read_new_records(log_dir);
                        if !leaked.is_empty() {
                            return Err(format!(
                                "{}: expected 0 trace lines on {purpose:?} BYPASS, saw {}",
                                def.id,
                                leaked.len()
                            ));
                        }
                    }
                }
            }
            "vi_lotus_bilingual_and_echo_bs" => {
                probe.reset("", ContentPurpose::Normal, true, false)?;
                injector.type_ascii("ab", 0)?;
                let snap_ab = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "ab"
                })?;
                if snap_ab.text != "ab" {
                    return Err(format!(
                        "{}: expected 'ab' after Lotus burst, got {:?}",
                        def.id, snap_ab.text
                    ));
                }
                if im == ImKind::Fcitx5 {
                    let recs = cursor.read_new_records(log_dir);
                    if !recs
                        .iter()
                        .any(|r| r.get("ev").and_then(serde_json::Value::as_str) == Some("pre_key"))
                    {
                        return Err(format!(
                            "{}: expected at least one pre_key trace record on Fcitx5",
                            def.id
                        ));
                    }
                }
                std::thread::sleep(Duration::from_millis(65));
                injector.send_chord(KeyChord {
                    mods: 0,
                    evdev_key: backspace_evdev,
                    hold_ms: 0,
                })?;
                let snap_a = wait_for_probe_text(probe, Duration::from_millis(500), |s| {
                    s.text == "a"
                })?;
                if snap_a.text != "a" {
                    return Err(format!(
                        "{}: expected 'a' after >45 ms BackSpace, got {:?}",
                        def.id, snap_a.text
                    ));
                }

                for (typed, expected) in [
                    ("tieengs vieetj ", "tiếng việt "),
                    ("ttieengs hoagfn ", "tiếng hoàng "),
                    ("the quick brown 2 of ", "the quick brown 2 of "),
                ] {
                    probe.reset("", ContentPurpose::Normal, true, false)?;
                    cursor.advance_to_end(log_dir);
                    type_ascii_pumped(injector, probe, typed, 35)?;
                    let snap = wait_for_probe_text(probe, Duration::from_secs(2), |s| {
                        s.text == expected
                    })?;
                    if snap.text != expected {
                        return Err(format!(
                            "{}: expected {expected:?}, got {:?}",
                            def.id, snap.text
                        ));
                    }
                }
            }
            other => return Err(format!("unknown scenario id: {other}")),
        }

        passed.push(def.id);
    }

    Ok(passed)
}
