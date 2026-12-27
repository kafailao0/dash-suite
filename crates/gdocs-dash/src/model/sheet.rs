//! Official Google Sheets API v4 models & dark-mode cell color adaptation.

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
    pub grid_properties: GridProperties,
    #[serde(default)]
    pub tab_color: Option<RgbColor>,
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
    pub column_metadata: Vec<DimensionProperties>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DimensionProperties {
    #[serde(default)]
    pub pixel_size: Option<u32>,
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

    pub fn is_empty(&self) -> bool {
        self.display_value().is_empty() && self.editable_value().is_empty()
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

    pub fn background_rgb(&self) -> Option<RgbColor> {
        let fmt = self.effective_format.as_ref()?;
        fmt.background_color_style
            .as_ref()
            .and_then(|s| s.rgb_color)
            .or(fmt.background_color)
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
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ColorStyle {
    #[serde(default)]
    pub rgb_color: Option<RgbColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SheetTextFormat {
    #[serde(default)]
    pub bold: Option<bool>,
    #[serde(default)]
    pub italic: Option<bool>,
    #[serde(default)]
    pub strikethrough: Option<bool>,
    #[serde(default)]
    pub foreground_color: Option<RgbColor>,
}

/// Adapt a Google Sheets light-mode cell background color into a readable Catppuccin Mocha
/// dark-mode surface tint, preserving hue while avoiding blinding white/pastel blocks.
///
/// Pure white / near-white returns `None` so cells stay transparently `Color::Reset`.
pub fn adapt_sheet_bg_to_dark(rgb: RgbColor) -> Option<Color> {
    let r = rgb.red.clamp(0.0, 1.0);
    let g = rgb.green.clamp(0.0, 1.0);
    let b = rgb.blue.clamp(0.0, 1.0);

    // Treat default white / empty (0,0,0 when unset in Google Sheets default style) as transparent
    if r > 0.96 && g > 0.96 && b > 0.96 {
        return None;
    }
    if r < 0.01 && g < 0.01 && b < 0.01 {
        return None;
    }

    // Blend toward Catppuccin Mocha base (#1e1e2e -> 30, 30, 46) keeping hue identity
    let max_c = r.max(g).max(b);
    let min_c = r.min(g).min(b);
    let chroma = max_c - min_c;

    let base_r = 30.0_f32;
    let base_g = 30.0_f32;
    let base_b = 46.0_f32;

    if chroma < 0.06 {
        // Neutral light gray header -> subtle Mocha Surface0/Surface1
        let shade = 48.0 + (1.0 - max_c) * 28.0;
        return Some(Color::Rgb(
            shade.clamp(38.0, 76.0) as u8,
            shade.clamp(39.0, 78.0) as u8,
            (shade + 14.0).clamp(52.0, 94.0) as u8,
        ));
    }

    // Extract normalized hue tint and mix smoothly into dark base (~32% tint strength)
    let mix = if max_c > 0.75 { 0.28 } else { 0.36 };
    let out_r = (base_r * (1.0 - mix) + (r * 255.0) * mix).clamp(24.0, 118.0) as u8;
    let out_g = (base_g * (1.0 - mix) + (g * 255.0) * mix).clamp(24.0, 118.0) as u8;
    let out_b = (base_b * (1.0 - mix) + (b * 255.0) * mix).clamp(32.0, 132.0) as u8;
    Some(Color::Rgb(out_r, out_g, out_b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_mode_adaptation_keeps_white_transparent_and_dims_pastels() {
        assert_eq!(
            adapt_sheet_bg_to_dark(RgbColor {
                red: 1.0,
                green: 1.0,
                blue: 1.0
            }),
            None
        );
        // Light green pastel (#d9ead3) -> dark muted greenish tint
        let green = adapt_sheet_bg_to_dark(RgbColor {
            red: 0.85,
            green: 0.92,
            blue: 0.83,
        });
        assert!(matches!(green, Some(Color::Rgb(r, g, b)) if g >= r && g <= 120 && b <= 132));
    }
}
