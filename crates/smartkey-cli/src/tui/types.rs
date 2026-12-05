use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use ratatui::layout::{Constraint, Rect};

pub(super) use smartkey_ui::types::*;

pub(super) const MIN_TERM_WIDTH: u16 = 24;
pub(super) const MIN_TERM_HEIGHT: u16 = 8;
pub(super) const SIDEBAR_WIDTH_DEFAULT: u16 = 26;
pub(super) const SIDEBAR_WIDTH_MIN: u16 = 16;
pub(super) const SIDEBAR_WIDTH_MAX: u16 = 34;
pub(super) const SIDEBAR_MIN_TOTAL: u16 = 70;
pub(super) const SIDEBAR_MIN_HEIGHT: u16 = 9;
pub(super) const DETAIL_MIN_WIDTH: u16 = 84;
pub(super) const TOAST_STATUS_TTL: Duration = Duration::from_secs(4);
pub(super) const TOAST_ERROR_TTL: Duration = Duration::from_secs(8);
pub(super) const SPLIT_PCT_DEFAULT: u16 = 58;
pub(super) const SPLIT_PCT_MIN: u16 = 35;
pub(super) const SPLIT_PCT_MAX: u16 = 80;
pub(super) const INSPECT_PCT_DEFAULT: u16 = 62;
pub(super) const INSPECT_PCT_MIN: u16 = 35;
pub(super) const INSPECT_PCT_MAX: u16 = 80;
pub(super) const GRID_PCT_DEFAULT: u16 = 50;
pub(super) const GRID_PCT_MIN: u16 = 25;
pub(super) const GRID_PCT_MAX: u16 = 75;
pub(super) const SPLIT_GRID_MIN_WIDTH: u16 = 64;
pub(super) const SPLIT_GRID_MIN_HEIGHT: u16 = 12;

pub(super) fn dict_section_widths(section: DictSection) -> Vec<Constraint> {
    match section {
        DictSection::Words => vec![
            Constraint::Fill(3),
            Constraint::Length(9),
            Constraint::Fill(2),
            Constraint::Length(6),
            Constraint::Length(10),
        ],
        DictSection::Fixes => vec![
            Constraint::Fill(2),
            Constraint::Fill(2),
            Constraint::Length(11),
            Constraint::Length(9),
            Constraint::Fill(2),
            Constraint::Length(6),
        ],
        DictSection::Snippets => vec![Constraint::Fill(1), Constraint::Fill(3)],
        DictSection::NeverFix => vec![
            Constraint::Fill(2),
            Constraint::Fill(2),
            Constraint::Fill(2),
        ],
        DictSection::TelexKeep => vec![Constraint::Fill(1), Constraint::Fill(2)],
    }
}

#[derive(Debug, Clone)]
pub(super) enum Modal {
    Help {
        scroll: u16,
    },
    Actions {
        title: String,
        items: Vec<ActionItem>,
        selected: usize,
    },
    Info {
        title: String,
        lines: Vec<String>,
        scroll: u16,
    },
    ExplainInput {
        input: String,
    },
    EditNumber {
        spec: SettingSpec,
        current: String,
        input: String,
        error: Option<String>,
    },
    AppPicker {
        app: String,
        selected: usize,
    },
    Form(Form),
    Confirm {
        prompt: String,
        kind: ChangeKind,
        ops: Vec<StoreOp>,
        msg: String,
        clear_marks: bool,
    },
}

#[derive(Debug, Clone)]
pub(super) struct Toast {
    pub(super) text: String,
    pub(super) error: bool,
    pub(super) expires_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LayoutState {
    pub(super) sidebar_width: u16,
    pub(super) split_pct: u16,
    pub(super) review_inspect_pct: u16,
    pub(super) activity_grid_h_pct: u16,
    pub(super) activity_grid_v_pct: u16,
    pub(super) zoomed: bool,
}

impl Default for LayoutState {
    fn default() -> Self {
        Self {
            sidebar_width: SIDEBAR_WIDTH_DEFAULT,
            split_pct: SPLIT_PCT_DEFAULT,
            review_inspect_pct: INSPECT_PCT_DEFAULT,
            activity_grid_h_pct: GRID_PCT_DEFAULT,
            activity_grid_v_pct: GRID_PCT_DEFAULT,
            zoomed: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DragTarget {
    Sidebar,
    Split,
    ReviewVertical,
    ActivityGridH,
    ActivityGridV,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct LayoutRects {
    pub(super) body: Rect,
    pub(super) sidebar: Rect,
    pub(super) nav_inner: Rect,
    pub(super) main: Rect,
    pub(super) list_box: Rect,
    pub(super) list_inner: Rect,
    pub(super) list_has_header: bool,
    pub(super) list_offset: usize,
    pub(super) split_boxes: [Rect; 4],
    pub(super) split_inners: [Rect; 4],
    pub(super) split_offsets: [usize; 4],
    pub(super) split_has_header: [bool; 4],
    pub(super) review_inspect: Rect,
    pub(super) header_tabs: [Rect; 4],
    pub(super) review_tabs: [Rect; 2],
    pub(super) dict_tabs: [Rect; 5],
    pub(super) modal_max_scroll: u16,
    pub(super) review_line_map: [Option<usize>; 128],
}

impl Default for LayoutRects {
    fn default() -> Self {
        Self {
            body: Rect::default(),
            sidebar: Rect::default(),
            nav_inner: Rect::default(),
            main: Rect::default(),
            list_box: Rect::default(),
            list_inner: Rect::default(),
            list_has_header: false,
            list_offset: 0,
            split_boxes: [Rect::default(); 4],
            split_inners: [Rect::default(); 4],
            split_offsets: [0; 4],
            split_has_header: [false; 4],
            review_inspect: Rect::default(),
            header_tabs: [Rect::default(); 4],
            review_tabs: [Rect::default(); 2],
            dict_tabs: [Rect::default(); 5],
            modal_max_scroll: 0,
            review_line_map: [None; 128],
        }
    }
}

pub(super) fn range_indices(anchor: Option<usize>, cur: usize) -> BTreeSet<usize> {
    match anchor {
        None => BTreeSet::new(),
        Some(a) => (a.min(cur)..=a.max(cur)).collect(),
    }
}
