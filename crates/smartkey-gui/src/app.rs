use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use iced::keyboard::{self, key::Named, Key};
use iced::widget::scrollable::RelativeOffset;
use iced::widget::{
    button, column, container, mouse_area, operation, row, rule, scrollable, space, stack, toggler,
    tooltip, Id,
};
use iced::{Alignment, Color, Element, Fill, Length, Padding, Subscription, Task, Theme};
use smartkey_core::event_log::current_epoch_ms;
use smartkey_core::{resolve_home_dir, AppProfile, LangId};
use smartkey_ui::backend::{apply_store_ops, explain_token_lines, load_snapshot, UiSnapshot};
use smartkey_ui::labels::{format_number, split_lang_prefix, truncate};
use smartkey_ui::ops::{activity_actions, is_change_superseded};
use smartkey_ui::platform::notify_fcitx5_reload;
use smartkey_ui::types::{
    ActivityFilter, ActivityLayout, ActivityPane, ChangeEntry, ChangeKind, DictSection, Form,
    ReviewItem, ReviewSection, ReviewTab, RowAction, Screen, StoreOp, MAX_HISTORY,
};
use smartkey_ui::is_valid_lang_code;

use crate::icons;
use crate::raw_input::bypass_text_input;
use crate::theme::{
    banner_strip_style, batch_bar_style, borderless_input_style, danger_button_style,
    detect_desktop_scale, divider_rule_style, dot_circle_style, footer_bar_style,
    ghost_button_style, hairline_rule_style, kbd_chip_style, list_row_style, modal_card_style,
    mono_box_style, nav_item_style, overlay_backdrop_style, pane_surface_style, pref_group_style,
    primary_button_style, row_container_style, row_inner_button_style, scrollable_style,
    search_box_style, segmented_track_style, sidebar_status_btn_style, sidebar_surface_style,
    tab_button_style, tab_indicator_style, toggler_style, tooltip_style, AppPalette, ThemeChoice,
    HEADER_H, SCALE_MAX, SCALE_MIN, SIDEBAR_W, TOGGLER_SIZE,
};
use crate::typo;
use crate::views;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    Typing,
    Apps,
    Appearance,
    System,
}

impl SettingsTab {
    pub const ALL: [Self; 4] = [Self::Typing, Self::Apps, Self::Appearance, Self::System];

    pub fn label(self) -> &'static str {
        match self {
            Self::Typing => "Typing",
            Self::Apps => "Apps",
            Self::Appearance => "Appearance",
            Self::System => "System",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewFilter {
    #[default]
    All,
    Words,
    Fixes,
    Blocked,
    Almost,
}

impl ReviewFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Words,
        Self::Fixes,
        Self::Blocked,
        Self::Almost,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Words => "Words",
            Self::Fixes => "Fixes",
            Self::Blocked => "Blocked",
            Self::Almost => "Almost",
        }
    }

    pub fn matches(self, item: &ReviewItem) -> bool {
        match self {
            Self::All => true,
            Self::Words => item.section == ReviewSection::Learned && item.kind_noun == "Word",
            Self::Fixes => item.section == ReviewSection::Learned && item.kind_noun != "Word",
            Self::Blocked => item.section == ReviewSection::Blocked,
            Self::Almost => item.section == ReviewSection::Almost,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewSort {
    #[default]
    Attention,
    UnusedFirst,
    MostUsed,
    Newest,
    Alpha,
}

impl ReviewSort {
    pub const ALL: [Self; 5] = [
        Self::Attention,
        Self::UnusedFirst,
        Self::MostUsed,
        Self::Newest,
        Self::Alpha,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Attention => "Needs attention",
            Self::UnusedFirst => "Unused first",
            Self::MostUsed => "Most used",
            Self::Newest => "Newest",
            Self::Alpha => "A–Z",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DictToolTab {
    #[default]
    Explain,
    Playground,
}

impl std::fmt::Display for ReviewSort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone)]
pub struct LaunchConfig {
    pub config_dir: PathBuf,
    pub log_dir: PathBuf,
    pub scale_override: Option<f32>,
    pub initial_screen: Screen,
}

#[derive(Debug, Clone)]
pub struct ToastState {
    pub text: String,
    pub error: bool,
}

#[derive(Debug, Clone)]
pub enum Message {
    Tick,
    RefreshNow,
    SystemThemeChanged(iced::theme::Mode),
    SetTheme(ThemeChoice),
    SelectSettingsTab(SettingsTab),
    OpenSettingsTab(SettingsTab),
    ZoomIn,
    ZoomOut,
    ZoomReset,
    EscapePressed,
    ModifiersChanged(bool),
    ClearToast,
    ToggleHelp,
    CloseHelp,
    FocusNext,
    FocusPrevious,
    OpenConfigFile,
    CopyParseError,
    DismissEnvBanner,
    SwitchScreen(Screen),
    ToggleEnabled,

    RunRowAction(RowAction),
    UndoLast,
    RedoLast,
    ToggleHistoryEntry(u64),
    MoveSelection(i32),
    ActivityActionKey(char),

    ActivityLayoutChanged(ActivityLayout),
    ActivitySelectPane(ActivityPane),
    ActivitySelectInPane(ActivityPane, usize),
    ActivityFilterChanged(ActivityFilter),
    ActivitySearchChanged(String),
    ClearActivitySearch,
    ActivitySelect(usize),
    ActivityCloseAppPicker,

    ReviewTabChanged(ReviewTab),
    ReviewSelect(usize),
    ReviewFilterChanged(ReviewFilter),
    ReviewSortChanged(ReviewSort),
    ReviewToggleUnused,
    ReviewSearchChanged(String),
    ClearReviewSearch,
    ReviewToggleCheck(String),
    ReviewToggleSelectAllVisible,
    ReviewClearChecked,
    ReviewBatchKeep,
    ReviewBatchRemove,
    ReviewSectionTriage {
        section: ReviewSection,
        keep: bool,
    },
    ReviewKeepSelected,
    ReviewRemoveSelected,
    ReviewToggleSelectedCheck,
    ChangesFilterChanged(Option<Screen>),
    JumpToChangeScreen(Screen),

    DictSectionChanged(DictSection),
    DictSelect(usize),
    DictToggleToolPanel,
    DictToolTabChanged(DictToolTab),
    DictFilterChanged(String),
    ClearDictFilter,
    DictToggleAddForm,
    DictEditRow(usize),
    DictFormFieldChanged(usize, String),
    DictFormFocusNext(usize),
    DictFormSubmit,
    DictAskDelete(usize),
    DictCancelDelete,
    DictConfirmDelete(usize),
    ExplainInputChanged(String),
    RunExplain,
    PlaygroundChanged(String),

    SetSetting {
        key: String,
        value: String,
        msg: String,
    },
    NumberDraftChanged(String, String),
    NumberDraftCommit {
        key: String,
        min: f64,
        max: f64,
        decimals: usize,
        unit: &'static str,
        label: &'static str,
    },
    SetAppProfile {
        app: String,
        profile: Option<AppProfile>,
    },
}

pub struct App {
    pub config_dir: PathBuf,
    pub log_dir: PathBuf,
    pub snapshot: UiSnapshot,
    pub screen: Screen,
    pub settings_tab: SettingsTab,
    pub theme_choice: ThemeChoice,
    pub system_mode: iced::theme::Mode,
    pub palette: AppPalette,
    pub iced_theme: Theme,
    pub base_scale: f32,
    pub zoom_offset: f32,
    pub persist_zoom: bool,
    pub shift_held: bool,
    pub help_open: bool,
    pub env_banner_dismissed: bool,

    pub toast: Option<ToastState>,
    pub toast_set_ms: u64,
    pub history: Vec<ChangeEntry>,
    pub next_change_id: u64,
    pub undo_stack: Vec<u64>,
    pub redo_stack: Vec<u64>,

    pub activity_layout: ActivityLayout,
    pub activity_pane: ActivityPane,
    pub activity_filter: ActivityFilter,
    pub activity_search: String,
    pub activity_view: Vec<usize>,
    pub activity_selected: Option<usize>,
    pub activity_app_picker: Option<String>,

    pub review_tab: ReviewTab,
    pub review_filter: ReviewFilter,
    pub review_sort: ReviewSort,
    pub review_unused_only: bool,
    pub review_search: String,
    pub review_view: Vec<usize>,
    pub review_selected: Option<usize>,
    pub review_checked: BTreeSet<String>,
    pub review_check_anchor: Option<String>,
    pub changes_screen_filter: Option<Screen>,

    pub dict_section: DictSection,
    pub dict_filter: String,
    pub dict_view: Vec<usize>,
    pub dict_selected: Option<usize>,
    pub dict_tool_open: bool,
    pub dict_tool_tab: DictToolTab,
    pub dict_add_open: bool,
    pub dict_form: Form,
    pub dict_edit_delete_op: Option<StoreOp>,
    pub dict_form_error: Option<String>,
    pub dict_delete_confirm: Option<usize>,
    pub explain_input: String,
    pub explain_output: Vec<String>,
    pub playground: String,

    pub num_drafts: BTreeMap<String, String>,
    pub num_errors: BTreeMap<String, String>,
}

pub const SCROLL_ACTIVITY: &str = "scroll-activity";
pub const SCROLL_REVIEW: &str = "scroll-review";
pub const SCROLL_DICT: &str = "scroll-dict";

pub fn dict_form_field_id(idx: usize) -> Id {
    match idx {
        0 => Id::new("dict-field-0"),
        1 => Id::new("dict-field-1"),
        2 => Id::new("dict-field-2"),
        _ => Id::new("dict-field-3"),
    }
}

fn gui_zoom_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| resolve_home_dir().map(|h| h.join(".local/state")))?;
    Some(base.join("smartkey").join("gui-zoom"))
}

fn load_persisted_zoom_offset(base_scale: f32) -> f32 {
    let Some(path) = gui_zoom_path() else {
        return 0.0;
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return 0.0;
    };
    let Ok(val) = raw.trim().parse::<f32>() else {
        return 0.0;
    };
    if !val.is_finite() {
        return 0.0;
    }
    let clamped = (base_scale + val).clamp(SCALE_MIN, SCALE_MAX);
    ((clamped - base_scale) * 20.0).round() / 20.0
}

fn save_persisted_zoom_offset(offset: f32) {
    let Some(path) = gui_zoom_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, format!("{offset:.2}\n"));
}

fn prefill_form_from_dict_row(section: DictSection, cols: &[String]) -> Form {
    let get = |i: usize| cols.get(i).map(String::as_str).unwrap_or("");
    let mut form = Form::new(section);
    match section {
        DictSection::Words => {
            form.fields[0].value = get(0).to_string();
            form.fields[1].value = if get(1).is_empty() {
                "en".to_string()
            } else {
                get(1).to_string()
            };
        }
        DictSection::Fixes => {
            form.fields[0].value = get(0).to_string();
            form.fields[1].value = get(1).to_string();
            let after = get(2);
            form.fields[2].value = if after == "-" {
                String::new()
            } else {
                after.to_string()
            };
            form.fields[3].value = if get(3).is_empty() {
                "en".to_string()
            } else {
                get(3).to_string()
            };
        }
        DictSection::Snippets | DictSection::NeverFix => {
            form.fields[0].value = get(0).to_string();
            form.fields[1].value = get(1).to_string();
        }
        DictSection::TelexKeep => {
            form.fields[0].value = get(0).to_string();
        }
    }
    form
}

fn store_op_target_summary(op: &StoreOp) -> Vec<String> {
    let mut out = Vec::new();
    smartkey_ui::ops::op_target_keys(op, &mut out);
    out
}

impl App {
    pub fn new(launch: LaunchConfig) -> (Self, Task<Message>) {
        let mut toast = None;
        let mut toast_set_ms = 0;
        let snapshot = match load_snapshot(&launch.config_dir, &launch.log_dir) {
            Ok(s) => s,
            Err(err) => {
                toast = Some(ToastState {
                    text: err,
                    error: true,
                });
                toast_set_ms = current_epoch_ms();
                empty_fallback_snapshot()
            }
        };

        let system_mode = iced::theme::Mode::Light;
        let palette = AppPalette::resolve(ThemeChoice::System, system_mode);
        let iced_theme = palette.to_iced_theme();
        let base_scale = launch
            .scale_override
            .unwrap_or_else(|| detect_desktop_scale().factor);
        let zoom_offset = load_persisted_zoom_offset(base_scale);

        let mut app = Self {
            config_dir: launch.config_dir,
            log_dir: launch.log_dir,
            snapshot,
            screen: launch.initial_screen,
            settings_tab: SettingsTab::Typing,
            theme_choice: ThemeChoice::System,
            system_mode,
            palette,
            iced_theme,
            base_scale,
            zoom_offset,
            persist_zoom: true,
            shift_held: false,
            help_open: false,
            env_banner_dismissed: false,
            toast,
            toast_set_ms,
            history: Vec::new(),
            next_change_id: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            activity_layout: ActivityLayout::List,
            activity_pane: ActivityPane::AutoFixes,
            activity_filter: ActivityFilter::All,
            activity_search: String::new(),
            activity_view: Vec::new(),
            activity_selected: None,
            activity_app_picker: None,
            review_tab: ReviewTab::Queue,
            review_filter: ReviewFilter::All,
            review_sort: ReviewSort::Attention,
            review_unused_only: false,
            review_search: String::new(),
            review_view: Vec::new(),
            review_selected: None,
            review_checked: BTreeSet::new(),
            review_check_anchor: None,
            changes_screen_filter: None,
            dict_section: DictSection::Words,
            dict_filter: String::new(),
            dict_view: Vec::new(),
            dict_selected: None,
            dict_tool_open: false,
            dict_tool_tab: DictToolTab::Explain,
            dict_add_open: false,
            dict_form: Form::new(DictSection::Words),
            dict_edit_delete_op: None,
            dict_form_error: None,
            dict_delete_confirm: None,
            explain_input: String::new(),
            explain_output: Vec::new(),
            playground: String::new(),
            num_drafts: BTreeMap::new(),
            num_errors: BTreeMap::new(),
        };
        app.rebuild_activity_view();
        app.rebuild_review_view();
        app.rebuild_dict_view();
        (app, iced::system::theme().map(Message::SystemThemeChanged))
    }

    pub fn theme(&self) -> Theme {
        self.iced_theme.clone()
    }

    pub fn scale_factor(&self) -> f32 {
        (self.base_scale + self.zoom_offset).clamp(SCALE_MIN, SCALE_MAX)
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            iced::time::every(Duration::from_secs(4)).map(|_| Message::Tick),
            iced::system::theme_changes().map(Message::SystemThemeChanged),
            iced::event::listen_with(|event, status, _| {
                let iced::Event::Keyboard(kb) = event else {
                    return None;
                };
                handle_shortcut(kb, status == iced::event::Status::Captured)
            }),
        ])
    }

    pub fn display_rules_path(&self) -> String {
        let full = self.config_dir.join("rules.toml");
        if let Some(home) = resolve_home_dir() {
            if let Ok(rel) = full.strip_prefix(&home) {
                return format!("~/{}", rel.display());
            }
        }
        full.display().to_string()
    }

    fn has_modal_overlay(&self) -> bool {
        self.help_open
            || self.dict_delete_confirm.is_some()
            || self.activity_app_picker.is_some()
            || (self.screen == Screen::Dictionary && self.dict_add_open)
    }

    fn leave_transient_screen_state(&mut self, next_screen: Screen) {
        self.activity_app_picker = None;
        self.dict_delete_confirm = None;
        if next_screen != Screen::Dictionary {
            self.dict_add_open = false;
            self.dict_edit_delete_op = None;
            self.dict_form_error = None;
        }
        if next_screen != Screen::Settings {
            self.num_drafts.clear();
            self.num_errors.clear();
        }
    }

    fn set_toast(&mut self, text: impl Into<String>, error: bool) {
        self.toast = Some(ToastState {
            text: text.into(),
            error,
        });
        self.toast_set_ms = current_epoch_ms();
    }

    fn apply_theme(&mut self) {
        self.palette = AppPalette::resolve(self.theme_choice, self.system_mode);
        self.iced_theme = self.palette.to_iced_theme();
    }

    pub fn refresh(&mut self) {
        let prev_activity_key = self
            .activity_selected
            .and_then(|i| self.snapshot.activity.get(i))
            .map(|r| (r.ts_ms, r.change.clone(), r.why.clone(), r.app.clone()));
        let prev_review_id = self
            .review_selected
            .and_then(|i| self.snapshot.review.get(i))
            .map(|r| r.id.clone());
        let prev_dict_key = self
            .dict_selected
            .and_then(|i| self.snapshot.dict.get(i))
            .map(|r| (r.section, r.label.clone(), r.cols.get(1).cloned()));
        let prev_delete_key = self
            .dict_delete_confirm
            .and_then(|i| self.snapshot.dict.get(i))
            .map(|r| (r.section, r.label.clone(), r.cols.get(1).cloned()));

        match load_snapshot(&self.config_dir, &self.log_dir) {
            Ok(snap) => {
                self.snapshot = snap;
                self.rebuild_activity_view();
                self.rebuild_review_view();
                self.rebuild_dict_view();

                if let Some((ts_ms, change, why, app)) = prev_activity_key {
                    self.activity_selected = self
                        .activity_view
                        .iter()
                        .copied()
                        .find(|&i| {
                            let r = &self.snapshot.activity[i];
                            r.ts_ms == ts_ms && r.change == change && r.why == why && r.app == app
                        })
                        .or_else(|| self.activity_view.first().copied());
                }
                if let Some(id) = prev_review_id {
                    self.review_selected = self
                        .review_view
                        .iter()
                        .copied()
                        .find(|&i| self.snapshot.review[i].id == id)
                        .or_else(|| self.review_view.first().copied());
                }
                if let Some((sec, label, lang_col)) = prev_dict_key {
                    self.dict_selected = self
                        .dict_view
                        .iter()
                        .copied()
                        .find(|&i| {
                            let r = &self.snapshot.dict[i];
                            r.section == sec
                                && r.label == label
                                && r.cols.get(1).cloned() == lang_col
                        })
                        .or_else(|| self.dict_view.first().copied());
                }
                self.dict_delete_confirm = prev_delete_key.and_then(|(sec, label, lang_col)| {
                    self.dict_view.iter().copied().find(|&i| {
                        let r = &self.snapshot.dict[i];
                        r.section == sec
                            && r.label == label
                            && r.cols.get(1).cloned() == lang_col
                    })
                });
                self.sync_split_selection();
            }
            Err(err) => {
                self.set_toast(err, true);
            }
        }
    }

    pub fn rebuild_review_view(&mut self) {
        let valid_ids: BTreeSet<&str> = self.snapshot.review.iter().map(|r| r.id.as_str()).collect();
        self.review_checked
            .retain(|id| valid_ids.contains(id.as_str()));

        let needle = self.review_search.trim().to_lowercase();
        let mut indices: Vec<usize> = self
            .snapshot
            .review
            .iter()
            .enumerate()
            .filter(|(_, item)| self.review_filter.matches(item))
            .filter(|(_, item)| !self.review_unused_only || item.hits == 0)
            .filter(|(_, item)| {
                needle.is_empty()
                    || item.title.to_lowercase().contains(&needle)
                    || item.detail.to_lowercase().contains(&needle)
                    || item.source.to_lowercase().contains(&needle)
                    || item.lang_label.to_lowercase().contains(&needle)
                    || item.kind_noun.to_lowercase().contains(&needle)
                    || item
                        .seen_apps
                        .iter()
                        .any(|app_name| app_name.to_lowercase().contains(&needle))
            })
            .map(|(i, _)| i)
            .collect();

        let review = &self.snapshot.review;
        match self.review_sort {
            ReviewSort::Attention => {}
            ReviewSort::UnusedFirst => {
                indices.sort_by_key(|&i| (review[i].hits > 0, review[i].hits, review[i].title.to_lowercase()));
            }
            ReviewSort::MostUsed => {
                indices.sort_by_key(|&i| (std::cmp::Reverse(review[i].hits), review[i].title.to_lowercase()));
            }
            ReviewSort::Newest => {
                indices.sort_by_key(|&i| (std::cmp::Reverse(review[i].added_ms), review[i].title.to_lowercase()));
            }
            ReviewSort::Alpha => {
                indices.sort_by_key(|&i| review[i].title.to_lowercase());
            }
        }

        self.review_view = indices;
        if let Some(sel) = self.review_selected {
            if !self.review_view.contains(&sel) {
                self.review_selected = self.review_view.first().copied();
            }
        } else {
            self.review_selected = self.review_view.first().copied();
        }
    }

    pub fn rebuild_activity_view(&mut self) {
        let needle = self.activity_search.trim().to_lowercase();
        self.activity_view = self
            .snapshot
            .activity
            .iter()
            .enumerate()
            .filter(|(_, r)| self.activity_filter.matches(&r.event))
            .filter(|(_, r)| {
                needle.is_empty()
                    || r.change.to_lowercase().contains(&needle)
                    || r.why.to_lowercase().contains(&needle)
                    || r.app
                        .as_deref()
                        .unwrap_or("")
                        .to_lowercase()
                        .contains(&needle)
            })
            .map(|(i, _)| i)
            .collect();

        if let Some(sel) = self.activity_selected {
            if !self.activity_view.contains(&sel) {
                self.activity_selected = self.activity_view.first().copied();
            }
        } else {
            self.activity_selected = self.activity_view.first().copied();
        }
        self.sync_split_selection();
    }

    pub fn rebuild_dict_view(&mut self) {
        let needle = self.dict_filter.trim().to_lowercase();
        self.dict_view = self
            .snapshot
            .dict
            .iter()
            .enumerate()
            .filter(|(_, r)| r.section == self.dict_section)
            .filter(|(_, r)| needle.is_empty() || r.haystack.contains(&needle))
            .map(|(i, _)| i)
            .collect();

        if let Some(sel) = self.dict_selected {
            if !self.dict_view.contains(&sel) {
                self.dict_selected = self.dict_view.first().copied();
            }
        } else {
            self.dict_selected = self.dict_view.first().copied();
        }
    }

    fn mutate(&mut self, kind: ChangeKind, ops: Vec<StoreOp>, msg: String) -> bool {
        if ops.is_empty() {
            return false;
        }
        let result = apply_store_ops(&self.config_dir, self.snapshot.parse_locked, &ops);
        match result {
            Ok(inverses) => {
                if inverses.is_empty() {
                    self.set_toast("Already set — no change", false);
                    return false;
                }
                let signaled = notify_fcitx5_reload();
                self.refresh();
                let id = self.record_change(kind, msg.clone(), ops, inverses);
                self.undo_stack.push(id);
                self.redo_stack.clear();
                let suffix = if signaled {
                    ""
                } else {
                    " (saved; Fcitx5 is not running)"
                };
                self.set_toast(format!("{msg}{suffix}"), false);
                true
            }
            Err((err, partial)) => {
                if !partial.is_empty() {
                    notify_fcitx5_reload();
                    let id = self.record_change(kind, msg, Vec::new(), partial);
                    self.undo_stack.push(id);
                    self.redo_stack.clear();
                    self.refresh();
                }
                self.set_toast(err, true);
                false
            }
        }
    }

    fn record_change(
        &mut self,
        kind: ChangeKind,
        summary: String,
        forward_ops: Vec<StoreOp>,
        inverse_ops: Vec<StoreOp>,
    ) -> u64 {
        let id = self.next_change_id;
        self.next_change_id += 1;
        if self.history.len() >= MAX_HISTORY {
            self.history.remove(0);
        }
        self.history.push(ChangeEntry {
            id,
            kind,
            summary,
            screen: self.screen,
            ts_ms: current_epoch_ms(),
            forward_ops,
            inverse_ops,
            reverted: false,
        });
        id
    }

    fn has_actionable_undo(&self) -> bool {
        self.undo_stack.iter().any(|&id| {
            self.history.iter().position(|e| e.id == id).is_some_and(|pos| {
                !self.history[pos].reverted
                    && !self.history[pos].inverse_ops.is_empty()
                    && !is_change_superseded(&self.history, pos)
            })
        })
    }

    fn has_actionable_redo(&self) -> bool {
        self.redo_stack.iter().any(|&id| {
            self.history.iter().position(|e| e.id == id).is_some_and(|pos| {
                self.history[pos].reverted
                    && !self.history[pos].forward_ops.is_empty()
                    && !is_change_superseded(&self.history, pos)
            })
        })
    }

    fn undo_last(&mut self) {
        self.undo_stack.retain(|&id| {
            self.history
                .iter()
                .any(|e| e.id == id && !e.reverted && !e.inverse_ops.is_empty())
        });
        let Some(stack_idx) = (0..self.undo_stack.len()).rev().find(|&si| {
            let id = self.undo_stack[si];
            self.history
                .iter()
                .position(|e| e.id == id)
                .is_some_and(|pos| !is_change_superseded(&self.history, pos))
        }) else {
            if self.undo_stack.is_empty() {
                self.set_toast("Nothing to undo", false);
            } else {
                self.set_toast("Superseded by a newer change", true);
            }
            return;
        };
        let id = self.undo_stack.remove(stack_idx);
        let Some(pos) = self.history.iter().position(|e| e.id == id) else {
            self.set_toast("Nothing to undo", false);
            return;
        };
        let ops = self.history[pos].inverse_ops.clone();
        let label = self.history[pos].summary.clone();
        let result = apply_store_ops(&self.config_dir, self.snapshot.parse_locked, &ops);
        let changed = matches!(result, Ok(ref inv) if !inv.is_empty())
            || matches!(result, Err((_, ref p)) if !p.is_empty());
        if changed {
            notify_fcitx5_reload();
        }
        match result {
            Ok(_) => {
                self.num_drafts.clear();
                self.num_errors.clear();
                self.refresh();
                if let Some(entry) = self.history.iter_mut().find(|e| e.id == id) {
                    entry.reverted = true;
                }
                self.redo_stack.push(id);
                self.set_toast(format!("Reverted: {label}"), false);
            }
            Err((err, partial)) => {
                let restore_at = stack_idx.min(self.undo_stack.len());
                self.undo_stack.insert(restore_at, id);
                if !partial.is_empty() {
                    let pid = self.record_change(
                        ChangeKind::Changed,
                        format!("Partial: {label}"),
                        Vec::new(),
                        partial,
                    );
                    self.undo_stack.push(pid);
                }
                self.refresh();
                self.set_toast(format!("Revert failed: {err}"), true);
            }
        }
    }

    fn redo_last(&mut self) {
        self.redo_stack.retain(|&id| {
            self.history
                .iter()
                .any(|e| e.id == id && e.reverted && !e.forward_ops.is_empty())
        });
        let Some(stack_idx) = (0..self.redo_stack.len()).rev().find(|&si| {
            let id = self.redo_stack[si];
            self.history
                .iter()
                .position(|e| e.id == id)
                .is_some_and(|pos| !is_change_superseded(&self.history, pos))
        }) else {
            if self.redo_stack.is_empty() {
                self.set_toast("Nothing to redo", false);
            } else {
                self.set_toast("Superseded by a newer change", true);
            }
            return;
        };
        let id = self.redo_stack.remove(stack_idx);
        let Some(pos) = self.history.iter().position(|e| e.id == id) else {
            self.set_toast("Nothing to redo", false);
            return;
        };
        let ops = self.history[pos].forward_ops.clone();
        let label = self.history[pos].summary.clone();
        let result = apply_store_ops(&self.config_dir, self.snapshot.parse_locked, &ops);
        let changed = matches!(result, Ok(ref inv) if !inv.is_empty())
            || matches!(result, Err((_, ref p)) if !p.is_empty());
        if changed {
            notify_fcitx5_reload();
        }
        match result {
            Ok(_) => {
                self.num_drafts.clear();
                self.num_errors.clear();
                self.refresh();
                if let Some(entry) = self.history.iter_mut().find(|e| e.id == id) {
                    entry.reverted = false;
                }
                self.undo_stack.push(id);
                self.set_toast(format!("Reapplied: {label}"), false);
            }
            Err((err, partial)) => {
                let restore_at = stack_idx.min(self.redo_stack.len());
                self.redo_stack.insert(restore_at, id);
                if !partial.is_empty() {
                    let pid = self.record_change(
                        ChangeKind::Changed,
                        format!("Partial: {label}"),
                        Vec::new(),
                        partial,
                    );
                    self.undo_stack.push(pid);
                }
                self.refresh();
                self.set_toast(format!("Reapply failed: {err}"), true);
            }
        }
    }

    fn toggle_history_entry(&mut self, id: u64) {
        let Some(pos) = self.history.iter().position(|e| e.id == id) else {
            return;
        };
        if is_change_superseded(&self.history, pos) {
            self.set_toast("Superseded by a newer change", true);
            return;
        }
        let entry = self.history[pos].clone();
        let (ops, new_reverted, verb) = if entry.reverted {
            (entry.forward_ops, false, "Reapplied")
        } else {
            (entry.inverse_ops, true, "Reverted")
        };
        if ops.is_empty() {
            return;
        }
        let res = apply_store_ops(&self.config_dir, self.snapshot.parse_locked, &ops);
        let changed = matches!(res, Ok(ref inv) if !inv.is_empty())
            || matches!(res, Err((_, ref p)) if !p.is_empty());
        if changed {
            notify_fcitx5_reload();
        }
        match res {
            Ok(_) => {
                self.num_drafts.clear();
                self.num_errors.clear();
                self.refresh();
                if let Some(e) = self.history.iter_mut().find(|e| e.id == id) {
                    e.reverted = new_reverted;
                }
                if new_reverted {
                    self.undo_stack.retain(|&x| x != id);
                    if !self.redo_stack.contains(&id) {
                        self.redo_stack.push(id);
                    }
                } else {
                    self.redo_stack.retain(|&x| x != id);
                    if !self.undo_stack.contains(&id) {
                        self.undo_stack.push(id);
                    }
                }
                self.set_toast(format!("{verb}: {}", entry.summary), false);
            }
            Err((err, partial)) => {
                if !partial.is_empty() {
                    let pid = self.record_change(
                        ChangeKind::Changed,
                        format!("Partial: {}", entry.summary),
                        Vec::new(),
                        partial,
                    );
                    self.undo_stack.push(pid);
                }
                self.refresh();
                self.set_toast(err, true);
            }
        }
    }

    fn run_explain(&mut self) {
        let raw = self.explain_input.trim();
        if raw.is_empty() {
            self.explain_output.clear();
            return;
        }
        let (lang, rest) = split_lang_prefix(raw);
        let words: Vec<&str> = rest.split_whitespace().collect();
        let (prev, token) = match words.as_slice() {
            [] => {
                self.explain_output = vec!["Type a word to explain.".to_string()];
                return;
            }
            [w] => (None, *w),
            [.., p, w] => (Some(*p), *w),
        };
        self.explain_output = explain_token_lines(&self.config_dir, &lang, prev, token);
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => {
                let busy = self.has_modal_overlay()
                    || (self.screen == Screen::Settings && !self.num_drafts.is_empty());
                if !busy {
                    self.refresh();
                }
                if self.theme_choice == ThemeChoice::System && self.palette.has_watched_changes() {
                    self.apply_theme();
                }
                if let Some(t) = &self.toast {
                    let ttl_ms = if t.error { 12_000 } else { 5_000 };
                    if current_epoch_ms().saturating_sub(self.toast_set_ms) >= ttl_ms {
                        self.toast = None;
                    }
                }
            }
            Message::RefreshNow => {
                self.refresh();
                if self.theme_choice == ThemeChoice::System {
                    self.apply_theme();
                }
            }
            Message::SystemThemeChanged(mode) => {
                self.system_mode = mode;
                if self.theme_choice == ThemeChoice::System {
                    self.apply_theme();
                }
            }
            Message::SetTheme(choice) => {
                self.theme_choice = choice;
                self.apply_theme();
            }
            Message::SelectSettingsTab(tab) => {
                if tab != self.settings_tab {
                    self.num_drafts.clear();
                    self.num_errors.clear();
                }
                self.settings_tab = tab;
            }
            Message::OpenSettingsTab(tab) => {
                if self.help_open {
                    return Task::none();
                }
                self.screen = Screen::Settings;
                self.settings_tab = tab;
                self.leave_transient_screen_state(Screen::Settings);
            }
            Message::ZoomIn => {
                let next = (self.scale_factor() + 0.05).clamp(SCALE_MIN, SCALE_MAX);
                self.zoom_offset = ((next - self.base_scale) * 20.0).round() / 20.0;
                if self.persist_zoom {
                    save_persisted_zoom_offset(self.zoom_offset);
                }
            }
            Message::ZoomOut => {
                let next = (self.scale_factor() - 0.05).clamp(SCALE_MIN, SCALE_MAX);
                self.zoom_offset = ((next - self.base_scale) * 20.0).round() / 20.0;
                if self.persist_zoom {
                    save_persisted_zoom_offset(self.zoom_offset);
                }
            }
            Message::ZoomReset => {
                self.zoom_offset = 0.0;
                if self.persist_zoom {
                    save_persisted_zoom_offset(self.zoom_offset);
                }
            }
            Message::EscapePressed => {
                if self.help_open {
                    self.help_open = false;
                } else if self.dict_delete_confirm.is_some() {
                    self.dict_delete_confirm = None;
                } else if self.activity_app_picker.is_some() {
                    self.activity_app_picker = None;
                } else if self.dict_add_open {
                    self.dict_add_open = false;
                    self.dict_edit_delete_op = None;
                    self.dict_form_error = None;
                } else if self.screen == Screen::Review && !self.review_checked.is_empty() {
                    self.review_checked.clear();
                    self.review_check_anchor = None;
                } else if self.screen == Screen::Dictionary && self.dict_tool_open {
                    self.dict_tool_open = false;
                } else if self.screen == Screen::Settings
                    && (!self.num_drafts.is_empty() || !self.num_errors.is_empty())
                {
                    self.num_drafts.clear();
                    self.num_errors.clear();
                } else if self.toast.is_some() {
                    self.toast = None;
                }
            }
            Message::ModifiersChanged(shift) => {
                self.shift_held = shift;
            }
            Message::ClearToast => {
                self.toast = None;
            }
            Message::ToggleHelp => {
                self.help_open = !self.help_open;
            }
            Message::CloseHelp => {
                self.help_open = false;
            }
            Message::FocusNext => {
                if self.help_open {
                    return Task::none();
                }
                return operation::focus_next();
            }
            Message::FocusPrevious => {
                if self.help_open {
                    return Task::none();
                }
                return operation::focus_previous();
            }
            Message::OpenConfigFile => {
                let path = self.config_dir.join("rules.toml");
                match std::process::Command::new("xdg-open")
                    .arg(&path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(_) => self.set_toast(format!("Opened {}", self.display_rules_path()), false),
                    Err(err) => self.set_toast(format!("Could not open rules.toml: {err}"), true),
                }
            }
            Message::CopyParseError => {
                let err = self
                    .snapshot
                    .parse_error
                    .clone()
                    .unwrap_or_else(|| "syntax error in rules.toml".to_string());
                self.set_toast("Copied syntax error", false);
                return iced::clipboard::write(err);
            }
            Message::DismissEnvBanner => {
                self.env_banner_dismissed = true;
            }
            Message::SwitchScreen(screen) => {
                if self.help_open {
                    return Task::none();
                }
                self.screen = screen;
                self.leave_transient_screen_state(screen);
            }
            Message::ToggleEnabled => {
                if self.help_open {
                    return Task::none();
                }
                let next = !self.snapshot.enabled;
                self.mutate(
                    ChangeKind::Changed,
                    vec![StoreOp::SetSetting {
                        key: "settings.enabled".to_string(),
                        value: next.to_string(),
                    }],
                    if next {
                        "Turned SmartKey on".to_string()
                    } else {
                        "Turned SmartKey off".to_string()
                    },
                );
            }
            Message::RunRowAction(action) => {
                self.run_row_action(action);
            }
            Message::UndoLast => {
                if !self.has_modal_overlay() {
                    self.undo_last();
                }
            }
            Message::RedoLast => {
                if !self.has_modal_overlay() {
                    self.redo_last();
                }
            }
            Message::ToggleHistoryEntry(id) => self.toggle_history_entry(id),
            Message::MoveSelection(delta) => return self.move_selection(delta),
            Message::ActivityActionKey(ch) => self.trigger_activity_action_key(ch),
            Message::ActivityLayoutChanged(layout) => {
                self.activity_layout = layout;
                self.sync_split_selection();
            }
            Message::ActivitySelectPane(pane) => {
                self.activity_pane = pane;
                self.sync_split_selection();
            }
            Message::ActivitySelectInPane(pane, idx) => {
                self.activity_pane = pane;
                self.activity_selected = Some(idx);
                self.activity_app_picker = None;
            }
            Message::ActivityFilterChanged(filter) => {
                self.activity_filter = filter;
                self.rebuild_activity_view();
            }
            Message::ActivitySearchChanged(val) => {
                self.activity_search = val;
                self.rebuild_activity_view();
            }
            Message::ClearActivitySearch => {
                self.activity_search.clear();
                self.rebuild_activity_view();
            }
            Message::ActivitySelect(idx) => {
                self.activity_selected = Some(idx);
                self.activity_app_picker = None;
            }
            Message::ActivityCloseAppPicker => {
                self.activity_app_picker = None;
            }
            Message::ReviewTabChanged(tab) => {
                self.review_tab = tab;
            }
            Message::ReviewSelect(idx) => {
                self.review_selected = Some(idx);
            }
            Message::ReviewFilterChanged(filter) => {
                self.review_filter = filter;
                self.rebuild_review_view();
            }
            Message::ReviewSortChanged(sort) => {
                self.review_sort = sort;
                self.rebuild_review_view();
            }
            Message::ReviewToggleUnused => {
                self.review_unused_only = !self.review_unused_only;
                self.rebuild_review_view();
            }
            Message::ReviewSearchChanged(val) => {
                self.review_search = val;
                self.rebuild_review_view();
            }
            Message::ClearReviewSearch => {
                self.review_search.clear();
                self.rebuild_review_view();
            }
            Message::ReviewToggleCheck(id) => {
                self.toggle_review_check(id);
            }
            Message::ReviewToggleSelectAllVisible => {
                let visible_ids: Vec<String> = self
                    .review_view
                    .iter()
                    .map(|&i| self.snapshot.review[i].id.clone())
                    .collect();
                if !visible_ids.is_empty()
                    && visible_ids
                        .iter()
                        .all(|id| self.review_checked.contains(id))
                {
                    for id in visible_ids {
                        self.review_checked.remove(&id);
                    }
                } else {
                    for id in visible_ids {
                        self.review_checked.insert(id);
                    }
                }
                self.review_check_anchor = None;
            }
            Message::ReviewClearChecked => {
                self.review_checked.clear();
                self.review_check_anchor = None;
            }
            Message::ReviewBatchKeep => self.batch_triage_review(true),
            Message::ReviewBatchRemove => self.batch_triage_review(false),
            Message::ReviewSectionTriage { section, keep } => {
                self.section_triage_review(section, keep);
            }
            Message::ReviewKeepSelected => self.triage_selected_review(true),
            Message::ReviewRemoveSelected => self.triage_selected_review(false),
            Message::ReviewToggleSelectedCheck => self.toggle_selected_review_check(),
            Message::ChangesFilterChanged(filter) => {
                self.changes_screen_filter = filter;
            }
            Message::JumpToChangeScreen(scr) => {
                if self.help_open {
                    return Task::none();
                }
                self.screen = scr;
                self.leave_transient_screen_state(scr);
                if scr == Screen::Review {
                    self.review_tab = ReviewTab::Queue;
                }
            }
            Message::DictSectionChanged(section) => {
                self.dict_section = section;
                self.dict_form = Form::new(section);
                self.dict_edit_delete_op = None;
                self.dict_form_error = None;
                self.dict_delete_confirm = None;
                self.dict_selected = None;
                self.rebuild_dict_view();
            }
            Message::DictSelect(idx) => {
                if self.dict_delete_confirm != Some(idx) {
                    self.dict_delete_confirm = None;
                }
                self.dict_selected = Some(idx);
            }
            Message::DictToggleToolPanel => {
                self.dict_tool_open = !self.dict_tool_open;
            }
            Message::DictToolTabChanged(tab) => {
                self.dict_tool_tab = tab;
            }
            Message::DictFilterChanged(val) => {
                self.dict_filter = val;
                self.rebuild_dict_view();
            }
            Message::ClearDictFilter => {
                self.dict_filter.clear();
                self.rebuild_dict_view();
            }
            Message::DictToggleAddForm => {
                self.dict_add_open = !self.dict_add_open;
                self.dict_edit_delete_op = None;
                self.dict_form_error = None;
                if self.dict_add_open {
                    self.dict_form = Form::new(self.dict_section);
                    return operation::focus(dict_form_field_id(0));
                }
            }
            Message::DictEditRow(idx) => {
                let Some(row_data) = self.snapshot.dict.get(idx).cloned() else {
                    return Task::none();
                };
                self.dict_selected = Some(idx);
                self.dict_section = row_data.section;
                self.dict_form = prefill_form_from_dict_row(row_data.section, &row_data.cols);
                self.dict_edit_delete_op = Some(row_data.delete_op);
                self.dict_form_error = None;
                self.dict_delete_confirm = None;
                self.dict_add_open = true;
                return operation::focus(dict_form_field_id(0));
            }
            Message::DictFormFieldChanged(idx, val) => {
                if let Some(field) = self.dict_form.fields.get_mut(idx) {
                    field.value = val;
                }
                self.dict_form_error = None;
            }
            Message::DictFormFocusNext(idx) => {
                let next = idx + 1;
                if next < self.dict_form.fields.len() {
                    self.dict_form.focus = next;
                    return operation::focus(dict_form_field_id(next));
                }
                self.submit_dict_form();
            }
            Message::DictFormSubmit => {
                self.submit_dict_form();
            }
            Message::DictAskDelete(idx) => {
                self.dict_selected = Some(idx);
                self.dict_delete_confirm = Some(idx);
            }
            Message::DictCancelDelete => {
                self.dict_delete_confirm = None;
            }
            Message::DictConfirmDelete(idx) => {
                self.dict_delete_confirm = None;
                let Some(item) = self.snapshot.dict.get(idx).cloned() else {
                    return Task::none();
                };
                self.mutate(
                    ChangeKind::Removed,
                    vec![item.delete_op],
                    format!("Removed {}", item.label),
                );
            }
            Message::ExplainInputChanged(val) => {
                self.explain_input = val;
            }
            Message::RunExplain => self.run_explain(),
            Message::PlaygroundChanged(val) => {
                self.playground = val;
            }
            Message::SetSetting { key, value, msg } => {
                self.num_drafts.remove(&key);
                self.num_errors.remove(&key);
                self.mutate(
                    ChangeKind::Changed,
                    vec![StoreOp::SetSetting { key, value }],
                    msg,
                );
            }
            Message::NumberDraftChanged(key, val) => {
                self.num_errors.remove(&key);
                if self
                    .snapshot
                    .settings_values
                    .get(&key)
                    .is_some_and(|saved| saved.trim() == val.trim())
                {
                    self.num_drafts.remove(&key);
                } else {
                    self.num_drafts.insert(key, val);
                }
            }
            Message::NumberDraftCommit {
                key,
                min,
                max,
                decimals,
                unit,
                label,
            } => {
                let raw = self
                    .num_drafts
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| self.snapshot.settings_values.get(&key).cloned().unwrap_or_default());
                let trimmed = raw.trim();
                let range_msg = || {
                    let lo = format_number(min, decimals);
                    let hi = format_number(max, decimals);
                    if unit.is_empty() {
                        format!("Enter {lo}–{hi}")
                    } else {
                        format!("Enter {lo}–{hi} {unit}")
                    }
                };
                let parsed_value = if decimals == 0 {
                    trimmed
                        .parse::<i64>()
                        .ok()
                        .filter(|&v| (v as f64) >= min && (v as f64) <= max)
                        .map(|v| v.to_string())
                } else {
                    trimmed
                        .parse::<f64>()
                        .ok()
                        .filter(|v| v.is_finite() && (min..=max).contains(v))
                        .map(|v| format_number(v, decimals))
                };
                match parsed_value {
                    Some(formatted) => {
                        self.num_drafts.remove(&key);
                        self.num_errors.remove(&key);
                        self.mutate(
                            ChangeKind::Changed,
                            vec![StoreOp::SetSetting {
                                key,
                                value: formatted.clone(),
                            }],
                            format!("{label}: {formatted}"),
                        );
                    }
                    None => {
                        let msg = range_msg();
                        self.num_errors.insert(key, msg.clone());
                        self.set_toast(format!("{label}: {msg}"), true);
                    }
                }
            }
            Message::SetAppProfile { app, profile } => {
                self.activity_app_picker = None;
                if self.snapshot.parse_locked {
                    self.set_toast("Fix rules.toml syntax error to unlock edits", true);
                    return Task::none();
                }
                let label = profile.map_or("Built-in".to_string(), |p| format!("{p:?}"));
                self.mutate(
                    ChangeKind::Changed,
                    vec![StoreOp::SetAppProfile {
                        app: app.clone(),
                        profile,
                    }],
                    format!("Set {app} profile to {label}"),
                );
            }
        }
        Task::none()
    }

    pub fn view(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let base: Element<'_, Message> = row![self.view_sidebar(), v_divider(p), self.view_main()]
            .width(Fill)
            .height(Fill)
            .into();
        if self.help_open {
            stack![base, self.view_help_overlay()].into()
        } else {
            base
        }
    }

    fn view_help_overlay(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let row_line = |keys: &'static str, desc: &'static str| -> Element<'_, Message> {
            row![
                container(typo::meta_12_strong(keys).color(p.text))
                    .padding([2, 6])
                    .style({
                        let st = kbd_chip_style(p);
                        move |_| st
                    }),
                typo::body_13(desc).color(p.muted).width(Fill),
            ]
            .spacing(10)
            .align_y(Alignment::Center)
            .into()
        };

        let card = container(
            column![
                row![
                    typo::heading_16("Keyboard shortcuts"),
                    space::horizontal(),
                    button(icons::icon(icons::CLOSE, 14.0, p.muted))
                        .padding([4, 6])
                        .style(ghost_button_style(p))
                        .on_press(Message::CloseHelp),
                ]
                .align_y(Alignment::Center),
                h_hairline(p),
                typo::meta_12_strong("Global").color(p.muted),
                row_line("Ctrl + 1–4", "Switch screen (Activity, Review, Dictionary, Settings)"),
                row_line("Ctrl + Z / Y", "Undo or redo last change"),
                row_line("Ctrl + + / - / 0", "Zoom interface in, out, or reset"),
                row_line("↑ / ↓", "Move selection on current screen"),
                row_line("Tab / Shift+Tab", "Move focus between fields and controls"),
                row_line("Esc", "Close active overlay, form, picker, or toast"),
                row_line("?", "Toggle this shortcut reference"),
                h_hairline(p),
                typo::meta_12_strong("Activity & Review").color(p.muted),
                row_line("b / a / w / x / p / v", "Run selected Activity row action directly"),
                row_line("Space / Shift+Click", "Toggle check or check a range in Review Queue"),
                row_line("K / D / Delete", "Keep or remove selected Review item"),
            ]
            .spacing(7),
        )
        .max_width(520)
        .padding([18, 20])
        .style({
            let st = modal_card_style(p);
            move |_| st
        });

        mouse_area(
            container(mouse_area(card))
                .width(Fill)
                .height(Fill)
                .center_x(Fill)
                .center_y(Fill)
                .padding(24)
                .style(|_| overlay_backdrop_style()),
        )
        .on_press(Message::CloseHelp)
        .into()
    }

    fn view_sidebar(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let s = &self.snapshot;

        let switch = toggler(s.enabled)
            .size(TOGGLER_SIZE)
            .style(toggler_style(p));
        let switch = if s.parse_locked {
            switch
        } else {
            switch.on_toggle(|_| Message::ToggleEnabled)
        };

        let header_col = row![
            icons::icon(icons::KEYBOARD, 15.0, if s.enabled { p.text } else { p.muted }),
            typo::heading_16("SmartKey"),
            space::horizontal(),
            switch,
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let header = container(header_col)
            .width(Fill)
            .height(HEADER_H)
            .padding([0, 14])
            .align_y(Alignment::Center);

        let nav_items = Screen::ALL.into_iter().enumerate().fold(
            column![].spacing(2).padding([10, 8]),
            |col, (i, scr)| {
                let active = self.screen == scr;
                let nav_svg = match scr {
                    Screen::Activity => icons::ACTIVITY,
                    Screen::Review => icons::REVIEW,
                    Screen::Dictionary => icons::DICTIONARY,
                    Screen::Settings => icons::SETTINGS,
                };
                let icon_color = if active { p.text } else { p.muted };

                let mut label_row = row![
                    icons::icon(nav_svg, 15.0, icon_color),
                    if active {
                        typo::body_14_strong(scr.label(false))
                    } else {
                        typo::body_14(scr.label(false))
                    },
                ]
                .spacing(9)
                .align_y(Alignment::Center);

                if scr == Screen::Review && !s.review.is_empty() {
                    label_row = label_row
                        .push(space::horizontal())
                        .push(typo::meta_12(s.review.len().to_string()).color(p.muted));
                }

                let btn = button(label_row)
                    .width(Fill)
                    .padding([7, 10])
                    .style(nav_item_style(p, active))
                    .on_press(Message::SwitchScreen(scr));

                let tip = container(typo::meta_12(format!("Ctrl+{}", i + 1)))
                    .padding([4, 8])
                    .style(tooltip_fn(p));

                col.push(tooltip(btn, tip, tooltip::Position::Right))
            },
        );

        let (dot_color, engine_label) = if !s.fcitx5_running && !s.ibus_running {
            (p.warning, "Fcitx5 stopped")
        } else if !s.enabled {
            (p.warning, "Paused")
        } else if s.ibus_running && !s.fcitx5_running {
            (p.success, "IBus · English")
        } else if s.lotus_installed && s.vi_lotus {
            (p.success, "Fcitx5 · Vietnamese")
        } else {
            (p.success, "Fcitx5 · English")
        };

        let im_stopped = !s.fcitx5_running && !s.ibus_running;
        let mut status_row = row![
            status_dot(dot_color),
            typo::meta_12(engine_label).color(if im_stopped { p.warning } else { p.muted }),
        ]
        .spacing(7)
        .align_y(Alignment::Center)
        .width(Fill);

        if !s.env_warnings.is_empty() {
            status_row = status_row.push(icons::icon(icons::ALERT, 13.0, p.warning));
        }

        let status_btn = button(status_row)
            .width(Fill)
            .padding([6, 8])
            .style(sidebar_status_btn_style(p, im_stopped))
            .on_press(Message::OpenSettingsTab(SettingsTab::System));

        let help_btn = tooltip(
            button(icons::icon(icons::HELP, 13.0, p.muted))
                .padding([6, 6])
                .style(ghost_button_style(p))
                .on_press(Message::ToggleHelp),
            container(typo::meta_12("Shortcuts (?)"))
                .padding([4, 8])
                .style(tooltip_fn(p)),
            tooltip::Position::Top,
        );

        let refresh_btn = tooltip(
            button(icons::icon(icons::REFRESH, 13.0, p.muted))
                .padding([6, 6])
                .style(ghost_button_style(p))
                .on_press(Message::RefreshNow),
            container(typo::meta_12("Refresh now"))
                .padding([4, 8])
                .style(tooltip_fn(p)),
            tooltip::Position::Top,
        );

        let status_block = container(
            row![status_btn, help_btn, refresh_btn]
                .spacing(2)
                .align_y(Alignment::Center),
        )
        .width(Fill)
        .padding([8, 8]);

        container(
            column![
                header,
                h_divider(p),
                nav_items,
                space::vertical(),
                h_hairline(p),
                status_block,
            ]
            .width(Fill)
            .height(Fill),
        )
        .width(SIDEBAR_W)
        .height(Fill)
        .style(sidebar_surface_fn(p))
        .into()
    }

    fn view_main(&self) -> Element<'_, Message> {
        let p = &self.palette;
        let s = &self.snapshot;
        let mut col = column![].width(Fill).height(Fill);

        if s.parse_locked {
            let err = s
                .parse_error
                .as_deref()
                .unwrap_or("syntax error in rules.toml");
            let err_short = truncate(err, 88);
            col = col
                .push(
                    container(
                        row![
                            icons::icon(icons::ALERT, 14.0, p.danger),
                            typo::body_13(format!(
                                "rules.toml has a syntax error, edits locked: {err_short}"
                            ))
                            .color(p.danger)
                            .width(Fill),
                            button(
                                row![
                                    icons::icon(icons::EXTERNAL_LINK, 12.0, p.text),
                                    typo::button_12("Open"),
                                ]
                                .spacing(4)
                                .align_y(Alignment::Center),
                            )
                            .padding([4, 8])
                            .style(ghost_button_style(p))
                            .on_press(Message::OpenConfigFile),
                            button(
                                row![
                                    icons::icon(icons::COPY, 12.0, p.text),
                                    typo::button_12("Copy error"),
                                ]
                                .spacing(4)
                                .align_y(Alignment::Center),
                            )
                            .padding([4, 8])
                            .style(ghost_button_style(p))
                            .on_press(Message::CopyParseError),
                            button(
                                row![
                                    icons::icon(icons::REFRESH, 12.0, p.text),
                                    typo::button_12("Reload"),
                                ]
                                .spacing(4)
                                .align_y(Alignment::Center),
                            )
                            .padding([4, 8])
                            .style(ghost_button_style(p))
                            .on_press(Message::RefreshNow),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .padding([8, 20])
                    .style(banner_strip_fn(p, true)),
                )
                .push(h_hairline(p));
        } else if !s.fcitx5_running && !s.ibus_running {
            col = col
                .push(
                    container(
                        row![
                            icons::icon(icons::ALERT, 14.0, p.warning),
                            typo::body_13(
                                "Fcitx5 is not running — edits save to disk and load next time Fcitx5 starts.",
                            )
                            .color(p.warning),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .padding([8, 20])
                    .style(banner_strip_fn(p, false)),
                )
                .push(h_hairline(p));
        } else if !s.env_warnings.is_empty()
            && !self.env_banner_dismissed
            && !(self.screen == Screen::Settings && self.settings_tab == SettingsTab::System)
        {
            let first = truncate(&s.env_warnings[0], 78);
            let extra = if s.env_warnings.len() > 1 {
                format!(" (+{} more)", s.env_warnings.len() - 1)
            } else {
                String::new()
            };
            col = col
                .push(
                    container(
                        row![
                            icons::icon(icons::ALERT, 14.0, p.warning),
                            typo::body_13(format!("{first}{extra}"))
                                .color(p.warning)
                                .width(Fill),
                            button(typo::button_12("View in System"))
                                .padding([4, 8])
                                .style(ghost_button_style(p))
                                .on_press(Message::OpenSettingsTab(SettingsTab::System)),
                            button(icons::icon(icons::CLOSE, 12.0, p.muted))
                                .padding([4, 6])
                                .style(ghost_button_style(p))
                                .on_press(Message::DismissEnvBanner),
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center),
                    )
                    .width(Fill)
                    .padding([7, 20])
                    .style(banner_strip_fn(p, false)),
                )
                .push(h_hairline(p));
        }

        let body: Element<'_, Message> = match self.screen {
            Screen::Activity => views::activity::view(self),
            Screen::Review => views::review::view(self),
            Screen::Dictionary => views::dictionary::view(self),
            Screen::Settings => views::settings::view(self),
        };
        col = col.push(container(body).width(Fill).height(Fill));

        let can_undo = self.has_actionable_undo() && !s.parse_locked;
        let can_redo = self.has_actionable_redo() && !s.parse_locked;

        let mut footer_row = match &self.toast {
            Some(t) => row![
                status_inline(
                    if t.error { p.danger } else { p.success },
                    t.text.as_str(),
                    if t.error { p.danger } else { p.text },
                ),
                button(icons::icon(icons::CLOSE, 12.0, p.muted))
                    .padding([3, 5])
                    .style(ghost_button_style(p))
                    .on_press(Message::ClearToast),
            ]
            .spacing(6)
            .align_y(Alignment::Center),
            None if can_undo || can_redo => row![status_inline(p.muted, "Synced", p.muted)]
                .align_y(Alignment::Center),
            None => row![typo::meta_12("Press ? for keyboard shortcuts").color(p.muted)]
                .align_y(Alignment::Center),
        };

        footer_row = footer_row.push(space::horizontal());

        if can_undo {
            footer_row = footer_row.push(
                button(
                    row![
                        icons::icon(icons::UNDO, 12.0, p.text),
                        typo::button_12("Undo"),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .style(ghost_button_style(p))
                .on_press(Message::UndoLast),
            );
        }
        if can_redo {
            footer_row = footer_row.push(
                button(
                    row![
                        icons::icon(icons::REDO, 12.0, p.text),
                        typo::button_12("Redo"),
                    ]
                    .spacing(4)
                    .align_y(Alignment::Center),
                )
                .padding([4, 8])
                .style(ghost_button_style(p))
                .on_press(Message::RedoLast),
            );
        }

        let footer = container(footer_row)
            .width(Fill)
            .height(34)
            .padding([0, 20])
            .align_y(Alignment::Center)
            .style(footer_bar_fn(p));

        col = col.push(h_divider(p)).push(footer);
        col.into()
    }

    fn run_row_action(&mut self, action: RowAction) {
        match action {
            RowAction::Ops { kind, ops, msg } => {
                self.activity_app_picker = None;
                self.mutate(kind, ops, msg);
            }
            RowAction::Explain { lang, prev, token } => {
                self.leave_transient_screen_state(Screen::Dictionary);
                let mut input = if lang == LangId::en() {
                    String::new()
                } else {
                    format!("{}:", lang.as_str())
                };
                if let Some(p) = prev {
                    input.push_str(&format!("{p} "));
                }
                input.push_str(&token);
                self.explain_input = input;
                self.run_explain();
                self.dict_tool_open = true;
                self.dict_tool_tab = DictToolTab::Explain;
                self.screen = Screen::Dictionary;
            }
            RowAction::PickApp { app } => {
                self.activity_app_picker = Some(app);
            }
            RowAction::GoReview => {
                self.leave_transient_screen_state(Screen::Review);
                self.screen = Screen::Review;
            }
        }
    }

    fn trigger_activity_action_key(&mut self, ch: char) {
        if self.has_modal_overlay() || self.screen != Screen::Activity {
            return;
        }
        let Some(row_data) = self
            .activity_selected
            .and_then(|idx| self.snapshot.activity.get(idx))
        else {
            return;
        };
        let Some(found) = activity_actions(row_data)
            .into_iter()
            .find(|a| a.key.eq_ignore_ascii_case(&ch))
        else {
            return;
        };
        if matches!(found.action, RowAction::Ops { .. }) && self.snapshot.parse_locked {
            self.set_toast("Fix rules.toml syntax error to unlock edits", true);
            return;
        }
        self.run_row_action(found.action);
    }

    fn sync_split_selection(&mut self) {
        if self.activity_layout != ActivityLayout::Split {
            return;
        }
        let pane_rows: Vec<usize> = self
            .activity_view
            .iter()
            .copied()
            .filter(|&i| {
                ActivityPane::classify(&self.snapshot.activity[i]) == Some(self.activity_pane)
            })
            .collect();
        if let Some(sel) = self.activity_selected {
            if pane_rows.contains(&sel) {
                return;
            }
        }
        self.activity_selected = pane_rows.first().copied();
    }

    fn move_selection(&mut self, delta: i32) -> Task<Message> {
        if self.has_modal_overlay() {
            return Task::none();
        }
        let step_in = |list: &[usize], selected: &mut Option<usize>| -> Option<f32> {
            if list.is_empty() {
                return None;
            }
            let cur = selected.and_then(|sel| list.iter().position(|&i| i == sel));
            let max_pos = list.len() as isize - 1;
            let next_pos = match cur {
                Some(pos) => (pos as isize + delta as isize).clamp(0, max_pos) as usize,
                None => 0,
            };
            *selected = Some(list[next_pos]);
            let ratio = if list.len() <= 1 {
                0.0
            } else {
                next_pos as f32 / (list.len() - 1) as f32
            };
            Some(ratio)
        };

        match self.screen {
            Screen::Activity => {
                if self.activity_layout == ActivityLayout::Split {
                    let pane_rows: Vec<usize> = self
                        .activity_view
                        .iter()
                        .copied()
                        .filter(|&i| {
                            ActivityPane::classify(&self.snapshot.activity[i])
                                == Some(self.activity_pane)
                        })
                        .collect();
                    let _ = step_in(&pane_rows, &mut self.activity_selected);
                    Task::none()
                } else if let Some(ratio) = step_in(&self.activity_view, &mut self.activity_selected)
                {
                    operation::snap_to(Id::new(SCROLL_ACTIVITY), RelativeOffset { x: None, y: Some(ratio) })
                } else {
                    Task::none()
                }
            }
            Screen::Review if self.review_tab == ReviewTab::Queue => {
                if let Some(ratio) = step_in(&self.review_view, &mut self.review_selected) {
                    operation::snap_to(Id::new(SCROLL_REVIEW), RelativeOffset { x: None, y: Some(ratio) })
                } else {
                    Task::none()
                }
            }
            Screen::Dictionary => {
                if let Some(ratio) = step_in(&self.dict_view, &mut self.dict_selected) {
                    operation::snap_to(Id::new(SCROLL_DICT), RelativeOffset { x: None, y: Some(ratio) })
                } else {
                    Task::none()
                }
            }
            _ => Task::none(),
        }
    }

    fn toggle_review_check(&mut self, id: String) {
        if self.shift_held {
            if let Some(anchor_id) = &self.review_check_anchor {
                let anchor_pos = self
                    .review_view
                    .iter()
                    .position(|&i| self.snapshot.review[i].id == *anchor_id);
                let target_pos = self
                    .review_view
                    .iter()
                    .position(|&i| self.snapshot.review[i].id == id);
                if let (Some(a), Some(b)) = (anchor_pos, target_pos) {
                    let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                    let check = !self.review_checked.contains(&id);
                    for &idx in &self.review_view[lo..=hi] {
                        let item_id = &self.snapshot.review[idx].id;
                        if check {
                            self.review_checked.insert(item_id.clone());
                        } else {
                            self.review_checked.remove(item_id);
                        }
                    }
                    self.review_check_anchor = Some(id);
                    return;
                }
            }
        }
        if !self.review_checked.remove(&id) {
            self.review_checked.insert(id.clone());
        }
        self.review_check_anchor = Some(id);
    }

    fn toggle_selected_review_check(&mut self) {
        if self.has_modal_overlay()
            || self.screen != Screen::Review
            || self.review_tab != ReviewTab::Queue
        {
            return;
        }
        let Some(idx) = self.review_selected else {
            return;
        };
        let Some(item) = self.snapshot.review.get(idx) else {
            return;
        };
        let id = item.id.clone();
        self.toggle_review_check(id);
    }

    fn section_triage_review(&mut self, section: ReviewSection, keep: bool) {
        if self.snapshot.parse_locked {
            return;
        }
        let mut ids = Vec::new();
        let mut ops = Vec::new();
        for &idx in &self.review_view {
            let item = &self.snapshot.review[idx];
            if item.section == section {
                ids.push(item.id.clone());
                ops.push(if keep {
                    item.keep_op.clone()
                } else {
                    item.remove_op.clone()
                });
            }
        }
        if ops.is_empty() {
            return;
        }
        let count = ops.len();
        let verb = if keep { "Kept" } else { "Removed" };
        let kind = if keep {
            ChangeKind::Kept
        } else {
            ChangeKind::Removed
        };
        if self.mutate(
            kind,
            vec![StoreOp::Batch(ops)],
            format!("{verb} {count} in {}", section.title()),
        ) {
            for id in ids {
                self.review_checked.remove(&id);
            }
        }
    }

    fn submit_dict_form(&mut self) {
        if let Some(missing) = self.dict_form.first_missing() {
            let label = self.dict_form.fields[missing].label;
            let err = format!("{label} is required");
            self.dict_form_error = Some(err.clone());
            self.set_toast(err, true);
            return;
        }
        let lang_idx = match self.dict_form.section {
            DictSection::Words => Some(1),
            DictSection::Fixes => Some(3),
            _ => None,
        };
        if let Some(i) = lang_idx {
            let raw_lang = self.dict_form.value(i);
            if !is_valid_lang_code(raw_lang) {
                let err = format!(
                    "Invalid language code \"{raw_lang}\" — use an ISO code like en, vi, de, or zh-Hans"
                );
                self.dict_form_error = Some(err.clone());
                self.set_toast(err, true);
                return;
            }
        }
        let (kind, ops, msg) = self.dict_form.to_ops();
        let final_ops = if let Some(old_del) = &self.dict_edit_delete_op {
            let old_keys: Vec<String> = store_op_target_summary(old_del)
                .into_iter()
                .filter(|k| !k.starts_with("stat:"))
                .collect();
            let new_keys: Vec<String> = ops
                .iter()
                .flat_map(store_op_target_summary)
                .filter(|k| !k.starts_with("stat:"))
                .collect();
            if old_keys != new_keys && !old_keys.is_empty() {
                let mut batch = vec![old_del.clone()];
                batch.extend(ops);
                vec![StoreOp::Batch(batch)]
            } else {
                ops
            }
        } else {
            ops
        };
        if self.mutate(kind, final_ops, msg) {
            self.dict_add_open = false;
            self.dict_edit_delete_op = None;
            self.dict_form_error = None;
            self.dict_form = Form::new(self.dict_section);
        } else if let Some(t) = self.toast.as_ref().filter(|t| t.error) {
            self.dict_form_error = Some(t.text.clone());
        } else {
            self.dict_add_open = false;
            self.dict_edit_delete_op = None;
            self.dict_form_error = None;
            self.dict_form = Form::new(self.dict_section);
        }
    }

    fn triage_selected_review(&mut self, keep: bool) {
        if self.has_modal_overlay()
            || self.screen != Screen::Review
            || self.review_tab != ReviewTab::Queue
            || self.snapshot.parse_locked
        {
            return;
        }
        let Some(idx) = self.review_selected else {
            return;
        };
        let Some(item) = self.snapshot.review.get(idx).cloned() else {
            return;
        };
        let pos = self
            .review_view
            .iter()
            .position(|&i| i == idx)
            .unwrap_or(0);
        let (kind, op, verb) = if keep {
            (ChangeKind::Kept, item.keep_op, "Kept")
        } else {
            (ChangeKind::Removed, item.remove_op, "Removed")
        };
        if self.mutate(kind, vec![op], format!("{verb} {}", item.item_label)) {
            self.review_checked.remove(&item.id);
        }
        let unchanged = self
            .review_selected
            .and_then(|i| self.snapshot.review.get(i))
            .is_some_and(|cur| cur.id == item.id);
        if !unchanged {
            self.review_selected = self
                .review_view
                .get(pos)
                .or_else(|| self.review_view.last())
                .copied();
        }
    }

    fn batch_triage_review(&mut self, keep: bool) {
        if self.snapshot.parse_locked {
            return;
        }
        let mut ids = Vec::new();
        let mut ops = Vec::new();
        for &idx in &self.review_view {
            let item = &self.snapshot.review[idx];
            if self.review_checked.contains(&item.id) {
                ids.push(item.id.clone());
                ops.push(if keep {
                    item.keep_op.clone()
                } else {
                    item.remove_op.clone()
                });
            }
        }
        if ops.is_empty() {
            return;
        }
        let count = ops.len();
        let (kind, verb) = if keep {
            (ChangeKind::Kept, "Kept")
        } else {
            (ChangeKind::Removed, "Removed")
        };
        let noun = if count == 1 { "rule" } else { "rules" };
        if self.mutate(
            kind,
            vec![StoreOp::Batch(ops)],
            format!("{verb} {count} {noun}"),
        ) {
            for id in ids {
                self.review_checked.remove(&id);
            }
        }
    }
}

fn handle_shortcut(event: keyboard::Event, captured: bool) -> Option<Message> {
    if let keyboard::Event::ModifiersChanged(modifiers) = event {
        return Some(Message::ModifiersChanged(modifiers.shift()));
    }
    let keyboard::Event::KeyPressed { key, modifiers, .. } = event else {
        return None;
    };
    if modifiers.command() {
        return match key.as_ref() {
            Key::Character("1") => Some(Message::SwitchScreen(Screen::Activity)),
            Key::Character("2") => Some(Message::SwitchScreen(Screen::Review)),
            Key::Character("3") => Some(Message::SwitchScreen(Screen::Dictionary)),
            Key::Character("4") => Some(Message::SwitchScreen(Screen::Settings)),
            Key::Character("+") | Key::Character("=") => Some(Message::ZoomIn),
            Key::Character("-") => Some(Message::ZoomOut),
            Key::Character("0") => Some(Message::ZoomReset),
            Key::Character(c) if !captured && c.eq_ignore_ascii_case("z") && modifiers.shift() => {
                Some(Message::RedoLast)
            }
            Key::Character(c) if !captured && c.eq_ignore_ascii_case("z") => {
                Some(Message::UndoLast)
            }
            Key::Character(c) if !captured && c.eq_ignore_ascii_case("y") => {
                Some(Message::RedoLast)
            }
            _ => None,
        };
    }
    if matches!(key.as_ref(), Key::Named(Named::Tab)) && !modifiers.alt() && !modifiers.control() {
        return if modifiers.shift() {
            Some(Message::FocusPrevious)
        } else {
            Some(Message::FocusNext)
        };
    }
    if captured || modifiers.alt() || modifiers.control() {
        return None;
    }
    match key.as_ref() {
        Key::Named(Named::Escape) => Some(Message::EscapePressed),
        Key::Named(Named::ArrowDown) => Some(Message::MoveSelection(1)),
        Key::Named(Named::ArrowUp) => Some(Message::MoveSelection(-1)),
        Key::Named(Named::Space) => Some(Message::ReviewToggleSelectedCheck),
        Key::Named(Named::Delete) => Some(Message::ReviewRemoveSelected),
        Key::Character("?") => Some(Message::ToggleHelp),
        Key::Character(c) if c.eq_ignore_ascii_case("k") => Some(Message::ReviewKeepSelected),
        Key::Character(c) if c.eq_ignore_ascii_case("d") => Some(Message::ReviewRemoveSelected),
        Key::Character(c) => {
            let lower = c.to_ascii_lowercase();
            let ch = lower.chars().next();
            match ch {
                Some(ch @ ('b' | 'a' | 'w' | 'v' | 'x' | 'p')) if lower.len() == 1 => {
                    Some(Message::ActivityActionKey(ch))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

pub fn page_header<'a>(
    p: &AppPalette,
    title: &'a str,
    trailing: Option<Element<'a, Message>>,
) -> Element<'a, Message> {
    let mut r = row![typo::heading_18(title)]
        .spacing(10)
        .align_y(Alignment::Center);
    r = r.push(space::horizontal());
    if let Some(t) = trailing {
        r = r.push(t);
    }
    let bar = container(r)
        .width(Fill)
        .height(HEADER_H)
        .padding([0, 20])
        .align_y(Alignment::Center);
    column![bar, h_divider(p)].into()
}

pub fn underline_tab<'a>(
    p: &AppPalette,
    label: String,
    active: bool,
    on_press: Message,
) -> Element<'a, Message> {
    underline_tab_dot(p, label, active, None, on_press)
}

pub fn underline_tab_dot<'a>(
    p: &AppPalette,
    label: String,
    active: bool,
    dot: Option<Color>,
    on_press: Message,
) -> Element<'a, Message> {
    let text_el = if active {
        typo::button_13(label)
    } else {
        typo::body_13(label)
    };
    let mut top = row![text_el].spacing(5).align_y(Alignment::Center);
    if let Some(c) = dot {
        top = top.push(status_dot(c));
    }
    let inner = column![
        container(top).padding([7, 8]),
        container(space::horizontal().width(24).height(2)).style(tab_indicator_fn(p, active)),
    ]
    .align_x(Alignment::Center);

    button(inner)
        .padding(0)
        .style(tab_button_style(p, active))
        .on_press(on_press)
        .into()
}

pub fn diff_inline<'a>(
    p: &AppPalette,
    raw: &str,
    tone_color: Color,
    large: bool,
) -> Element<'a, Message> {
    if let Some((before, after)) = raw.split_once(" → ").or_else(|| raw.split_once(" -> ")) {
        let left = if large {
            typo::heading_18(before.to_string())
        } else {
            typo::body_14(before.to_string())
        }
        .color(p.muted);

        let right = if large {
            typo::heading_18(after.to_string())
        } else {
            typo::body_14_strong(after.to_string())
        }
        .color(tone_color);

        row![
            left,
            icons::icon(icons::ARROW_RIGHT, if large { 15.0 } else { 12.0 }, p.muted),
            right,
        ]
        .spacing(6)
        .align_y(Alignment::Center)
        .into()
    } else if large {
        typo::heading_18(raw.to_string()).color(tone_color).into()
    } else {
        typo::body_14_strong(raw.to_string())
            .color(tone_color)
            .into()
    }
}

pub fn kv_row<'a>(p: &AppPalette, label: &'a str, val: &str) -> Element<'a, Message> {
    row![
        typo::meta_12(label).color(p.muted).width(72),
        typo::body_13_strong(val.to_string()).color(p.text).width(Fill),
    ]
    .align_y(Alignment::Center)
    .into()
}

pub fn status_dot<'a>(color: Color) -> Element<'a, Message> {
    container(space::horizontal().width(6).height(6))
        .style(move |_| dot_circle_style(color))
        .into()
}

pub fn status_inline<'a>(dot_color: Color, label: &str, text_color: Color) -> Element<'a, Message> {
    row![
        status_dot(dot_color),
        typo::body_13(label.to_string()).color(text_color),
    ]
    .spacing(7)
    .align_y(Alignment::Center)
    .into()
}

pub fn empty_state<'a>(
    p: &AppPalette,
    title: &str,
    hint: &str,
) -> Element<'a, Message> {
    container(
        column![
            typo::body_14_strong(title.to_string()).color(p.text),
            typo::body_13(hint.to_string()).color(p.muted),
        ]
        .spacing(4)
        .align_x(Alignment::Center)
        .max_width(380),
    )
    .width(Fill)
    .height(Fill)
    .padding(36)
    .center_x(Fill)
    .center_y(Fill)
    .into()
}

pub fn styled_scroll<'a>(
    p: &AppPalette,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    styled_scroll_inner(p, None, content)
}

pub fn styled_scroll_with_id<'a>(
    p: &AppPalette,
    id: &'static str,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    styled_scroll_inner(p, Some(Id::new(id)), content)
}

fn styled_scroll_inner<'a>(
    p: &AppPalette,
    id: Option<Id>,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    let mut s = scrollable(content)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(6)
                .scroller_width(6)
                .margin(2)
                .spacing(0),
        ))
        .style(scrollable_style(p))
        .width(Fill)
        .height(Fill);
    if let Some(id) = id {
        s = s.id(id);
    }
    s.into()
}

pub fn tooltip_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = tooltip_style(p);
    move |_| style
}

pub fn maybe_locked_tooltip<'a>(
    p: &AppPalette,
    el: Element<'a, Message>,
    locked: bool,
    reason: &'static str,
) -> Element<'a, Message> {
    if locked {
        tooltip(
            el,
            container(typo::meta_12(reason)).padding([5, 8]).style(tooltip_fn(p)),
            tooltip::Position::Top,
        )
        .into()
    } else {
        el
    }
}

pub fn clearable_filter_input<'a, F>(
    p: &AppPalette,
    placeholder: &'a str,
    value: &str,
    on_input: F,
    on_clear: Message,
    width: Length,
) -> Element<'a, Message>
where
    F: Fn(String) -> Message + 'a,
{
    let mut r = row![
        icons::icon(icons::SEARCH, 13.0, p.muted),
        bypass_text_input(placeholder, value)
            .on_input(on_input)
            .padding([6, 4])
            .size(typo::INPUT_SIZE)
            .width(Fill)
            .style(borderless_input_style(p)),
    ]
    .spacing(4)
    .align_y(Alignment::Center);

    if !value.is_empty() {
        r = r.push(
            button(icons::icon(icons::CLOSE, 12.0, p.muted))
                .padding([4, 4])
                .style(ghost_button_style(p))
                .on_press(on_clear),
        );
    }

    container(r)
        .width(width)
        .padding(Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 10.0,
        })
        .align_y(Alignment::Center)
        .style(search_box_fn(p))
        .into()
}

pub fn h_hairline<'a>(p: &AppPalette) -> Element<'a, Message> {
    rule::horizontal(1).style(hairline_rule_style(p)).into()
}

pub fn h_divider<'a>(p: &AppPalette) -> Element<'a, Message> {
    rule::horizontal(1).style(divider_rule_style(p)).into()
}

pub fn v_divider<'a>(p: &AppPalette) -> Element<'a, Message> {
    rule::vertical(1).style(divider_rule_style(p)).into()
}

pub fn list_row_fn(
    p: &AppPalette,
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    list_row_style(p, selected)
}

pub fn sidebar_surface_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = sidebar_surface_style(p);
    move |_| style
}

pub fn pane_surface_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = pane_surface_style(p);
    move |_| style
}

pub fn footer_bar_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = footer_bar_style(p);
    move |_| style
}

pub fn banner_strip_fn(
    p: &AppPalette,
    error: bool,
) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = banner_strip_style(p, error);
    move |_| style
}

pub fn pref_group_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = pref_group_style(p);
    move |_| style
}

pub fn tab_indicator_fn(
    p: &AppPalette,
    active: bool,
) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = tab_indicator_style(p, active);
    move |_| style
}

pub fn row_container_fn(
    p: &AppPalette,
    selected: bool,
) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = row_container_style(p, selected);
    move |_| style
}

pub fn row_inner_button_fn(
    p: &AppPalette,
    selected: bool,
) -> impl Fn(&Theme, button::Status) -> button::Style {
    row_inner_button_style(p, selected)
}

pub fn search_box_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = search_box_style(p);
    move |_| style
}

pub fn segmented_track_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = segmented_track_style(p);
    move |_| style
}

pub fn mono_box_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = mono_box_style(p);
    move |_| style
}

pub fn batch_bar_fn(p: &AppPalette) -> impl Fn(&Theme) -> iced::widget::container::Style {
    let style = batch_bar_style(p);
    move |_| style
}

pub fn primary_btn(p: &AppPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    primary_button_style(p)
}

pub fn danger_btn(p: &AppPalette) -> impl Fn(&Theme, button::Status) -> button::Style {
    danger_button_style(p)
}

fn empty_fallback_snapshot() -> UiSnapshot {
    UiSnapshot {
        parse_locked: true,
        parse_error: Some("Could not load config".to_string()),
        env_warnings: Vec::new(),
        enabled: true,
        vi_lotus: false,
        lotus_installed: false,
        fcitx5_running: false,
        ibus_running: false,
        last_refresh_ms: 0,
        mode_summary: "balanced US+UK".to_string(),
        undo_summary: "step · 5s".to_string(),
        last_app: None,
        brain_words: 0,
        brain_fixes: 0,
        brain_blocks: 0,
        day_fixes: 0,
        day_undone: 0,
        day_by_hand: 0,
        activity: Vec::new(),
        review: Vec::new(),
        review_hidden: 0,
        dict: Vec::new(),
        dict_counts: [0; 5],
        settings_rows: Vec::new(),
        settings_values: Default::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_review_item(
        id: &str,
        section: ReviewSection,
        kind_noun: &'static str,
        title: &str,
        hits: u32,
        added_ms: u64,
        app: Option<&str>,
    ) -> ReviewItem {
        let dummy = StoreOp::DismissStaged {
            queue: "word".to_string(),
            key: id.to_string(),
        };
        ReviewItem {
            id: id.to_string(),
            section,
            type_badge: kind_noun.to_string(),
            kind_noun,
            title: title.to_string(),
            item_label: title.to_string(),
            lang_label: "English (en)".to_string(),
            problem: String::new(),
            source: "Typed 3× without fixing".to_string(),
            detail: "typed 3×".to_string(),
            warning: None,
            added_ms,
            last_hit_ms: None,
            hits,
            strikes: 0,
            seen_apps: app.into_iter().map(str::to_string).collect(),
            keep_effect: String::new(),
            remove_effect: String::new(),
            keep_op: dummy.clone(),
            remove_op: dummy,
        }
    }

    fn mk_test_app(items: Vec<ReviewItem>) -> App {
        let mut snap = empty_fallback_snapshot();
        snap.parse_locked = false;
        snap.review = items;
        let palette = AppPalette::neutral_dark("Test");
        let iced_theme = palette.to_iced_theme();
        let mut app = App {
            config_dir: PathBuf::from("/tmp"),
            log_dir: PathBuf::from("/tmp"),
            snapshot: snap,
            screen: Screen::Review,
            settings_tab: SettingsTab::Typing,
            theme_choice: ThemeChoice::Dark,
            system_mode: iced::theme::Mode::Dark,
            palette,
            iced_theme,
            base_scale: 1.0,
            zoom_offset: 0.0,
            persist_zoom: false,
            shift_held: false,
            help_open: false,
            env_banner_dismissed: false,
            toast: None,
            toast_set_ms: 0,
            history: Vec::new(),
            next_change_id: 1,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            activity_layout: ActivityLayout::List,
            activity_pane: ActivityPane::AutoFixes,
            activity_filter: ActivityFilter::All,
            activity_search: String::new(),
            activity_view: Vec::new(),
            activity_selected: None,
            activity_app_picker: None,
            review_tab: ReviewTab::Queue,
            review_filter: ReviewFilter::All,
            review_sort: ReviewSort::Attention,
            review_unused_only: false,
            review_search: String::new(),
            review_view: Vec::new(),
            review_selected: None,
            review_checked: BTreeSet::new(),
            review_check_anchor: None,
            changes_screen_filter: None,
            dict_section: DictSection::Words,
            dict_filter: String::new(),
            dict_view: Vec::new(),
            dict_selected: None,
            dict_tool_open: false,
            dict_tool_tab: DictToolTab::Explain,
            dict_add_open: false,
            dict_form: Form::new(DictSection::Words),
            dict_edit_delete_op: None,
            dict_form_error: None,
            dict_delete_confirm: None,
            explain_input: String::new(),
            explain_output: Vec::new(),
            playground: String::new(),
            num_drafts: BTreeMap::new(),
            num_errors: BTreeMap::new(),
        };
        app.rebuild_review_view();
        app
    }

    #[test]
    fn review_filter_sorts_and_search_work() {
        let items = vec![
            mk_review_item("w1", ReviewSection::Learned, "Word", "zebra", 3, 100, Some("kitty")),
            mk_review_item("f1", ReviewSection::Learned, "Fix", "teh → the", 0, 300, Some("firefox")),
            mk_review_item("b1", ReviewSection::Blocked, "Block", "anh → an", 0, 200, None),
            mk_review_item("a1", ReviewSection::Almost, "Word", "alpha", 2, 400, Some("antigravity")),
        ];
        let mut app = mk_test_app(items);
        assert_eq!(app.review_view, vec![0, 1, 2, 3]);

        app.review_filter = ReviewFilter::Words;
        app.rebuild_review_view();
        assert_eq!(app.review_view, vec![0]);

        app.review_filter = ReviewFilter::Fixes;
        app.rebuild_review_view();
        assert_eq!(app.review_view, vec![1]);

        app.review_filter = ReviewFilter::Blocked;
        app.rebuild_review_view();
        assert_eq!(app.review_view, vec![2]);

        app.review_filter = ReviewFilter::Almost;
        app.rebuild_review_view();
        assert_eq!(app.review_view, vec![3]);

        app.review_filter = ReviewFilter::All;
        app.review_unused_only = true;
        app.review_sort = ReviewSort::Alpha;
        app.rebuild_review_view();
        assert_eq!(app.review_view, vec![2, 1]);

        app.review_unused_only = false;
        app.review_sort = ReviewSort::MostUsed;
        app.rebuild_review_view();
        assert_eq!(app.review_view, vec![0, 3, 2, 1]);

        app.review_search = "kitty".to_string();
        app.rebuild_review_view();
        assert_eq!(app.review_view, vec![0]);

        let detail_word = crate::views::review::compact_review_detail(&app.snapshot.review[0]);
        assert_eq!(detail_word, "Typed 3× · 3×");
        let detail_fix = crate::views::review::compact_review_detail(&app.snapshot.review[1]);
        assert_eq!(detail_fix, "Typed 3× · unused");
        let detail_almost = crate::views::review::compact_review_detail(&app.snapshot.review[3]);
        assert_eq!(detail_almost, "Almost · 2×");
    }

    #[test]
    fn dictionary_selection_and_tool_drawer_work() {
        let mut app = mk_test_app(Vec::new());
        app.screen = Screen::Dictionary;
        app.snapshot.dict = vec![
            smartkey_ui::types::DictRow {
                section: DictSection::Words,
                cols: vec!["addon".into(), "en".into(), "learned: typed 3×".into(), "0".into()],
                haystack: "addon".into(),
                label: "addon".into(),
                delete_op: StoreOp::DismissStaged {
                    queue: "word".into(),
                    key: "addon".into(),
                },
            },
            smartkey_ui::types::DictRow {
                section: DictSection::Fixes,
                cols: vec!["teh".into(), "the".into(), "-".into(), "en".into(), "you".into(), "2".into()],
                haystack: "teh the".into(),
                label: "teh → the".into(),
                delete_op: StoreOp::DismissStaged {
                    queue: "fix".into(),
                    key: "teh".into(),
                },
            },
        ];
        app.rebuild_dict_view();
        assert_eq!(app.dict_view, vec![0]);
        assert_eq!(app.dict_selected, Some(0));
        assert!(!app.dict_tool_open);

        let _ = app.update(Message::DictToggleToolPanel);
        assert!(app.dict_tool_open);
        assert_eq!(app.dict_tool_tab, DictToolTab::Explain);

        let _ = app.update(Message::DictToolTabChanged(DictToolTab::Playground));
        assert_eq!(app.dict_tool_tab, DictToolTab::Playground);

        let _ = app.update(Message::EscapePressed);
        assert!(!app.dict_tool_open);

        let _ = app.update(Message::DictSectionChanged(DictSection::Fixes));
        assert_eq!(app.dict_view, vec![1]);
        assert_eq!(app.dict_selected, Some(1));
    }

    fn temp_test_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("smartkey_gui_test_{tag}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn refresh_anchors_selection_by_identity() {
        use smartkey_core::{DiagnosticEvent, DiagnosticsConfig, EventLog, MatchKind};

        let dir = temp_test_dir("refresh_anchor");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(dir.join("rules.toml"), "[settings]\nenabled = true\n").unwrap();

        let now = current_epoch_ms();
        let diag = DiagnosticsConfig {
            event_log: true,
            ..Default::default()
        };
        let mut log = EventLog::new();
        log.set_dir(Some(log_dir.clone()));
        log.set_app(Some("kitty"));
        log.record_at(
            &diag,
            "en",
            &DiagnosticEvent::AutocorrectApplied {
                typed: "teh".into(),
                applied: "the".into(),
                kind: MatchKind::UserCorrectionRule,
                total_count: 1,
            },
            now.saturating_sub(3000),
        );
        log.record_at(
            &diag,
            "en",
            &DiagnosticEvent::AutocorrectApplied {
                typed: "adn".into(),
                applied: "and".into(),
                kind: MatchKind::UserCorrectionRule,
                total_count: 1,
            },
            now.saturating_sub(2000),
        );

        let (mut app, _) = App::new(LaunchConfig {
            config_dir: dir.clone(),
            log_dir: log_dir.clone(),
            scale_override: Some(1.0),
            initial_screen: Screen::Activity,
        });
        let teh_idx = app
            .snapshot
            .activity
            .iter()
            .position(|r| r.change.contains("teh"))
            .unwrap();
        let _ = app.update(Message::ActivitySelect(teh_idx));

        // Append a newer event: newest-first shifts all indices!
        log.record_at(
            &diag,
            "en",
            &DiagnosticEvent::AutocorrectApplied {
                typed: "wiht".into(),
                applied: "with".into(),
                kind: MatchKind::UserCorrectionRule,
                total_count: 1,
            },
            now.saturating_sub(1000),
        );
        app.refresh();

        let selected = app
            .activity_selected
            .and_then(|i| app.snapshot.activity.get(i))
            .unwrap();
        assert!(selected.change.contains("teh"), "got {}", selected.change);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn superseded_history_blocked_and_undo_synced() {
        let dir = temp_test_dir("superseded");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(dir.join("rules.toml"), "[settings]\nenabled = true\n").unwrap();

        let mut app = mk_test_app(Vec::new());
        app.config_dir = dir.clone();
        app.log_dir = log_dir;
        app.screen = Screen::Settings;
        app.refresh();

        assert!(app.mutate(
            ChangeKind::Changed,
            vec![StoreOp::SetSetting {
                key: "settings.aggressiveness".to_string(),
                value: "aggressive".to_string(),
            }],
            "Strength: Eager".to_string(),
        ));
        assert!(app.mutate(
            ChangeKind::Changed,
            vec![StoreOp::SetSetting {
                key: "settings.aggressiveness".to_string(),
                value: "conservative".to_string(),
            }],
            "Strength: Careful".to_string(),
        ));
        assert_eq!(app.history.len(), 2);
        assert!(is_change_superseded(&app.history, 0));
        assert!(!is_change_superseded(&app.history, 1));

        // Attempting to revert superseded entry 0 must fail cleanly
        let first_id = app.history[0].id;
        let _ = app.update(Message::ToggleHistoryEntry(first_id));
        assert!(!app.history[0].reverted);
        assert!(app.toast.as_ref().unwrap().text.contains("Superseded"));

        // Reverting head entry 1 removes it from undo_stack and puts it on redo_stack
        let head_id = app.history[1].id;
        let _ = app.update(Message::ToggleHistoryEntry(head_id));
        assert!(app.history[1].reverted);
        assert!(!app.undo_stack.contains(&head_id));
        assert!(app.redo_stack.contains(&head_id));
        assert!(!is_change_superseded(&app.history, 0));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn escape_respects_captured_and_dismisses_layers() {
        let kb_esc = keyboard::Event::KeyPressed {
            key: Key::Named(Named::Escape),
            modified_key: Key::Named(Named::Escape),
            physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Escape),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::empty(),
            text: None,
            repeat: false,
        };
        assert!(handle_shortcut(kb_esc.clone(), true).is_none());
        assert!(matches!(
            handle_shortcut(kb_esc, false),
            Some(Message::EscapePressed)
        ));

        let mut app = mk_test_app(Vec::new());
        app.help_open = true;
        app.review_checked.insert("r1".into());
        let _ = app.update(Message::EscapePressed);
        assert!(!app.help_open);
        assert!(app.review_checked.contains("r1"));
        let _ = app.update(Message::EscapePressed);
        assert!(app.review_checked.is_empty());
    }

    #[test]
    fn noop_mutation_does_not_record_history() {
        let dir = temp_test_dir("noop");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(dir.join("rules.toml"), "[settings]\nenabled = true\n").unwrap();

        let mut app = mk_test_app(Vec::new());
        app.config_dir = dir.clone();
        app.log_dir = log_dir;
        app.refresh();

        assert!(!app.mutate(
            ChangeKind::Changed,
            vec![StoreOp::SetSetting {
                key: "settings.enabled".to_string(),
                value: "true".to_string(),
            }],
            "Turned SmartKey on".to_string(),
        ));
        assert!(app.history.is_empty());
        assert!(app.toast.as_ref().unwrap().text.contains("Already set"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn numeric_draft_validates_range_and_preserves_invalid_input() {
        let dir = temp_test_dir("num_draft");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(dir.join("rules.toml"), "[settings]\nundo_window_ms = 5000\n").unwrap();

        let mut app = mk_test_app(Vec::new());
        app.config_dir = dir.clone();
        app.log_dir = log_dir;
        app.refresh();

        let _ = app.update(Message::NumberDraftChanged(
            "settings.undo_window_ms".into(),
            "9999999".into(),
        ));
        let _ = app.update(Message::NumberDraftCommit {
            key: "settings.undo_window_ms".into(),
            min: 100.0,
            max: 60_000.0,
            decimals: 0,
            unit: "ms",
            label: "Undo window",
        });
        assert!(app.num_errors.contains_key("settings.undo_window_ms"));
        assert_eq!(
            app.num_drafts.get("settings.undo_window_ms").map(String::as_str),
            Some("9999999")
        );

        let _ = app.update(Message::NumberDraftChanged(
            "settings.undo_window_ms".into(),
            "1500".into(),
        ));
        let _ = app.update(Message::NumberDraftCommit {
            key: "settings.undo_window_ms".into(),
            min: 100.0,
            max: 60_000.0,
            decimals: 0,
            unit: "ms",
            label: "Undo window",
        });
        assert!(!app.num_errors.contains_key("settings.undo_window_ms"));
        assert!(!app.num_drafts.contains_key("settings.undo_window_ms"));
        assert_eq!(
            app.snapshot.settings_values.get("settings.undo_window_ms").map(String::as_str),
            Some("1500")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dict_form_validates_lang_preserves_input_and_edits() {
        let dir = temp_test_dir("dict_edit");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(dir.join("rules.toml"), "[settings]\nenabled = true\n").unwrap();

        let mut app = mk_test_app(Vec::new());
        app.config_dir = dir.clone();
        app.log_dir = log_dir;
        app.screen = Screen::Dictionary;
        app.refresh();

        let _ = app.update(Message::DictToggleAddForm);
        assert!(app.dict_add_open);
        let _ = app.update(Message::DictFormFieldChanged(0, "acme".into()));
        let _ = app.update(Message::DictFormFieldChanged(1, "engish".into()));
        let _ = app.update(Message::DictFormSubmit);
        // Invalid language stays open with error & preserves input
        assert!(app.dict_add_open);
        assert!(app.dict_form_error.as_ref().unwrap().contains("engish"));
        assert_eq!(app.dict_form.value(0), "acme");

        // Fix language and save
        let _ = app.update(Message::DictFormFieldChanged(1, "en".into()));
        let _ = app.update(Message::DictFormSubmit);
        assert!(!app.dict_add_open);
        assert_eq!(app.dict_view.len(), 1);

        // Edit the row cleanly
        let row_idx = app.dict_view[0];
        let _ = app.update(Message::DictEditRow(row_idx));
        assert!(app.dict_add_open);
        assert!(app.dict_edit_delete_op.is_some());
        let _ = app.update(Message::DictFormFieldChanged(0, "acmecorp".into()));
        let _ = app.update(Message::DictFormSubmit);
        assert!(!app.dict_add_open);
        assert_eq!(app.dict_view.len(), 1);
        assert_eq!(app.snapshot.dict[app.dict_view[0]].cols[0], "acmecorp");
        assert_eq!(app.snapshot.dict[app.dict_view[0]].label, "word \"acmecorp\"");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn review_shift_range_and_section_triage_work() {
        let items = vec![
            mk_review_item("w1", ReviewSection::Learned, "Word", "one", 1, 100, None),
            mk_review_item("w2", ReviewSection::Learned, "Word", "two", 1, 200, None),
            mk_review_item("w3", ReviewSection::Learned, "Word", "three", 1, 300, None),
        ];
        let mut app = mk_test_app(items);
        let _ = app.update(Message::ReviewToggleCheck("w1".into()));
        app.shift_held = true;
        let _ = app.update(Message::ReviewToggleCheck("w3".into()));
        assert_eq!(app.review_checked.len(), 3);

        // Move selection across Dictionary & Activity too
        let _ = app.update(Message::MoveSelection(1));
        assert_eq!(app.review_selected, Some(1));
    }

    #[test]
    fn is_valid_lang_code_accepts_iso_tags_and_rejects_invalid() {
        for valid in [
            "en", "vi", "es", "fr", "de", "pt", "ja", "fil", "yue", "zh-Hans", "pt-BR",
            "en_US", "es-419", "sr-Latn-RS", " De ",
        ] {
            assert!(is_valid_lang_code(valid), "expected valid: {valid:?}");
        }
        for invalid in [
            "", "   ", "a", "engish", "english", "12", "e1", "en-", "-en", "en--us",
            "en__us", "en us", "../en", "en/vi", "en:word", "en-1", "é",
        ] {
            assert!(!is_valid_lang_code(invalid), "expected invalid: {invalid:?}");
        }
    }

    #[test]
    fn dict_form_accepts_extended_iso_lang_codes() {
        let dir = temp_test_dir("dict_iso_langs");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        std::fs::write(dir.join("rules.toml"), "[settings]\nenabled = true\n").unwrap();

        let mut app = mk_test_app(Vec::new());
        app.config_dir = dir.clone();
        app.log_dir = log_dir;
        app.screen = Screen::Dictionary;
        app.refresh();

        for (word, lang) in [("danke", "de"), ("obrigado", "pt"), ("pinyin", "zh-Hans")] {
            let _ = app.update(Message::DictToggleAddForm);
            let _ = app.update(Message::DictFormFieldChanged(0, word.into()));
            let _ = app.update(Message::DictFormFieldChanged(1, lang.into()));
            let _ = app.update(Message::DictFormSubmit);
            assert!(
                !app.dict_add_open,
                "expected {lang:?} to succeed, got error: {:?}",
                app.dict_form_error
            );
        }
        assert_eq!(app.dict_view.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_app_profile_blocked_when_parse_locked() {
        let dir = temp_test_dir("app_profile_locked");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let raw_broken = "[settings\nenabled = true\n";
        std::fs::write(dir.join("rules.toml"), raw_broken).unwrap();

        let (mut app, _) = App::new(LaunchConfig {
            config_dir: dir.clone(),
            log_dir,
            scale_override: Some(1.0),
            initial_screen: Screen::Settings,
        });
        assert!(app.snapshot.parse_locked);

        let _ = app.update(Message::SetAppProfile {
            app: "firefox".into(),
            profile: Some(AppProfile::Bypass),
        });
        assert!(app.history.is_empty());
        assert!(app.undo_stack.is_empty());
        assert_eq!(
            std::fs::read_to_string(dir.join("rules.toml")).unwrap(),
            raw_broken
        );
        assert!(app
            .toast
            .as_ref()
            .is_some_and(|t| t.error && t.text.contains("syntax error")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn help_overlay_blocks_actions_failed_undo_retains_stack_and_dict_edit_keeps_stats() {
        let dir = temp_test_dir("gui_wave3");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        {
            let mut store = smartkey_core::RuleStore::load_or_init(
                dir.join("rules.toml"),
                dir.join("learner_state.json"),
                smartkey_core::Preset::Balanced,
            )
            .unwrap();
            store
                .set_user_correction(&LangId::en(), "teh", "the")
                .unwrap();
            store.add_user_telex_passthrough("aur").unwrap();
            let stat_key = smartkey_core::RuleStore::stat_key_fix("en", "teh");
            store.state_mut().rule_stats.insert(
                stat_key,
                smartkey_core::RuleStat {
                    origin: smartkey_core::RuleOrigin::ManualFix2x,
                    created_epoch_ms: 1000,
                    last_hit_epoch_ms: Some(2000),
                    hits: 7,
                },
            );
            store.flush_state().unwrap();
        }
        let (mut app, _) = App::new(LaunchConfig {
            config_dir: dir.clone(),
            log_dir,
            scale_override: Some(1.0),
            initial_screen: Screen::Review,
        });

        // 1. Help overlay blocks Review triage, checkbox toggle, and selection movement:
        app.review_selected = Some(0);
        app.help_open = true;
        let rev_len_before = app.snapshot.review.len();
        let _ = app.update(Message::ReviewRemoveSelected);
        assert_eq!(app.snapshot.review.len(), rev_len_before);
        let _ = app.update(Message::ReviewToggleSelectedCheck);
        assert!(app.review_checked.is_empty());
        let _ = app.update(Message::MoveSelection(1));
        assert_eq!(app.review_selected, Some(0));
        app.screen = Screen::Activity;
        let _ = app.update(Message::ActivityActionKey('b'));
        assert!(app.history.is_empty());
        app.help_open = false;

        // 2a. Re-saving unchanged fix keeps `rule_stats` intact and skips Batch(DeleteRule, SetFix):
        app.screen = Screen::Dictionary;
        app.dict_section = DictSection::Fixes;
        app.refresh();
        let fix_idx = app.dict_view[0];
        app.dict_selected = Some(fix_idx);
        let _ = app.update(Message::DictEditRow(fix_idx));
        let _ = app.update(Message::DictFormSubmit);
        let unchanged = smartkey_core::RuleStore::load_readonly_or_default(
            dir.join("rules.toml"),
            dir.join("learner_state.json"),
            smartkey_core::Preset::Balanced,
        )
        .unwrap()
        .0;
        let stat_key = smartkey_core::RuleStore::stat_key_fix("en", "teh");
        assert_eq!(unchanged.state().rule_stats.get(&stat_key).map(|s| s.hits), Some(7));
        assert!(app.undo_stack.is_empty());

        // 2b. Editing a fix's replacement emits single SetFix (not Batch) and resets hits on target change:
        let _ = app.update(Message::DictEditRow(fix_idx));
        let _ = app.update(Message::DictFormFieldChanged(1, "them".into()));
        let _ = app.update(Message::DictFormSubmit);
        assert!(matches!(
            app.history.last().map(|e| e.forward_ops.as_slice()),
            Some([StoreOp::SetFix { .. }])
        ));
        let reloaded = smartkey_core::RuleStore::load_readonly_or_default(
            dir.join("rules.toml"),
            dir.join("learner_state.json"),
            smartkey_core::Preset::Balanced,
        )
        .unwrap()
        .0;
        assert_eq!(reloaded.compiled().corrections.get("teh").map(String::as_str), Some("them"));
        assert_eq!(reloaded.state().rule_stats.get(&stat_key).map(|s| s.hits), Some(0));

        // 2c. Failed TelexKeep edit rolls back atomically so original `"aur"` stays on disk:
        app.dict_section = DictSection::TelexKeep;
        app.refresh();
        let pt_idx = app.dict_view[0];
        app.dict_selected = Some(pt_idx);
        let _ = app.update(Message::DictEditRow(pt_idx));
        let _ = app.update(Message::DictFormFieldChanged(0, "nước".into()));
        let _ = app.update(Message::DictFormSubmit);
        assert!(app.toast.as_ref().is_some_and(|t| t.error));
        let reloaded_pt = smartkey_core::RuleStore::load_readonly_or_default(
            dir.join("rules.toml"),
            dir.join("learner_state.json"),
            smartkey_core::Preset::Balanced,
        )
        .unwrap()
        .0;
        assert!(reloaded_pt.compiled().telex_passthrough.contains("aur"));
        assert_eq!(app.undo_stack.len(), 1);

        // 3. Failed undo retains the entry on `undo_stack`:
        assert_eq!(app.undo_stack.len(), 1);
        let broken = "[settings\nenabled = true\n";
        std::fs::write(dir.join("rules.toml"), broken).unwrap();
        app.refresh();
        assert!(app.snapshot.parse_locked);
        let _ = app.update(Message::UndoLast);
        assert_eq!(app.undo_stack.len(), 1);
        assert!(app.toast.as_ref().is_some_and(|t| t.error));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screen_switch_clears_dict_add_and_drafts_help_blocks_nav_and_int_rejects_float() {
        let dir = temp_test_dir("cycle8_modal_draft");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let (mut app, _) = App::new(LaunchConfig {
            config_dir: dir.clone(),
            log_dir,
            scale_override: Some(1.0),
            initial_screen: Screen::Dictionary,
        });

        // 1. Leaving Dictionary while dict_add_open closes it and unblocks other screens.
        app.dict_add_open = true;
        assert!(app.has_modal_overlay());
        let _ = app.update(Message::SwitchScreen(Screen::Review));
        assert_eq!(app.screen, Screen::Review);
        assert!(!app.dict_add_open);
        assert!(!app.has_modal_overlay());

        // 2. Help overlay blocks screen switches and focus navigation.
        app.help_open = true;
        let _ = app.update(Message::SwitchScreen(Screen::Settings));
        assert_eq!(app.screen, Screen::Review);
        let _ = app.update(Message::OpenSettingsTab(SettingsTab::Apps));
        assert_eq!(app.screen, Screen::Review);
        let _ = app.update(Message::ToggleEnabled);
        assert!(app.snapshot.enabled);
        let _ = app.update(Message::FocusNext);
        let _ = app.update(Message::FocusPrevious);
        app.help_open = false;

        // 3. Reverting draft to saved value or leaving Settings clears num_drafts.
        let _ = app.update(Message::SwitchScreen(Screen::Settings));
        let key = "learning.fix_threshold".to_string();
        let saved = app.snapshot.settings_values.get(&key).cloned().unwrap();
        let _ = app.update(Message::NumberDraftChanged(key.clone(), "4".into()));
        assert!(app.num_drafts.contains_key(&key));
        let _ = app.update(Message::NumberDraftChanged(key.clone(), saved.clone()));
        assert!(!app.num_drafts.contains_key(&key));
        let _ = app.update(Message::NumberDraftChanged(key.clone(), "4".into()));
        let _ = app.update(Message::SwitchScreen(Screen::Activity));
        assert!(app.num_drafts.is_empty());

        // 4. Integer setting rejects fractional float while accepting integers and decimal settings accept floats.
        let _ = app.update(Message::SwitchScreen(Screen::Settings));
        let _ = app.update(Message::NumberDraftChanged(key.clone(), "2.7".into()));
        let _ = app.update(Message::NumberDraftCommit {
            key: key.clone(),
            min: 1.0,
            max: 5.0,
            decimals: 0,
            unit: "x",
            label: "Fixes before learning",
        });
        assert!(app.num_errors.contains_key(&key));
        assert_eq!(
            app.snapshot.settings_values.get(&key).map(String::as_str),
            Some(saved.as_str())
        );
        let _ = app.update(Message::NumberDraftChanged(key.clone(), "3".into()));
        let _ = app.update(Message::NumberDraftCommit {
            key: key.clone(),
            min: 1.0,
            max: 5.0,
            decimals: 0,
            unit: "x",
            label: "Fixes before learning",
        });
        assert!(!app.num_errors.contains_key(&key));
        assert_eq!(
            app.snapshot.settings_values.get(&key).map(String::as_str),
            Some("3")
        );

        let band_key = "diagnostics.near_miss_band".to_string();
        let _ = app.update(Message::NumberDraftChanged(band_key.clone(), "0.35".into()));
        let _ = app.update(Message::NumberDraftCommit {
            key: band_key.clone(),
            min: 0.0,
            max: 1.0,
            decimals: 2,
            unit: "",
            label: "Near-miss range",
        });
        assert!(!app.num_errors.contains_key(&band_key));
        assert_eq!(
            app.snapshot.settings_values.get(&band_key).map(String::as_str),
            Some("0.35")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn explain_clears_app_picker_ctrl_z_respects_capture_and_empty_split_selects_none() {
        let dir = temp_test_dir("cycle11_gui_guards");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let (mut app, _) = App::new(LaunchConfig {
            config_dir: dir.clone(),
            log_dir,
            scale_override: Some(1.0),
            initial_screen: Screen::Activity,
        });
        app.activity_app_picker = Some("firefox".to_string());
        app.run_row_action(RowAction::Explain {
            lang: LangId::en(),
            prev: None,
            token: "teh".to_string(),
        });
        assert_eq!(app.screen, Screen::Dictionary);
        assert!(app.activity_app_picker.is_none());
        assert!(!app.has_modal_overlay());

        let ctrl_z = keyboard::Event::KeyPressed {
            key: Key::Character("z".into()),
            modified_key: Key::Character("z".into()),
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers: keyboard::Modifiers::CTRL,
            text: None,
            repeat: false,
        };
        assert!(handle_shortcut(ctrl_z.clone(), true).is_none());
        assert!(matches!(
            handle_shortcut(ctrl_z, false),
            Some(Message::UndoLast)
        ));

        app.screen = Screen::Activity;
        app.activity_layout = ActivityLayout::Split;
        app.activity_view.clear();
        app.activity_selected = Some(0);
        app.sync_split_selection();
        assert_eq!(app.activity_selected, None);

        // No-op dict form submit closes cleanly without red dict_form_error; UndoLast clears num_drafts.
        let _ = app.update(Message::SwitchScreen(Screen::Dictionary));
        app.dict_section = DictSection::Words;
        app.dict_form = Form::new(DictSection::Words);
        app.dict_form.fields[0].value = "alpha".to_string();
        app.dict_form.fields[1].value = "en".to_string();
        app.dict_add_open = true;
        app.submit_dict_form();
        assert!(!app.dict_add_open);
        app.dict_form = Form::new(DictSection::Words);
        app.dict_form.fields[0].value = "alpha".to_string();
        app.dict_form.fields[1].value = "en".to_string();
        app.dict_add_open = true;
        app.submit_dict_form();
        assert!(!app.dict_add_open);
        assert!(app.dict_form_error.is_none());

        app.num_drafts.insert("learning.fix_threshold".to_string(), "4".to_string());
        app.undo_last();
        assert!(app.num_drafts.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn redo_last_skips_superseded_entry_until_newer_fix_is_undone() {
        let dir = temp_test_dir("superseded_redo");
        let log_dir = dir.join("logs");
        std::fs::create_dir_all(&log_dir).unwrap();
        let (mut app, _) = App::new(LaunchConfig {
            config_dir: dir.clone(),
            log_dir,
            scale_override: Some(1.0),
            initial_screen: Screen::Dictionary,
        });
        let en = LangId::en();
        assert!(app.mutate(
            ChangeKind::Added,
            vec![StoreOp::SetFix {
                lang: en.clone(),
                typed: "teh".to_string(),
                fixed: "the".to_string(),
            }],
            "fix teh -> the".to_string(),
        ));
        let first_id = app.history[0].id;
        assert!(app.mutate(
            ChangeKind::Added,
            vec![StoreOp::SetFix {
                lang: en.clone(),
                typed: "teh".to_string(),
                fixed: "tea".to_string(),
            }],
            "fix teh -> tea".to_string(),
        ));
        let second_id = app.history[1].id;
        app.toggle_history_entry(second_id);
        app.toggle_history_entry(first_id);
        app.toggle_history_entry(second_id);

        // `first_id` is reverted & superseded by active `second_id`: redo must not overwrite `tea`.
        assert!(!app.has_actionable_redo());
        let _ = app.update(Message::RedoLast);
        assert_eq!(
            smartkey_core::RuleStore::load_readonly_or_default(
                dir.join("rules.toml"),
                dir.join("learner_state.json"),
                smartkey_core::Preset::Balanced,
            )
            .unwrap()
            .0
            .compiled()
            .corrections
            .get("teh")
            .map(String::as_str),
            Some("tea")
        );

        // Undoing `second_id` unlocks `first_id` for redo.
        let _ = app.update(Message::UndoLast);
        assert!(app.has_actionable_redo());
        let _ = app.update(Message::RedoLast);
        assert_eq!(
            smartkey_core::RuleStore::load_readonly_or_default(
                dir.join("rules.toml"),
                dir.join("learner_state.json"),
                smartkey_core::Preset::Balanced,
            )
            .unwrap()
            .0
            .compiled()
            .corrections
            .get("teh")
            .map(String::as_str),
            Some("tea")
        );
        let _ = app.update(Message::UndoLast);
        let _ = app.update(Message::UndoLast);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
