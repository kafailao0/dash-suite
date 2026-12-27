//! Official Google Docs API v1 deserialization models (`documents.get` with
//! `includeTabsContent=true` and `suggestionsViewMode=SUGGESTIONS_INLINE`).

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct GoogleDocument {
    #[serde(default)]
    pub document_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub revision_id: Option<String>,
    /// Legacy single-tab body (populated when `tabs` is absent or empty).
    #[serde(default)]
    pub body: Option<DocBody>,
    #[serde(default)]
    pub lists: HashMap<String, DocListDef>,
    #[serde(default)]
    pub inline_objects: HashMap<String, InlineObject>,
    #[serde(default)]
    pub footnotes: HashMap<String, DocFootnote>,
    /// Multi-tab payload returned when `includeTabsContent=true`.
    #[serde(default)]
    pub tabs: Vec<DocTab>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocTab {
    #[serde(default)]
    pub tab_properties: TabProperties,
    #[serde(default)]
    pub document_tab: Option<DocumentTab>,
    #[serde(default)]
    pub child_tabs: Vec<DocTab>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TabProperties {
    #[serde(default)]
    pub tab_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub nesting_level: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocumentTab {
    #[serde(default)]
    pub body: DocBody,
    #[serde(default)]
    pub lists: HashMap<String, DocListDef>,
    #[serde(default)]
    pub inline_objects: HashMap<String, InlineObject>,
    #[serde(default)]
    pub footnotes: HashMap<String, DocFootnote>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocFootnote {
    #[serde(default)]
    pub footnote_id: String,
    #[serde(default)]
    pub content: Vec<StructuralElement>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocBody {
    #[serde(default)]
    pub content: Vec<StructuralElement>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct StructuralElement {
    #[serde(default)]
    pub start_index: Option<i64>,
    #[serde(default)]
    pub end_index: Option<i64>,
    #[serde(default)]
    pub paragraph: Option<Paragraph>,
    #[serde(default)]
    pub table: Option<DocTable>,
    #[serde(default)]
    pub section_break: Option<serde_json::Value>,
    #[serde(default)]
    pub table_of_contents: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Paragraph {
    #[serde(default)]
    pub elements: Vec<ParagraphElement>,
    #[serde(default)]
    pub paragraph_style: ParagraphStyle,
    #[serde(default)]
    pub bullet: Option<Bullet>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ParagraphStyle {
    #[serde(default)]
    pub named_style_type: Option<String>,
    #[serde(default)]
    pub heading_id: Option<String>,
    #[serde(default)]
    pub alignment: Option<String>,
    #[serde(default)]
    pub indent_start: Option<Dimension>,
    #[serde(default)]
    pub border_left: Option<serde_json::Value>,
    #[serde(default)]
    pub shading: Option<Shading>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Shading {
    #[serde(default)]
    pub background_color: Option<OptionalColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Bullet {
    #[serde(default)]
    pub list_id: String,
    #[serde(default)]
    pub nesting_level: usize,
    #[serde(default)]
    pub text_style: Option<TextStyle>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ParagraphElement {
    #[serde(default)]
    pub start_index: Option<i64>,
    #[serde(default)]
    pub end_index: Option<i64>,
    #[serde(default)]
    pub text_run: Option<TextRun>,
    #[serde(default)]
    pub inline_object_element: Option<InlineObjectElement>,
    #[serde(default)]
    pub person: Option<PersonElement>,
    #[serde(default)]
    pub rich_link: Option<RichLinkElement>,
    #[serde(default)]
    pub date_element: Option<DateElement>,
    #[serde(default)]
    pub dropdown_chip: Option<DropdownChipElement>,
    #[serde(default)]
    pub horizontal_rule: Option<serde_json::Value>,
    #[serde(default)]
    pub footnote_reference: Option<FootnoteReference>,
    #[serde(default)]
    pub page_break: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DropdownChipElement {
    #[serde(default)]
    pub dropdown_chip_properties: DropdownChipProperties,
    #[serde(default)]
    pub selected_option: Option<String>,
    #[serde(default)]
    pub display_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DropdownChipProperties {
    #[serde(default)]
    pub display_text: String,
    #[serde(default)]
    pub selected_option: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TextRun {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub text_style: TextStyle,
    #[serde(default)]
    pub suggested_insertion_ids: Vec<String>,
    #[serde(default)]
    pub suggested_deletion_ids: Vec<String>,
    #[serde(default)]
    pub suggested_text_style_changes: HashMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TextStyle {
    #[serde(default)]
    pub bold: Option<bool>,
    #[serde(default)]
    pub italic: Option<bool>,
    #[serde(default)]
    pub underline: Option<bool>,
    #[serde(default)]
    pub strikethrough: Option<bool>,
    #[serde(default)]
    pub link: Option<DocLink>,
    #[serde(default)]
    pub weighted_font_family: Option<WeightedFontFamily>,
    #[serde(default)]
    pub foreground_color: Option<OptionalColor>,
    #[serde(default)]
    pub background_color: Option<OptionalColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocLink {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub bookmark_id: Option<String>,
    #[serde(default)]
    pub heading_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct WeightedFontFamily {
    #[serde(default)]
    pub font_family: String,
    #[serde(default)]
    pub weight: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct OptionalColor {
    #[serde(default)]
    pub color: Option<ColorWrapper>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ColorWrapper {
    #[serde(default)]
    pub rgb_color: Option<RgbColor>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RgbColor {
    #[serde(default)]
    pub red: f32,
    #[serde(default)]
    pub green: f32,
    #[serde(default)]
    pub blue: f32,
}

impl RgbColor {
    pub fn to_u8_triple(self) -> (u8, u8, u8) {
        (
            (self.red.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.green.clamp(0.0, 1.0) * 255.0).round() as u8,
            (self.blue.clamp(0.0, 1.0) * 255.0).round() as u8,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InlineObjectElement {
    #[serde(default)]
    pub inline_object_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersonElement {
    #[serde(default)]
    pub person_properties: PersonProperties,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PersonProperties {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub email: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RichLinkElement {
    #[serde(default)]
    pub rich_link_properties: RichLinkProperties,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RichLinkProperties {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub mime_type: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DateElement {
    #[serde(default)]
    pub date_element_properties: DateElementProperties,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DateElementProperties {
    #[serde(default)]
    pub display_text: String,
    #[serde(default)]
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FootnoteReference {
    #[serde(default)]
    pub footnote_id: String,
    #[serde(default)]
    pub footnote_number: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocTable {
    #[serde(default)]
    pub rows: usize,
    #[serde(default)]
    pub columns: usize,
    #[serde(default)]
    pub table_rows: Vec<DocTableRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocTableRow {
    #[serde(default)]
    pub start_index: Option<i64>,
    #[serde(default)]
    pub end_index: Option<i64>,
    #[serde(default)]
    pub table_cells: Vec<DocTableCell>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocTableCell {
    #[serde(default)]
    pub start_index: Option<i64>,
    #[serde(default)]
    pub end_index: Option<i64>,
    #[serde(default)]
    pub content: Vec<StructuralElement>,
    #[serde(default)]
    pub table_cell_style: TableCellStyle,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct TableCellStyle {
    #[serde(default)]
    pub row_span: Option<usize>,
    #[serde(default)]
    pub column_span: Option<usize>,
    #[serde(default)]
    pub background_color: Option<OptionalColor>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DocListDef {
    #[serde(default)]
    pub list_properties: ListProperties,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ListProperties {
    #[serde(default)]
    pub nesting_levels: Vec<NestingLevel>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NestingLevel {
    #[serde(default)]
    pub glyph_type: Option<String>,
    #[serde(default)]
    pub glyph_symbol: Option<String>,
    #[serde(default)]
    pub start_number: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InlineObject {
    #[serde(default)]
    pub object_id: String,
    #[serde(default)]
    pub inline_object_properties: InlineObjectProperties,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct InlineObjectProperties {
    #[serde(default)]
    pub embedded_object: EmbeddedObject,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedObject {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub image_properties: Option<ImageProperties>,
    #[serde(default)]
    pub size: Option<SizeDimension>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ImageProperties {
    #[serde(default)]
    pub content_uri: Option<String>,
    #[serde(default)]
    pub source_uri: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SizeDimension {
    #[serde(default)]
    pub width: Option<Dimension>,
    #[serde(default)]
    pub height: Option<Dimension>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Dimension {
    #[serde(default)]
    pub magnitude: f64,
    #[serde(default)]
    pub unit: String,
}
