//! Async inline image decoding, Kitty graphics state tracking, and zoomable Image Viewer modal.

use std::io::Cursor;

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent};
use dash_ui::modals::centered_rect;
use dash_ui::terminal::{compute_image_cell_size, is_kitty, KittyPlacement};
use dash_ui::theme;
use image::ImageFormat;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Widget};

use crate::docs::ast::InlineImageAst;

/// Decoded embedded Doc image ready for Kitty graphics transmission or fallback inspection.
#[derive(Debug, Clone)]
pub struct LoadedDocImage {
    pub object_id: String,
    pub kitty_id: u32,
    pub png_bytes: Vec<u8>,
    pub width_px: u32,
    pub height_px: u32,
    pub transmitted: bool,
}

/// Decode arbitrary image bytes (PNG/JPEG/GIF/WebP) and normalize to PNG for Kitty graphics.
pub fn decode_and_normalize_png(raw: &[u8]) -> Result<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(raw).context("failed to decode embedded image")?;
    let width = img.width();
    let height = img.height();
    // Cap oversized images to 1400px wide so Kitty transmission stays snappy
    let resized = if width > 1400 {
        let new_h = (u64::from(height) * 1400 / u64::from(width.max(1))) as u32;
        img.resize(1400, new_h.max(1), image::imageops::FilterType::Triangle)
    } else {
        img
    };
    let final_w = resized.width();
    let final_h = resized.height();
    let mut out = Vec::new();
    resized
        .write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .context("failed to encode PNG for Kitty graphics")?;
    Ok((out, final_w, final_h))
}

#[derive(Debug, Clone, Default)]
pub struct ImageZoomModal {
    pub open: bool,
    pub images: Vec<InlineImageAst>,
    pub index: usize,
    pub zoom_pct: u16,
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
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('z') => {
                self.open = false;
            }
            KeyCode::Char('+') | KeyCode::Char('=') => {
                self.zoom_pct = (self.zoom_pct + 15).min(150);
            }
            KeyCode::Char('-') => {
                self.zoom_pct = self.zoom_pct.saturating_sub(15).max(40);
            }
            KeyCode::Char('0') => {
                self.zoom_pct = 100;
            }
            KeyCode::Char(']') | KeyCode::Right | KeyCode::Char('l') if !self.images.is_empty() => {
                self.index = (self.index + 1) % self.images.len();
            }
            KeyCode::Char('[') | KeyCode::Left | KeyCode::Char('h') if !self.images.is_empty() => {
                self.index = (self.index + self.images.len() - 1) % self.images.len();
            }
            _ => {}
        }
        true
    }

    /// Render the zoom modal frame and return an optional Kitty placement for the active image.
    pub fn render(
        &self,
        area: Rect,
        buf: &mut Buffer,
        loaded: Option<&LoadedDocImage>,
        cell_px: (u16, u16),
    ) -> Option<KittyPlacement> {
        if !self.open {
            return None;
        }
        let img = self.current_image()?;
        let rect = centered_rect(82, 82, area);
        Clear.render(rect, buf);

        let title_str = if !img.title.is_empty() {
            img.title.as_str()
        } else if !img.description.is_empty() {
            img.description.as_str()
        } else {
            "Embedded Image"
        };
        let block = Block::default()
            .title(format!(
                " 󰋩 {} ({}/{}) · Zoom {}% ",
                title_str,
                self.index + 1,
                self.images.len(),
                self.zoom_pct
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
            "+/-: Zoom · 0: Reset · [/]: Prev/Next · Esc/q: Close",
            theme::dim_style(),
        ));
        Paragraph::new(hint).render(Rect::new(inner.x + 1, footer_y, inner.width - 2, 1), buf);

        let canvas_h = inner.height.saturating_sub(2);
        let canvas_w = inner.width.saturating_sub(2);

        if is_kitty() {
            if let Some(loaded) = loaded {
                let scaled_w = (u32::from(canvas_w) * u32::from(self.zoom_pct) / 100)
                    .clamp(4, u32::from(canvas_w)) as u16;
                let scaled_h = (u32::from(canvas_h) * u32::from(self.zoom_pct) / 100)
                    .clamp(2, u32::from(canvas_h)) as u16;
                let (cols, rows) = compute_image_cell_size(
                    loaded.width_px,
                    loaded.height_px,
                    scaled_w,
                    scaled_h,
                    cell_px,
                );
                let col = inner.x + 1 + canvas_w.saturating_sub(cols) / 2;
                let row = inner.y + canvas_h.saturating_sub(rows) / 2;
                return Some(KittyPlacement {
                    image_id: loaded.kitty_id,
                    col,
                    row,
                    cols,
                    rows,
                    src_y: 0,
                    src_h: 0,
                });
            }
        }

        // Clean fallback on non-Kitty terminals or while loading
        let status_msg = if loaded.is_some() {
            "Inline pixel rendering requires Kitty graphics protocol (Kitty / Ghostty)."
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
    fn decodes_and_normalizes_minimal_png() {
        // Generate a tiny 4x4 RGBA image in memory
        let img = image::RgbaImage::from_pixel(4, 4, image::Rgba([137, 180, 250, 255]));
        let mut raw = Vec::new();
        img.write_to(&mut Cursor::new(&mut raw), ImageFormat::Png)
            .unwrap();
        let (png, w, h) = decode_and_normalize_png(&raw).unwrap();
        assert_eq!((w, h), (4, 4));
        assert!(png.starts_with(b"\x89PNG"));
    }
}
