use macros::{ColorGroup, SymbolGroup, ThemeColorCatalog, ThemeSymbolCatalog};
use ratatui::{layout::Constraint, prelude::Color};

use crate::ui::{
    input::keymap::{EffectiveKeymaps, KeymapConfig},
    state::{HeatmapRangeMode, HeatmapSettings},
};

use super::palette::{SymbolThemeName, ThemeName};
use crate::configure::registry::ContentModeHandle;

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct TextColors {
    pub(crate) primary: Color,
    pub(crate) number: Color,
    pub(crate) string: Color,
    pub(crate) opaque: Color,
    pub(crate) bool_value: Color,
    pub(crate) error: Color,
    pub(crate) search_text: Color,
    pub(crate) search_count: Color,
    pub(crate) type_desc: Color,
    pub(crate) line_num: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct ContentColors {
    pub(crate) app_brand: Color,
    pub(crate) app_version: Color,
    pub(crate) help_hint: Color,
    pub(crate) empty_state: Color,
    pub(crate) tab_active: Color,
    pub(crate) tab_inactive: Color,
    pub(crate) tree_membership_more: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct CommandColors {
    pub(crate) prompt_prefix: Color,
    pub(crate) usage: Color,
    pub(crate) description: Color,
    pub(crate) suggestion_label: Color,
    pub(crate) no_match: Color,
    pub(crate) key_hint: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct HelpColors {
    pub(crate) title: Color,
    pub(crate) section: Color,
    pub(crate) description: Color,
    pub(crate) muted: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct MetadataColors {
    pub(crate) section: Color,
    pub(crate) property_name: Color,
    pub(crate) property_value: Color,
    pub(crate) attribute_name: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct FileColors {
    pub(crate) section_title: Color,
    pub(crate) label: Color,
    pub(crate) value: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct MchartColors {
    pub(crate) empty_state: Color,
    pub(crate) item_selected: Color,
    pub(crate) item_selected_hidden: Color,
    pub(crate) item_visible: Color,
    pub(crate) item_hidden: Color,
    pub(crate) item_named: Color,
    pub(crate) item_id: Color,
    pub(crate) prefix_selected: Color,
    pub(crate) prefix: Color,
    pub(crate) detail_label: Color,
    pub(crate) prompt_prefix: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct SurfaceColors {
    pub(crate) title_bg: Color,
    pub(crate) focus_bg: Color,
    pub(crate) bg: Color,
    pub(crate) bg_val1: Color,
    pub(crate) bg_val2: Color,
    pub(crate) bg_val3: Color,
    pub(crate) bg_val4: Color,
    pub(crate) break_line: Color,
    pub(crate) highlight_bg: Color,
    pub(crate) highlight_bg_copy: Color,
    pub(crate) panel_border: Color,
    pub(crate) panel_title: Color,
    pub(crate) help_key_bg: Color,
    pub(crate) image_border: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct TreeColors {
    pub(crate) lines: Color,
    pub(crate) root_file: Color,
    pub(crate) group_name: Color,
    pub(crate) file: Color,
    pub(crate) group: Color,
    pub(crate) compound_name: Color,
    pub(crate) dataset: Color,
    pub(crate) dataset_file: Color,
    pub(crate) compound: Color,
    pub(crate) load_more: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct AccentColors {
    pub(crate) selected_index: Color,
    pub(crate) selected_dim: Color,
    pub(crate) equal_sign: Color,
    pub(crate) symbol: Color,
    pub(crate) selection_fg: Color,
    pub(crate) selection_bg: Color,
    pub(crate) search_highlight: Color,
    pub(crate) search_icon: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct ChartColors {
    pub(crate) axis: Color,
    pub(crate) grid: Color,
    pub(crate) label: Color,
    pub(crate) preview_line: Color,
    pub(crate) plot_bg: Color,
    pub(crate) series: [Color; 8],
    pub(crate) enums: [Color; 8],
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct StatusColors {
    pub(crate) readonly: Color,
    pub(crate) writable: Color,
    pub(crate) linked: Color,
    pub(crate) compability: Color,
    pub(crate) update_available: Color,
}

#[derive(Clone, Debug, PartialEq, Eq, ColorGroup)]
pub(crate) struct ToastColors {
    pub(crate) info: Color,
    pub(crate) warning: Color,
    pub(crate) neutral: Color,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MultiChartSettings {
    pub overview_max_samples: usize,
    pub detail_enabled: bool,
    pub detail_samples_per_column: usize,
    pub detail_min_samples: usize,
    pub detail_max_samples: usize,
    pub detail_padding_ratio: f64,
    pub derived_detail_enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AxisNumberFormat {
    Exact,
    #[default]
    Auto,
    Scientific,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChartSettings {
    pub axis_numbers: AxisNumberFormat,
    pub scientific_lower_exponent: i32,
    pub scientific_upper_exponent: i32,
}

impl Default for ChartSettings {
    fn default() -> Self {
        Self {
            axis_numbers: AxisNumberFormat::Auto,
            scientific_lower_exponent: -3,
            scientific_upper_exponent: 5,
        }
    }
}

impl Default for MultiChartSettings {
    fn default() -> Self {
        Self {
            overview_max_samples: crate::data::DEFAULT_MCHART_OVERVIEW_MAX_SAMPLES,
            detail_enabled: true,
            detail_samples_per_column: 4,
            detail_min_samples: 512,
            detail_max_samples: 16_384,
            detail_padding_ratio: 0.2,
            derived_detail_enabled: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutSize {
    Cells(u16),
    Min(u16),
    Max(u16),
    Percent(u16),
    Ratio(u32, u32),
    Fill(u16),
}

impl LayoutSize {
    pub const fn cells(value: u16) -> Self {
        Self::Cells(value)
    }

    pub const fn min(value: u16) -> Self {
        Self::Min(value)
    }

    pub const fn max(value: u16) -> Self {
        Self::Max(value)
    }

    pub const fn percent(value: u16) -> Self {
        Self::Percent(value)
    }

    pub const fn ratio(numerator: u32, denominator: u32) -> Self {
        Self::Ratio(numerator, denominator)
    }

    pub const fn fill() -> Self {
        Self::Fill(1)
    }

    pub const fn fill_weight(weight: u16) -> Self {
        Self::Fill(weight)
    }

    pub const fn as_constraint(&self) -> Constraint {
        match self {
            Self::Cells(value) => Constraint::Length(*value),
            Self::Min(value) => Constraint::Min(*value),
            Self::Max(value) => Constraint::Max(*value),
            Self::Percent(value) => Constraint::Percentage(*value),
            Self::Ratio(numerator, denominator) => Constraint::Ratio(*numerator, *denominator),
            Self::Fill(weight) => Constraint::Fill(*weight),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelLayoutSizes {
    pub focused: LayoutSize,
    pub unfocused: LayoutSize,
}

impl PanelLayoutSizes {
    pub const fn new(focused: LayoutSize, unfocused: LayoutSize) -> Self {
        Self { focused, unfocused }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoLayoutSettings {
    pub tree: PanelLayoutSizes,
    pub attributes: PanelLayoutSizes,
    pub content: PanelLayoutSizes,
}

impl Default for AutoLayoutSettings {
    fn default() -> Self {
        Self {
            tree: PanelLayoutSizes::new(LayoutSize::percent(26), LayoutSize::percent(16)),
            attributes: PanelLayoutSizes::new(LayoutSize::cells(8), LayoutSize::cells(8)),
            content: PanelLayoutSizes::new(LayoutSize::fill(), LayoutSize::fill()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, ThemeColorCatalog)]
pub(crate) struct ThemeColors {
    pub(crate) text: TextColors,
    pub(crate) content: ContentColors,
    pub(crate) command: CommandColors,
    pub(crate) help: HelpColors,
    pub(crate) metadata: MetadataColors,
    pub(crate) file: FileColors,
    pub(crate) mchart: MchartColors,
    pub(crate) surface: SurfaceColors,
    pub(crate) tree: TreeColors,
    pub(crate) accent: AccentColors,
    pub(crate) chart: ChartColors,
    pub(crate) status: StatusColors,
    pub(crate) toast: ToastColors,
}

#[derive(Clone, Debug)]
pub struct ConfigSnapshot {
    pub(crate) active_theme_handle: String,
    pub(crate) active_theme_variant: ThemeName,
    pub(crate) active_symbol_theme: SymbolThemeName,
    pub(crate) colors: ThemeColors,
    pub(crate) symbols: UiSymbols,
    pub(crate) content_mode_order: Vec<ContentModeHandle>,
    pub(crate) auto_layout: AutoLayoutSettings,
    pub(crate) heatmap_range_modes: Vec<HeatmapRangeMode>,
    pub(crate) heatmap_default_settings: HeatmapSettings,
    pub(crate) multichart_settings: MultiChartSettings,
    pub(crate) chart_settings: ChartSettings,
    pub(crate) keymap_config: KeymapConfig,
    pub(crate) keymaps: EffectiveKeymaps,
}

#[derive(Clone, Debug)]
pub(crate) struct ConfigState {
    pub(crate) config_generation: u64,
    pub(crate) active_theme_handle: String,
    pub(crate) active_theme_variant: ThemeName,
    pub(crate) active_symbol_theme: SymbolThemeName,
    pub(crate) colors: ThemeColors,
    pub(crate) symbols: UiSymbols,
    pub(crate) content_mode_order: Vec<ContentModeHandle>,
    pub(crate) auto_layout: AutoLayoutSettings,
    pub(crate) heatmap_range_modes: Vec<HeatmapRangeMode>,
    pub(crate) heatmap_default_settings: HeatmapSettings,
    pub(crate) multichart_settings: MultiChartSettings,
    pub(crate) chart_settings: ChartSettings,
    pub(crate) keymap_config: KeymapConfig,
    pub(crate) keymaps: EffectiveKeymaps,
}

#[derive(Clone, Debug, PartialEq, Eq, SymbolGroup)]
pub(crate) struct TreeSymbols {
    pub(crate) horizontal_rule: &'static str,
    pub(crate) connector_last: &'static str,
    pub(crate) connector_middle: &'static str,
    pub(crate) vertical_guide: &'static str,
    pub(crate) collapse_expanded: &'static str,
    pub(crate) collapse_collapsed: &'static str,
    pub(crate) folder_open_branch: &'static str,
    pub(crate) folder_open_leaf: &'static str,
    pub(crate) folder_closed_branch: &'static str,
    pub(crate) folder_closed_leaf: &'static str,
    pub(crate) root_file_icon: &'static str,
    pub(crate) dataset_icon: &'static str,
    pub(crate) dataset_link_icon: &'static str,
    pub(crate) compound_container_icon: &'static str,
    pub(crate) compound_leaf_icon: &'static str,
    pub(crate) link_marker: &'static str,
    pub(crate) broken_node_icon: &'static str,
    pub(crate) load_more_label: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, SymbolGroup)]
pub(crate) struct SectionSymbols {
    pub(crate) properties_title: &'static str,
    pub(crate) attributes_title: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, SymbolGroup)]
pub(crate) struct TitleSymbols {
    pub(crate) preview: &'static str,
    pub(crate) tree: &'static str,
    pub(crate) meta: &'static str,
    pub(crate) file_metadata: &'static str,
    pub(crate) empty_group: &'static str,
    pub(crate) empty_dataset: &'static str,
    pub(crate) error: &'static str,
    pub(crate) create_attribute: &'static str,
    pub(crate) delete_attribute: &'static str,
    pub(crate) fixed_string_overflow: &'static str,
    pub(crate) fixed_string_resize: &'static str,
    pub(crate) help: &'static str,
    pub(crate) matrix_tab: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, SymbolGroup)]
pub(crate) struct BadgeSymbols {
    pub(crate) readonly: &'static str,
    pub(crate) writable: &'static str,
    pub(crate) linked: &'static str,
    pub(crate) linked_root_suffix: &'static str,
    pub(crate) compatibility_mode: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq, SymbolGroup)]
pub(crate) struct ChartSymbols {
    pub(crate) membership_marker: &'static str,
    pub(crate) visibility_visible: &'static str,
    pub(crate) visibility_hidden: &'static str,
    pub(crate) error_marker: &'static str,
    pub(crate) loading_indicator: &'static str,
    pub(crate) r#enum: [&'static str; 8],
}

#[derive(Clone, Debug, PartialEq, Eq, ThemeSymbolCatalog)]
pub(crate) struct UiSymbols {
    pub(crate) tree: TreeSymbols,
    pub(crate) section: SectionSymbols,
    pub(crate) title: TitleSymbols,
    pub(crate) badge: BadgeSymbols,
    pub(crate) chart: ChartSymbols,
}
