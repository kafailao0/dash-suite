//! Async inline image decoding (white-composited transparent PNGs up to 4096px),
//! Kitty Unicode placeholder rendering (`U+10EEEE` + diacritics, `a=p,U=1`, optional tmux DCS),
//! and full-screen pixel-cropped Zoomable Image Viewer (`P` / `Enter`).

use std::io::Cursor;

use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use crossterm::event::{KeyCode, KeyEvent};
use dash_ui::modals::centered_rect;
use dash_ui::terminal::{compute_image_cell_size, is_kitty};
use dash_ui::theme;
use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::docs::ast::InlineImageAst;

/// Dedicated Kitty image ID for the Zoom Viewer (kept strictly separate from inline image IDs!).
pub const ZOOM_KITTY_IMAGE_ID: u32 = 0x00FF_0001;

/// Kitty Unicode placeholder character (`U+10EEEE`).
pub const KITTY_PLACEHOLDER_CHAR: char = '\u{10EEEE}';

/// Official Kitty graphics protocol Unicode placeholder diacritic table (first 64 indices).
/// See: https://sw.kovidgoyal.net/kitty/graphics-protocol/#unicode-placeholders
const KITTY_DIACRITICS: &[char] = &[
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}',
    '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}', '\u{0483}', '\u{0484}',
    '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}',
    '\u{05A8}', '\u{05A9}', '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}',
    '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}', '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}',
    '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}', '\u{06D7}', '\u{06D8}',
    '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}',
    '\u{0735}', '\u{0736}', '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}', '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}',
    '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}',
    '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
    '\u{0823}', '\u{0825}', '\u{0826}', '\u{0827}', '\u{0829}', '\u{082A}', '\u{082B}', '\u{082C}',
];

/// Determine whether Kitty inline image rendering is enabled (`GDOCS_DASH_IMAGES=0|1` overrides).
pub fn kitty_images_enabled() -> bool {
    if let Ok(val) = std::env::var("GDOCS_DASH_IMAGES") {
        let v = val.trim();
        if v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") {
            return false;
        }
        if v == "1" || v.eq_ignore_ascii_case("true") || v.eq_ignore_ascii_case("on") {
            return true;
        }
    }
    is_kitty()
}

/// Wrap an escape sequence in tmux DCS passthrough when running under `$TMUX`.
pub fn wrap_tmux_passthrough(seq: &str) -> String {
    if std::env::var_os("TMUX").is_some_and(|v| !v.is_empty()) {
        let escaped = seq.replace('\x1b', "\x1b\x1b");
        format!("\x1bPtmux;{escaped}\x1b\\")
    } else {
        seq.to_string()
    }
}

/// Encode a Kitty virtual placement (`a=p,U=1`) for Unicode placeholder rendering.
pub fn encode_kitty_virtual_placement(image_id: u32, cols: u16, rows: u16) -> String {
    let raw = format!("\x1b_Ga=p,U=1,i={image_id},c={cols},r={rows},q=2\x1b\\");
    wrap_tmux_passthrough(&raw)
}

/// Encode a chunked Kitty PNG transmit + direct display (`a=T,f=100,i={id},c={cols},r={rows},C=1,q=2`)
/// used by the full-screen Zoom Viewer with its dedicated `ZOOM_KITTY_IMAGE_ID`.
pub fn encode_kitty_zoom_transmit_and_place(
    image_id: u32,
    png_bytes: &[u8],
    cols: u16,
    rows: u16,
) -> String {
    const CHUNK_SIZE: usize = 4096;
    let payload_b64 = BASE64.encode(png_bytes);
    let chunks: Vec<&[u8]> = payload_b64.as_bytes().chunks(CHUNK_SIZE).collect();
    let mut out = String::with_capacity(payload_b64.len() + chunks.len() * 40);
    for (idx, chunk) in chunks.iter().enumerate() {
        let chunk_str = std::str::from_utf8(chunk).expect("base64 is valid ASCII");
        let more = if idx + 1 < chunks.len() { 1 } else { 0 };
        let seq = if idx == 0 {
            format!(
                "\x1b_Ga=T,f=100,i={image_id},c={cols},r={rows},C=1,q=2,m={more};{chunk_str}\x1b\\"
            )
        } else {
            format!("\x1b_Gm={more};{chunk_str}\x1b\\")
        };
        out.push_str(&wrap_tmux_passthrough(&seq));
    }
    out
}

/// Delete only a specific Kitty image ID (e.g., `ZOOM_KITTY_IMAGE_ID` on zoom close without
/// touching inline Unicode virtual placements!).
pub fn encode_kitty_delete_id(image_id: u32) -> String {
    wrap_tmux_passthrough(&format!("\x1b_Ga=d,d=I,i={image_id},q=2\x1b\\"))
}

/// Write a single row of Kitty Unicode placeholders (`U+10EEEE` + row/col diacritics)
/// directly into `buf` at `(start_x, y)` for `image_id`, `row_idx`, and `cols`.
///
/// Encodes the 24-bit `image_id` into the cell foreground RGB color so Kitty renders
/// the exact slice of the virtual placement, clipping smoothly row-by-row when scrolled!
pub fn write_kitty_placeholder_row(
    buf: &mut Buffer,
    start_x: u16,
    y: u16,
    max_width: u16,
    image_id: u32,
    row_idx: usize,
    cols: usize,
) {
    let Some(&row_diac) = KITTY_DIACRITICS.get(row_idx) else {
        return;
    };
    let id_color = Color::Rgb(
        ((image_id >> 16) & 0xFF) as u8,
        ((image_id >> 8) & 0xFF) as u8,
        (image_id & 0xFF) as u8,
    );
    let draw_cols = cols.min(usize::from(max_width)).min(KITTY_DIACRITICS.len());
    for (c, &col_diac) in KITTY_DIACRITICS.iter().enumerate().take(draw_cols) {
        let x = start_x + c as u16;
        if x >= buf.area.x + buf.area.width || y >= buf.area.y + buf.area.height {
            break;
        }
        let mut sym = String::with_capacity(12);
        sym.push(KITTY_PLACEHOLDER_CHAR);
        sym.push(row_diac);
        sym.push(col_diac);
        buf[(x, y)]
            .set_symbol(&sym)
            .set_fg(id_color)
            .set_bg(Color::Reset);
    }
}

/// Decoded embedded Doc image ready for Kitty graphics transmission or zoomed cropping.
#[derive(Debug, Clone)]
pub struct LoadedDocImage {
    pub object_id: String,
    pub kitty_id: u32,
    pub png_bytes: Vec<u8>,
    pub width_px: u32,
    pub height_px: u32,
    pub transmitted: bool,
    /// Last virtual placement `(cols, rows)` transmitted via `a=p,U=1`.
    pub virtual_placement: Option<(u16, u16)>,
}

/// Decode arbitrary image bytes (PNG/JPEG/GIF/WebP), composite transparent pixels over
/// opaque white so dark-stroke diagrams stay legible on dark terminals, preserve up to
/// 4096px for sharp zoom, and encode as PNG.
pub fn decode_and_normalize_png(raw: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(raw).context("failed to decode embedded image")?;
    let max_dim = 4096u32;
    let resized = if img.width() > max_dim || img.height() > max_dim {
        img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle)
    } else {
        img
    };

    // Composite alpha over opaque white (255, 255, 255)
    let rgba = resized.to_rgba8();
    let (final_w, final_h) = rgba.dimensions();
    let mut composited = RgbaImage::new(final_w, final_h);
    for (x, y, px) in rgba.enumerate_pixels() {
        let [r, g, b, a] = px.0;
        if a == 255 {
            composited.put_pixel(x, y, *px);
        } else {
            let alpha = u16::from(a);
            let inv = 255 - alpha;
            let nr = ((u16::from(r) * alpha + 255 * inv) / 255) as u8;
            let ng = ((u16::from(g) * alpha + 255 * inv) / 255) as u8;
            let nb = ((u16::from(b) * alpha + 255 * inv) / 255) as u8;
            composited.put_pixel(x, y, Rgba([nr, ng, nb, 255]));
        }
    }

    let mut out = Vec::new();
    DynamicImage::ImageRgba8(composited)
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .context("failed to encode PNG for Kitty graphics")?;
    Ok((out, final_w, final_h))
}

/// Crop a decoded PNG to `(crop_x, crop_y, crop_w, crop_h)` and return PNG bytes + Base64.
pub fn cropped_png_b64(
    png_bytes: &[u8],
    crop_x: u32,
    crop_y: u32,
    crop_w: u32,
    crop_h: u32,
) -> Result<(Vec<u8>, String)> {
    let img = image::load_from_memory(png_bytes).context("failed to decode cached PNG")?;
    let cx = crop_x.min(img.width().saturating_sub(1));
    let cy = crop_y.min(img.height().saturating_sub(1));
    let cw = crop_w.max(1).min(img.width().saturating_sub(cx));
    let ch = crop_h.max(1).min(img.height().saturating_sub(cy));
    let sub = img.crop_imm(cx, cy, cw, ch);
    let mut out = Vec::new();
    sub.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .context("failed to encode cropped zoom PNG")?;
    let b64 = BASE64.encode(&out);
    Ok((out, b64))
}

/// Ready-to-emit zoom frame instruction for `App::draw` (uses `ZOOM_KITTY_IMAGE_ID`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoomRenderPayload {
    pub object_id: String,
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ImageZoomModal {
    pub open: bool,
    pub images: Vec<InlineImageAst>,
    pub index: usize,
    /// Zoom percentage (40..=400; 100 = fit-to-screen, >100 = pixel-cropped zoom!).
    pub zoom_pct: u16,
    /// Normalized pan offset in `0.0..=1.0` along X and Y axes when zoomed > 100%.
    pub pan_x: f64,
    pub pan_y: f64,
}

impl ImageZoomModal {
    pub fn open_with(&mut self, images: Vec<InlineImageAst>, start_object_id: Option<&str>) {
        if images.is_empty() {
            return;
        }
        self.index = start_object_id
            .and_then(|id| images.iter().position(|img| img.object_id == id))
            .unwrap_or(0);
        self.images = images;
        self.zoom_pct = 100;
        self.pan_x = 0.5;
        self.pan_y = 0.5;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn current_image(&self) -> Option<&InlineImageAst> {
        self.images.get(self.index)
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if !self.open {
            return false;
        }
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('P') => {
                self.open = false;
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.zoom_pct = (self.zoom_pct + 25).min(400);
            }
            KeyCode::Char('-') => {
                self.zoom_pct = self.zoom_pct.saturating_sub(25).max(50);
            }
            KeyCode::Char('f') | KeyCode::Char('0') => {
                self.zoom_pct = 100;
                self.pan_x = 0.5;
                self.pan_y = 0.5;
            }
            // Panning
            KeyCode::Char('h') | KeyCode::Left => {
                self.pan_x = (self.pan_x - 0.1).clamp(0.0, 1.0);
            }
            KeyCode::Char('l') | KeyCode::Right => {
                self.pan_x = (self.pan_x + 0.1).clamp(0.0, 1.0);
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.pan_y = (self.pan_y - 0.1).clamp(0.0, 1.0);
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.pan_y = (self.pan_y + 0.1).clamp(0.0, 1.0);
            }
            KeyCode::Char('u') | KeyCode::PageUp => {
                self.pan_y = (self.pan_y - 0.25).clamp(0.0, 1.0);
            }
            KeyCode::Char('d') | KeyCode::PageDown => {
                self.pan_y = (self.pan_y + 0.25).clamp(0.0, 1.0);
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.pan_y = 0.0;
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.pan_y = 1.0;
            }
            // Image cycling
            KeyCode::Char('n') | KeyCode::Tab | KeyCode::Char(']') if !self.images.is_empty() => {
                self.index = (self.index + 1) % self.images.len();
                self.zoom_pct = 100;
                self.pan_x = 0.5;
                self.pan_y = 0.5;
            }
            KeyCode::Char('p') | KeyCode::BackTab | KeyCode::Char('[')
                if !self.images.is_empty() =>
            {
                self.index = (self.index + self.images.len() - 1) % self.images.len();
                self.zoom_pct = 100;
                self.pan_x = 0.5;
                self.pan_y = 0.5;
            }
            _ => {}
        }
        true
    }

    /// Render the zoom modal frame and return an optional [`ZoomRenderPayload`] for true
    /// pixel-cropped Kitty rendering (separate `ZOOM_KITTY_IMAGE_ID`).
    pub fn render(
        &self,
        area: Rect,
        buf: &mut Buffer,
        loaded: Option<&LoadedDocImage>,
        cell_px: (u16, u16),
    ) -> Option<ZoomRenderPayload> {
        if !self.open {
            return None;
        }
        let img = self.current_image()?;
        let rect = centered_rect(88, 88, area);
        Clear.render(rect, buf);

        let (src_w, src_h) = loaded
            .map(|l| (l.width_px, l.height_px))
            .unwrap_or((img.width_pt.max(1.0) as u32, img.height_pt.max(1.0) as u32));

        let zoom_factor = f64::from(self.zoom_pct.max(50)) / 100.0;
        let (crop_w, crop_h, crop_x, crop_y) = if self.zoom_pct > 100 {
            let cw = ((f64::from(src_w) / zoom_factor).round() as u32).clamp(16, src_w);
            let ch = ((f64::from(src_h) / zoom_factor).round() as u32).clamp(16, src_h);
            let max_x = src_w.saturating_sub(cw);
            let max_y = src_h.saturating_sub(ch);
            let cx = ((f64::from(max_x) * self.pan_x).round() as u32).min(max_x);
            let cy = ((f64::from(max_y) * self.pan_y).round() as u32).min(max_y);
            (cw, ch, cx, cy)
        } else {
            (src_w, src_h, 0, 0)
        };

        let header_title = format!(
            " Image {}/{} · {}% · {}×{}px · showing {}×{} px at ({}, {}) ",
            self.index + 1,
            self.images.len(),
            self.zoom_pct,
            src_w,
            src_h,
            crop_w,
            crop_h,
            crop_x,
            crop_y
        );

        let block = Block::default()
            .title(Span::styled(
                header_title,
                Style::default()
                    .fg(theme::MOCHA_BLUE)
                    .add_modifier(Modifier::BOLD),
            ))
            .title_alignment(Alignment::Center)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::focused_border_style())
            .style(Style::default().bg(Color::Reset));
        let inner = block.inner(rect);
        block.render(rect, buf);

        if inner.height < 4 || inner.width < 16 {
            return None;
        }

        let footer_y = inner.y + inner.height.saturating_sub(1);
        let hint = Line::from(Span::styled(
            "+/-: Zoom · f: Fit · h/j/k/l/u/d/g/G: Pan · n/p/Tab: Next/Prev · Esc/P: Close",
            theme::dim_style(),
        ));
        Paragraph::new(hint).render(Rect::new(inner.x + 1, footer_y, inner.width - 2, 1), buf);

        let canvas_h = inner.height.saturating_sub(2);
        let canvas_w = inner.width.saturating_sub(2);

        if kitty_images_enabled() {
            if let Some(loaded) = loaded {
                let (avail_w, avail_h) = if self.zoom_pct < 100 {
                    (
                        ((u32::from(canvas_w) * u32::from(self.zoom_pct)) / 100).max(4) as u16,
                        ((u32::from(canvas_h) * u32::from(self.zoom_pct)) / 100).max(2) as u16,
                    )
                } else {
                    (canvas_w, canvas_h)
                };
                let (cols, rows) =
                    compute_image_cell_size(crop_w, crop_h, avail_w, avail_h, cell_px);
                let col = inner.x + 1 + canvas_w.saturating_sub(cols) / 2;
                let row = inner.y + canvas_h.saturating_sub(rows) / 2;
                return Some(ZoomRenderPayload {
                    object_id: loaded.object_id.clone(),
                    col,
                    row,
                    cols,
                    rows,
                    crop_x,
                    crop_y,
                    crop_w,
                    crop_h,
                });
            }
        }

        let title_str = if !img.title.is_empty() {
            img.title.as_str()
        } else if !img.description.is_empty() {
            img.description.as_str()
        } else {
            "Embedded Image"
        };
        let status_msg = if loaded.is_some() {
            "Inline pixel rendering requires Kitty graphics protocol (or GDOCS_DASH_IMAGES=1)."
        } else {
            "Loading embedded image..."
        };
        let info = vec![
            Line::from(""),
            Line::from(Span::styled(
                format!("Title      : {title_str}"),
                theme::text_style().add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                format!("Dimensions : {:.0} × {:.0} pt", img.width_pt, img.height_pt),
                theme::subtext_style(),
            )),
            if let Some(l) = loaded {
                Line::from(Span::styled(
                    format!(
                        "Pixels     : {} × {} px ({} KB PNG)",
                        l.width_px,
                        l.height_px,
                        l.png_bytes.len() / 1024
                    ),
                    theme::subtext_style(),
                ))
            } else {
                Line::from("")
            },
            Line::from(""),
            Line::from(Span::styled(status_msg, theme::dim_style())),
        ];
        Paragraph::new(info).render(
            Rect::new(
                inner.x + 2,
                inner.y + 1,
                canvas_w.saturating_sub(2),
                canvas_h,
            ),
            buf,
        );
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_and_composites_transparent_png_over_white() {
        // Semi-transparent black pixel -> should composite over white to light gray, alpha=255!
        let mut img = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 0, 0]));
        img.put_pixel(0, 0, Rgba([0, 0, 0, 128]));
        let mut raw = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut raw), ImageFormat::Png)
            .unwrap();

        let (png, w, h) = decode_and_normalize_png(&raw).unwrap();
        assert_eq!((w, h), (8, 8));
        assert!(png.starts_with(b"\x89PNG"));

        let decoded = image::load_from_memory(&png).unwrap().to_rgba8();
        // Fully transparent pixel (1,1) became opaque white
        assert_eq!(decoded.get_pixel(1, 1).0, [255, 255, 255, 255]);
        // Half-alpha black pixel (0,0) became opaque gray
        assert_eq!(decoded.get_pixel(0, 0).0[3], 255);
        assert!(decoded.get_pixel(0, 0).0[0] > 100 && decoded.get_pixel(0, 0).0[0] < 140);
    }

    #[test]
    fn cropped_png_b64_produces_exact_subrect() {
        let img = RgbaImage::from_pixel(40, 20, Rgba([100, 150, 200, 255]));
        let mut raw = Vec::new();
        DynamicImage::ImageRgba8(img)
            .write_to(&mut Cursor::new(&mut raw), ImageFormat::Png)
            .unwrap();
        let (cropped_bytes, b64) = cropped_png_b64(&raw, 10, 5, 16, 10).unwrap();
        assert!(!b64.is_empty());
        let sub = image::load_from_memory(&cropped_bytes).unwrap();
        assert_eq!((sub.width(), sub.height()), (16, 10));
    }
}
