use ratatui::layout::Rect;

use crate::configure::registry::ContentModeHandle;
use crate::ui::mchart::ChartAxisScale;

use super::{
    HelpCommandSection, HelpCustomizationSection, HelpKeymapSection, HelpMultiChartSection, HelpTab,
};

#[derive(Debug, Clone, Copy)]
pub struct TreeHitbox {
    pub outer: Rect,
    pub inner: Rect,
    pub row_offset: usize,
    pub visible_rows: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct MetadataCellHitbox {
    pub row_index: usize,
    pub name_area: Rect,
    pub value_area: Rect,
}

#[derive(Debug, Clone)]
pub struct AttributesHitbox {
    pub outer: Rect,
    pub inner: Rect,
    pub cells: Vec<MetadataCellHitbox>,
}

#[derive(Debug, Clone)]
pub struct ContentTabHitbox {
    pub area: Rect,
    pub mode: ContentModeHandle,
}

#[derive(Debug, Clone, Copy)]
pub struct MatrixRowHitbox {
    pub area: Rect,
    pub row: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct MatrixCellHitbox {
    pub area: Rect,
    pub row: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct HeatmapSettingHitbox {
    pub area: Rect,
    pub setting: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct PreviewAxisScaleHitbox {
    pub area: Rect,
    pub x_axis: bool,
    pub scale: ChartAxisScale,
}

#[derive(Debug, Clone, Copy)]
pub struct HelpTabHitbox {
    pub area: Rect,
    pub tab: HelpTab,
}

#[derive(Debug, Clone, Copy)]
pub enum HelpSidebarTarget {
    Keymap(HelpKeymapSection),
    Command(HelpCommandSection),
    Customization(HelpCustomizationSection),
    MultiChart(HelpMultiChartSection),
    Health(usize),
}

#[derive(Debug, Clone, Copy)]
pub struct HelpSidebarHitbox {
    pub area: Rect,
    pub target: HelpSidebarTarget,
}

#[derive(Debug, Clone, Copy)]
pub struct HelpScrollbarHitbox {
    pub area: Rect,
    pub content_lines: usize,
    pub viewport_lines: usize,
}

#[derive(Debug, Clone, Copy)]
pub enum LogsFilterTarget {
    Scope,
    Level,
    Handle,
}

#[derive(Debug, Clone, Copy)]
pub struct LogsFilterHitbox {
    pub area: Rect,
    pub target: LogsFilterTarget,
}

#[derive(Debug, Clone, Default)]
pub struct UiLayoutState {
    pub(crate) tree_separator: Option<crate::ui::panes::PaneSeparator>,
    pub(crate) attributes_separator: Option<crate::ui::panes::PaneSeparator>,
    pub help_toggle: Option<Rect>,
    pub mchart_toggle: Option<Rect>,
    pub help_top_bar: Option<Rect>,
    pub help_tabs: Vec<HelpTabHitbox>,
    pub help_sidebar_items: Vec<HelpSidebarHitbox>,
    pub help_content: Option<Rect>,
    pub help_scrollbar: Option<HelpScrollbarHitbox>,
    pub logs_top_bar: Option<Rect>,
    pub logs_content: Option<Rect>,
    pub logs_scrollbar: Option<HelpScrollbarHitbox>,
    pub logs_filters: Vec<LogsFilterHitbox>,
    pub tree: Option<TreeHitbox>,
    pub attributes: Option<AttributesHitbox>,
    pub content: Option<Rect>,
    pub content_tabs: Vec<ContentTabHitbox>,
    pub matrix_rows: Vec<MatrixRowHitbox>,
    pub matrix_cells: Vec<MatrixCellHitbox>,
    pub heatmap_settings: Vec<HeatmapSettingHitbox>,
    pub preview_axis_scales: Vec<PreviewAxisScaleHitbox>,
}
