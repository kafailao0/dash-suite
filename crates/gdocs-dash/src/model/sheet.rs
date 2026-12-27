//! Official Google Sheets API v4 models, rich cell metadata (validations, chips, borders,
//! textFormatRuns, hidden rows/cols, charts), and calibrated HSL dark-mode color adaptation.

use ratatui::style::Color;
use serde::{Deserialize, Serialize};

use crate::model::doc::RgbColor;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GoogleSpreadsheet {
    #[serde(default)]
    pub spreadsheet_id: String,
    #[serde(default)]
    pub properties: SpreadsheetProperties,
    #[serde(default)]
    pub sheets: Vec<SheetPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SpreadsheetProperties {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub time_zone: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SheetPayload {
    #[serde(default)]
    pub properties: SheetProperties,
    #[serde(default)]
    pub data: Vec<GridData>,
    #[serde(default)]
    pub merges: Vec<GridRange>,
    #[serde(default)]
    pub basic_filter: Option<BasicFilter>,
    #[serde(default)]
    pub charts: Vec<SheetChart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BasicFilter {
    #[serde(default)]
    pub range: Option<GridRange>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SheetChart {
    #[serde(default)]
    pub chart_id: i64,
    #[serde(default)]
    pub spec: ChartSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChartSpec {
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SheetProperties {
    #[serde(default)]
    pub sheet_id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub hidden: bool,
    #[serde(default)]
    pub grid_properties: GridProperties,
    #[serde(default)]
    pub tab_color: Option<RgbColor>,
    #[serde(default)]
    pub tab_color_style: Option<ColorStyle>,
}

impl SheetProperties {
    pub fn effective_tab_color(&self) -> Option<RgbColor> {
        self.tab_color_style
            .as_ref()
            .and_then(|s| s.rgb_color)
            .or(self.tab_color)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GridProperties {
    #[serde(default = "default_rows")]
    pub row_count: usize,
    #[serde(default = "default_cols")]
    pub column_count: usize,
    #[serde(default)]
    pub frozen_row_count: usize,
    #[serde(default)]
    pub frozen_column_count: usize,
}

fn default_rows() -> usize {
    100
}

fn default_cols() -> usize {
    26
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GridRange {
    #[serde(default)]
    pub sheet_id: i64,
    #[serde(default)]
    pub start_row_index: usize,
    #[serde(default)]
    pub end_row_index: usize,
    #[serde(default)]
    pub start_column_index: usize,
    #[serde(default)]
    pub end_column_index: usize,
}

impl GridRange {
    pub fn contains(&self, row: usize, col: usize) -> bool {
        row >= self.start_row_index
            && row < self.end_row_index
            && col >= self.start_column_index
            && col < self.end_column_index
    }

    pub fn is_top_left(&self, row: usize, col: usize) -> bool {
        row == self.start_row_index && col == self.start_column_index
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GridData {
    #[serde(default)]
    pub start_row: usize,
    #[serde(default)]
    pub start_column: usize,
    #[serde(default)]
    pub row_data: Vec<RowData>,
    #[serde(default)]
    pub row_metadata: Vec<DimensionProperties>,
    #[serde(default)]
    pub column_metadata: Vec<DimensionProperties>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DimensionProperties {
    #[serde(default)]
    pub pixel_size: Option<u32>,
    #[serde(default)]
    pub hidden_by_user: bool,
    #[serde(default)]
    pub hidden_by_filter: bool,
}

impl DimensionProperties {
    pub fn is_hidden(&self) -> bool {
        self.hidden_by_user || self.hidden_by_filter
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RowData {
    #[serde(default)]
    pub values: Vec<CellData>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CellData {
    #[serde(default)]
    pub user_entered_value: Option<ExtendedValue>,
    #[serde(default)]
    pub effective_value: Option<ExtendedValue>,
    #[serde(default)]
    pub formatted_value: Option<String>,
    #[serde(default)]
    pub effective_format: Option<CellFormat>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub hyperlink: Option<String>,
    #[serde(default)]
    pub data_validation: Option<DataValidationRule>,
    #[serde(default)]
    pub chip_runs: Vec<ChipRun>,
    #[serde(default)]
    pub text_format_runs: Vec<TextFormatRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DataValidationRule {
    #[serde(default)]
    pub condition: Option<BooleanCondition>,
    #[serde(default)]
    pub show_custom_ui: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BooleanCondition {
    #[serde(rename = "type", default)]
    pub condition_type: String,
    #[serde(default)]
    pub values: Vec<ConditionValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ConditionValue {
    #[serde(default)]
    pub user_entered_value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChipRun {
    #[serde(default)]
    pub start_index: usize,
    #[serde(default)]
    pub chip: Option<ChipInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChipInfo {
    #[serde(default)]
    pub rich_link_properties: Option<ChipRichLinkProps>,
    #[serde(default)]
    pub person_properties: Option<ChipPersonProps>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChipRichLinkProps {
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChipPersonProps {
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub display_format: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TextFormatRun {
    #[serde(default)]
    pub start_index: usize,
    #[serde(default)]
    pub format: Option<SheetTextFormat>,
}

/// Classification of the primary Smart Chip inside a cell (if any).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SheetCellChip {
    DocLink { uri: String },
    SheetLink { uri: String },
    WebLink { uri: String },
    Person { email: String },
}

impl CellData {
    /// Display string shown in the grid cell.
    pub fn display_value(&self) -> String {
        if let Some(fv) = &self.formatted_value {
            return fv.clone();
        }
        if let Some(ev) = &self.effective_value {
            return ev.as_plain_string();
        }
        if let Some(uv) = &self.user_entered_value {
            return uv.as_plain_string();
        }
        String::new()
    }

    /// Editable formula or raw input shown in the formula bar and cell editor.
    pub fn editable_value(&self) -> String {
        if let Some(uv) = &self.user_entered_value {
            if let Some(f) = &uv.formula_value {
                return f.clone();
            }
            let s = uv.as_plain_string();
            if !s.is_empty() {
                return s;
            }
        }
        self.display_value()
    }

    pub fn is_formula(&self) -> bool {
        self.user_entered_value
            .as_ref()
            .and_then(|v| v.formula_value.as_ref())
            .is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.display_value().is_empty() && self.editable_value().is_empty()
    }

    pub fn is_error(&self) -> bool {
        self.effective_value
            .as_ref()
            .and_then(|v| v.error_value.as_ref())
            .is_some()
            || self.display_value().starts_with('#')
    }

    pub fn is_numeric(&self) -> bool {
        self.effective_value
            .as_ref()
            .and_then(|v| v.number_value)
            .is_some()
            || self
                .user_entered_value
                .as_ref()
                .and_then(|v| v.number_value)
                .is_some()
    }

    pub fn is_checkbox(&self) -> bool {
        self.data_validation
            .as_ref()
            .and_then(|dv| dv.condition.as_ref())
            .is_some_and(|c| c.condition_type == "BOOLEAN")
    }

    pub fn checkbox_checked(&self) -> bool {
        self.effective_value
            .as_ref()
            .and_then(|v| v.bool_value)
            .or_else(|| self.user_entered_value.as_ref().and_then(|v| v.bool_value))
            .unwrap_or_else(|| self.display_value().eq_ignore_ascii_case("true"))
    }

    /// Returns static dropdown options (`ONE_OF_LIST`) if this cell has a dropdown validation rule.
    pub fn dropdown_options(&self) -> Option<Vec<String>> {
        let cond = self.data_validation.as_ref()?.condition.as_ref()?;
        if cond.condition_type == "ONE_OF_LIST" {
            let opts: Vec<String> = cond
                .values
                .iter()
                .filter_map(|v| v.user_entered_value.clone())
                .filter(|s| !s.is_empty())
                .collect();
            if !opts.is_empty() {
                return Some(opts);
            }
        }
        None
    }

    pub fn has_dropdown(&self) -> bool {
        self.data_validation
            .as_ref()
            .and_then(|dv| dv.condition.as_ref())
            .is_some_and(|c| {
                c.condition_type == "ONE_OF_LIST" || c.condition_type == "ONE_OF_RANGE"
            })
    }

    pub fn primary_chip(&self) -> Option<SheetCellChip> {
        for run in &self.chip_runs {
            if let Some(chip) = &run.chip {
                if let Some(rl) = &chip.rich_link_properties {
                    if rl.mime_type.contains("document") || rl.uri.contains("/document/d/") {
                        return Some(SheetCellChip::DocLink {
                            uri: rl.uri.clone(),
                        });
                    }
                    if rl.mime_type.contains("spreadsheet") || rl.uri.contains("/spreadsheets/d/") {
                        return Some(SheetCellChip::SheetLink {
                            uri: rl.uri.clone(),
                        });
                    }
                    if !rl.uri.is_empty() {
                        return Some(SheetCellChip::WebLink {
                            uri: rl.uri.clone(),
                        });
                    }
                }
                if let Some(p) = &chip.person_properties {
                    if !p.email.is_empty() {
                        return Some(SheetCellChip::Person {
                            email: p.email.clone(),
                        });
                    }
                }
            }
        }
        None
    }

    /// Primary clickable hyperlink URL (from `hyperlink`, `textFormat.link`, `textFormatRuns`, or `chipRuns`).
    pub fn primary_url(&self) -> Option<String> {
        if let Some(u) = &self.hyperlink {
            if !u.is_empty() {
                return Some(u.clone());
            }
        }
        if let Some(u) = self
            .effective_format
            .as_ref()
            .and_then(|f| f.text_format.as_ref())
            .and_then(|t| t.link.as_ref())
            .map(|l| &l.uri)
        {
            if !u.is_empty() {
                return Some(u.clone());
            }
        }
        for run in &self.text_format_runs {
            if let Some(u) = run
                .format
                .as_ref()
                .and_then(|t| t.link.as_ref())
                .map(|l| &l.uri)
            {
                if !u.is_empty() {
                    return Some(u.clone());
                }
            }
        }
        for run in &self.chip_runs {
            if let Some(u) = run
                .chip
                .as_ref()
                .and_then(|c| c.rich_link_properties.as_ref())
                .map(|rl| &rl.uri)
            {
                if !u.is_empty() {
                    return Some(u.clone());
                }
            }
        }
        None
    }

    /// Collect all URLs embedded in this cell (hyperlink, textFormat.link, textFormatRuns, chipRuns).
    pub fn all_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        let mut push = |u: &str| {
            if !u.is_empty() && !urls.iter().any(|x| x == u) {
                urls.push(u.to_string());
            }
        };
        if let Some(u) = &self.hyperlink {
            push(u);
        }
        if let Some(u) = self
            .effective_format
            .as_ref()
            .and_then(|f| f.text_format.as_ref())
            .and_then(|t| t.link.as_ref())
        {
            push(&u.uri);
        }
        for run in &self.text_format_runs {
            if let Some(u) = run.format.as_ref().and_then(|t| t.link.as_ref()) {
                push(&u.uri);
            }
        }
        for run in &self.chip_runs {
            if let Some(rl) = run
                .chip
                .as_ref()
                .and_then(|c| c.rich_link_properties.as_ref())
            {
                push(&rl.uri);
            }
        }
        urls
    }

    pub fn is_bold(&self) -> bool {
        self.effective_format
            .as_ref()
            .and_then(|f| f.text_format.as_ref())
            .and_then(|t| t.bold)
            .unwrap_or(false)
    }

    pub fn is_italic(&self) -> bool {
        self.effective_format
            .as_ref()
            .and_then(|f| f.text_format.as_ref())
            .and_then(|t| t.italic)
            .unwrap_or(false)
    }

    pub fn is_underline(&self) -> bool {
        self.effective_format
            .as_ref()
            .and_then(|f| f.text_format.as_ref())
            .and_then(|t| t.underline)
            .unwrap_or(false)
    }

    pub fn is_strikethrough(&self) -> bool {
        self.effective_format
            .as_ref()
            .and_then(|f| f.text_format.as_ref())
            .and_then(|t| t.strikethrough)
            .unwrap_or(false)
    }

    pub fn horizontal_alignment(&self) -> Option<&str> {
        self.effective_format
            .as_ref()
            .and_then(|f| f.horizontal_alignment.as_deref())
    }

    pub fn is_clip_wrap(&self) -> bool {
        self.effective_format
            .as_ref()
            .and_then(|f| f.wrap_strategy.as_deref())
            .is_some_and(|w| w.eq_ignore_ascii_case("CLIP"))
    }

    pub fn has_bottom_border(&self) -> bool {
        self.effective_format
            .as_ref()
            .and_then(|f| f.borders.as_ref())
            .and_then(|b| b.bottom.as_ref())
            .and_then(|s| s.style.as_deref())
            .is_some_and(|st| !st.is_empty() && st != "NONE")
    }

    pub fn has_top_border(&self) -> bool {
        self.effective_format
            .as_ref()
            .and_then(|f| f.borders.as_ref())
            .and_then(|b| b.top.as_ref())
            .and_then(|s| s.style.as_deref())
            .is_some_and(|st| !st.is_empty() && st != "NONE")
    }

    pub fn background_rgb(&self) -> Option<RgbColor> {
        let fmt = self.effective_format.as_ref()?;
        fmt.background_color_style
            .as_ref()
            .and_then(|s| s.rgb_color)
            .or(fmt.background_color)
    }

    pub fn foreground_rgb(&self) -> Option<RgbColor> {
        let tf = self.effective_format.as_ref()?.text_format.as_ref()?;
        tf.foreground_color_style
            .as_ref()
            .and_then(|s| s.rgb_color)
            .or(tf.foreground_color)
    }

    pub fn has_colored_bg(&self) -> bool {
        self.background_rgb().is_some_and(|rgb| !is_near_white(rgb))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ExtendedValue {
    #[serde(default)]
    pub number_value: Option<f64>,
    #[serde(default)]
    pub string_value: Option<String>,
    #[serde(default)]
    pub bool_value: Option<bool>,
    #[serde(default)]
    pub formula_value: Option<String>,
    #[serde(default)]
    pub error_value: Option<ErrorValue>,
}

impl ExtendedValue {
    pub fn as_plain_string(&self) -> String {
        if let Some(s) = &self.string_value {
            return s.clone();
        }
        if let Some(n) = self.number_value {
            if (n.fract()).abs() < 1e-9 && n.abs() < 1e15 {
                return format!("{}", n as i64);
            }
            return format!("{n}");
        }
        if let Some(b) = self.bool_value {
            return if b { "TRUE" } else { "FALSE" }.to_string();
        }
        if let Some(f) = &self.formula_value {
            return f.clone();
        }
        if let Some(e) = &self.error_value {
            return format!("#{}", e.error_type);
        }
        String::new()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ErrorValue {
    #[serde(rename = "type", default)]
    pub error_type: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CellFormat {
    #[serde(default)]
    pub background_color: Option<RgbColor>,
    #[serde(default)]
    pub background_color_style: Option<ColorStyle>,
    #[serde(default)]
    pub text_format: Option<SheetTextFormat>,
    #[serde(default)]
    pub horizontal_alignment: Option<String>,
    #[serde(default)]
    pub wrap_strategy: Option<String>,
    #[serde(default)]
    pub borders: Option<CellBorders>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CellBorders {
    #[serde(default)]
    pub top: Option<BorderSpec>,
    #[serde(default)]
    pub bottom: Option<BorderSpec>,
    #[serde(default)]
    pub left: Option<BorderSpec>,
    #[serde(default)]
    pub right: Option<BorderSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct BorderSpec {
    #[serde(default)]
    pub style: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ColorStyle {
    #[serde(default)]
    pub rgb_color: Option<RgbColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TextLink {
    #[serde(default)]
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SheetTextFormat {
    #[serde(default)]
    pub bold: Option<bool>,
    #[serde(default)]
    pub italic: Option<bool>,
    #[serde(default)]
    pub underline: Option<bool>,
    #[serde(default)]
    pub strikethrough: Option<bool>,
    #[serde(default)]
    pub foreground_color: Option<RgbColor>,
    #[serde(default)]
    pub foreground_color_style: Option<ColorStyle>,
    #[serde(default)]
    pub link: Option<TextLink>,
}

// ---------------------------------------------------------------------------
// Calibrated HSL Dark-Mode Background & Foreground Color Adaptation
// ---------------------------------------------------------------------------

fn rgb_to_u8(rgb: RgbColor) -> (u8, u8, u8) {
    (
        (rgb.red.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb.green.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgb.blue.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

pub fn is_near_white(rgb: RgbColor) -> bool {
    let (r, g, b) = rgb_to_u8(rgb);
    r >= 0xf4 && g >= 0xf4 && b >= 0xf4
}

fn rgb_to_hsl(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) * 0.5;
    let d = max - min;
    if d < 1e-6 {
        return (0.0, 0.0, l);
    }
    let s = if l > 0.5 {
        d / (2.0 - max - min)
    } else {
        d / (max + min)
    };
    let mut h = if (max - r).abs() < 1e-6 {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if (max - g).abs() < 1e-6 {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    h /= 6.0;
    (h, s, l)
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        return p + (q - p) * 6.0 * t;
    }
    if t < 0.5 {
        return q;
    }
    if t < 2.0 / 3.0 {
        return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
    }
    p
}

fn hsl_to_rgb(h: f32, s: f32, l: f32) -> (u8, u8, u8) {
    if s < 1e-6 {
        let v = (l.clamp(0.0, 1.0) * 255.0).round() as u8;
        return (v, v, v);
    }
    let q = if l < 0.5 {
        l * (1.0 + s)
    } else {
        l + s - l * s
    };
    let p = 2.0 * l - q;
    let r = hue_to_rgb(p, q, h + 1.0 / 3.0);
    let g = hue_to_rgb(p, q, h);
    let b = hue_to_rgb(p, q, h - 1.0 / 3.0);
    (
        (r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (b.clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

/// Calibrated HSL dark-mode cell background adaptation:
/// - Near-white (`>= 0xf4` on all channels) -> `None` (transparent `Color::Reset`).
/// - Preserves true black fills (`(0,0,0)` is NOT treated as transparent!).
/// - Otherwise `l' = clamp(0.15 + (1 - l) * 0.28, 0.14, 0.43)`, `s' = min(s * 0.8, 0.65)`.
pub fn adapt_sheet_bg_to_dark(rgb: RgbColor) -> Option<Color> {
    if is_near_white(rgb) {
        return None;
    }
    let r = rgb.red.clamp(0.0, 1.0);
    let g = rgb.green.clamp(0.0, 1.0);
    let b = rgb.blue.clamp(0.0, 1.0);
    // Preserve true/near-black explicit fills cleanly as dark charcoal rather than disappearing!
    if r < 0.04 && g < 0.04 && b < 0.04 {
        return Some(Color::Rgb(0x18, 0x18, 0x25));
    }
    let (h, s, l) = rgb_to_hsl(r, g, b);
    let new_l = (0.15 + (1.0 - l) * 0.28).clamp(0.14, 0.43);
    let new_s = (s * 0.8).min(0.65);
    let (or, og, ob) = hsl_to_rgb(h, new_s, new_l);
    Some(Color::Rgb(or, og, ob))
}

/// Adapt cell background respecting Light vs Dark theme mode (Light mode preserves raw RGB!).
pub fn adapt_sheet_bg(rgb: RgbColor, is_light: bool) -> Option<Color> {
    if is_near_white(rgb) {
        return None;
    }
    if is_light {
        let (r, g, b) = rgb_to_u8(rgb);
        return Some(Color::Rgb(r, g, b));
    }
    adapt_sheet_bg_to_dark(rgb)
}

/// Brighten a cell foreground color or worksheet tab color for dark terminal backgrounds:
/// - Default near-black text (`<= 0x20` on all channels) returns `None` so standard theme text
///   color applies cleanly.
/// - Otherwise if relative luminance `< 0.44`, lifts HSL lightness into `0.62..0.80`!
pub fn brighten_for_dark_bg(rgb: RgbColor, is_light: bool) -> Option<Color> {
    let (r8, g8, b8) = rgb_to_u8(rgb);
    if r8 <= 0x20 && g8 <= 0x20 && b8 <= 0x20 {
        return None;
    }
    if is_light {
        return Some(Color::Rgb(r8, g8, b8));
    }
    let r = rgb.red.clamp(0.0, 1.0);
    let g = rgb.green.clamp(0.0, 1.0);
    let b = rgb.blue.clamp(0.0, 1.0);
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if lum < 0.44 {
        let (h, s, l) = rgb_to_hsl(r, g, b);
        let new_l = (0.62 + (0.44 - lum) * 0.40).clamp(0.62, 0.80);
        let new_s = if s < 0.05 { s } else { s.clamp(0.45, 0.85) };
        let (or, og, ob) = hsl_to_rgb(h, new_s, new_l.max(l));
        Some(Color::Rgb(or, og, ob))
    } else {
        Some(Color::Rgb(r8, g8, b8))
    }
}

/// Brighten a worksheet tab accent color (including explicit black/dark tabs) for dark mode.
pub fn brighten_tab_color(rgb: RgbColor, is_light: bool) -> Color {
    let (r8, g8, b8) = rgb_to_u8(rgb);
    if is_light {
        return Color::Rgb(r8, g8, b8);
    }
    let r = rgb.red.clamp(0.0, 1.0);
    let g = rgb.green.clamp(0.0, 1.0);
    let b = rgb.blue.clamp(0.0, 1.0);
    let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if lum < 0.44 {
        let (h, s, _) = rgb_to_hsl(r, g, b);
        let new_l = (0.62 + (0.44 - lum) * 0.40).clamp(0.62, 0.80);
        let new_s = if s < 0.05 { s } else { s.clamp(0.50, 0.85) };
        let (or, og, ob) = hsl_to_rgb(h, new_s, new_l);
        Color::Rgb(or, og, ob)
    } else {
        Color::Rgb(r8, g8, b8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hsl_dark_mode_adaptation_keeps_near_white_transparent_and_preserves_black() {
        assert_eq!(
            adapt_sheet_bg_to_dark(RgbColor {
                red: 1.0,
                green: 1.0,
                blue: 1.0
            }),
            None
        );
        // True black fill MUST be preserved (not transparent)!
        assert!(adapt_sheet_bg_to_dark(RgbColor {
            red: 0.0,
            green: 0.0,
            blue: 0.0
        })
        .is_some());

        // Light green pastel (#d9ead3) -> dark muted greenish tint with l in [0.14..0.43]
        let green = adapt_sheet_bg_to_dark(RgbColor {
            red: 0.85,
            green: 0.92,
            blue: 0.83,
        });
        assert!(matches!(green, Some(Color::Rgb(r, g, b)) if g > r && g > b));

        // Brighten dark blue foreground text so it's readable on dark bg
        let fg = brighten_for_dark_bg(
            RgbColor {
                red: 0.05,
                green: 0.15,
                blue: 0.60,
            },
            false,
        );
        assert!(matches!(fg, Some(Color::Rgb(_, _, b)) if b >= 180));
    }
}
