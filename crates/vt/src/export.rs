use std::fmt::Write as _;

use libghostty_vt::screen::CellContentTag;
use libghostty_vt::style::{Style, StyleColor, Underline};
use libghostty_vt::terminal::{Point as VtPoint, PointCoordinate};

use crate::grid::Grid;
use crate::term::Terminal;

pub const DEFAULT_RECENT_LINES: usize = 80;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadSource {
    Visible,
    Recent,
    RecentUnwrapped,
    Detection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFormat {
    Text,
    Ansi,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadSnapshot {
    pub text: String,
    pub truncated: bool,
}

impl Terminal {
    pub fn read_snapshot(
        &self,
        source: ReadSource,
        lines: Option<usize>,
        format: ReadFormat,
    ) -> ReadSnapshot {
        let format = if matches!(source, ReadSource::Detection) {
            ReadFormat::Text
        } else {
            format
        };
        let (first_row, end_row) = (self.first_row(), self.end_row());
        let total = end_row.saturating_sub(first_row);
        if total == 0 {
            return ReadSnapshot {
                text: String::new(),
                truncated: false,
            };
        }
        let vp_rows = u64::from(self.size().1);
        let vp_top = self.viewport_top().clamp(first_row, end_row);
        let vp_end = vp_top.saturating_add(vp_rows).min(end_row);

        let effective_end = match source {
            ReadSource::Visible if lines.is_none() => vp_end,
            ReadSource::Visible => {
                // Skip trailing blank padding rows when slicing --lines from a tall viewport.
                let mut last_non_blank = None;
                let mut r = vp_end;
                while r > vp_top {
                    r -= 1;
                    if self.row(r).is_some_and(|row| !row.is_blank()) {
                        last_non_blank = Some(r + 1);
                        break;
                    }
                }
                last_non_blank.unwrap_or(vp_top)
            }
            ReadSource::Recent | ReadSource::RecentUnwrapped | ReadSource::Detection => {
                // Skip trailing blank padding rows (e.g., unused rows on a tall headless terminal).
                let mut last_non_blank = None;
                let mut r = end_row;
                while r > first_row {
                    r -= 1;
                    if self.row(r).is_some_and(|row| !row.is_blank()) {
                        last_non_blank = Some(r + 1);
                        break;
                    }
                }
                last_non_blank.unwrap_or(first_row)
            }
        };
        let eff_total = effective_end.saturating_sub(first_row);
        if eff_total == 0 && !matches!(source, ReadSource::Visible) {
            return ReadSnapshot {
                text: String::new(),
                truncated: false,
            };
        }

        let (start, end, truncated) = match source {
            ReadSource::Visible => {
                let avail = vp_end.saturating_sub(vp_top);
                let eff_avail = effective_end.saturating_sub(vp_top);
                let take = lines.map_or(eff_avail, |n| {
                    u64::try_from(n).unwrap_or(u64::MAX).min(eff_avail)
                });
                (
                    effective_end.saturating_sub(take),
                    effective_end,
                    take < avail && lines.is_some(),
                )
            }
            ReadSource::Recent | ReadSource::RecentUnwrapped => {
                let want = u64::try_from(lines.unwrap_or(DEFAULT_RECENT_LINES)).unwrap_or(u64::MAX);
                let take = want.min(eff_total);
                (
                    effective_end.saturating_sub(take),
                    effective_end,
                    take < eff_total,
                )
            }
            ReadSource::Detection => {
                let take = lines.map_or(eff_total, |n| {
                    u64::try_from(n).unwrap_or(u64::MAX).min(eff_total)
                });
                (
                    effective_end.saturating_sub(take),
                    effective_end,
                    take < eff_total,
                )
            }
        };

        let unwrap = matches!(source, ReadSource::RecentUnwrapped);
        let mut out = String::new();
        let mut prev_wrapped = false;
        let mut emitted = false;
        for row in start..end {
            let line = match format {
                ReadFormat::Text => self.row(row).map(|r| {
                    let s = if unwrap && r.wrapped {
                        r.as_str()
                    } else {
                        r.trimmed()
                    };
                    (s.to_owned(), r.wrapped)
                }),
                ReadFormat::Ansi => self.ansi_row(row, unwrap),
            };
            let Some((text, wrapped)) = line else {
                continue;
            };
            if emitted && !(unwrap && prev_wrapped) {
                out.push('\n');
            }
            out.push_str(&text);
            emitted = true;
            prev_wrapped = wrapped;
        }
        ReadSnapshot {
            text: out,
            truncated,
        }
    }

    fn ansi_row(&self, row: u64, keep_trailing_spaces_if_wrapped: bool) -> Option<(String, bool)> {
        let cols = self.size().0;
        let first = self.screen_point(crate::grid::Point::new(row, 0))?;
        let VtPoint::Screen(start) = first else {
            return None;
        };
        let wrapped = self
            .vt()
            .grid_ref(VtPoint::Screen(start))
            .and_then(|g| g.row())
            .and_then(libghostty_vt::screen::Row::is_wrapped)
            .ok()?;

        let mut cells: Vec<(String, Style, u8)> = Vec::with_capacity(usize::from(cols));
        let mut buf = String::new();
        for x in 0..cols {
            let coord = PointCoordinate { x, y: start.y };
            let Ok(grid_ref) = self.vt().grid_ref(VtPoint::Screen(coord)) else {
                break;
            };
            let width = read_cell_at(&grid_ref, &mut buf).unwrap_or(1);
            let mut style = grid_ref.style().unwrap_or_default();
            if let Ok(raw) = grid_ref.cell()
                && let Ok(tag) = raw.content_tag()
            {
                match tag {
                    CellContentTag::BgColorPalette => {
                        if let Ok(p) = raw.bg_color_palette() {
                            style.bg_color = StyleColor::Palette(p);
                        }
                    }
                    CellContentTag::BgColorRgb => {
                        if let Ok(rgb) = raw.bg_color_rgb() {
                            style.bg_color = StyleColor::Rgb(rgb);
                        }
                    }
                    _ => {}
                }
            }
            if width > 0 {
                cells.push((buf.clone(), style, width));
            }
        }

        // Trim trailing default-styled spaces unless preserving a soft-wrapped boundary.
        if !(keep_trailing_spaces_if_wrapped && wrapped) {
            while cells
                .last()
                .is_some_and(|(txt, style, _)| txt.trim().is_empty() && is_plain_style(*style))
            {
                cells.pop();
            }
        }

        let mut out = String::new();
        let mut current = Style::default();
        let mut any_styled = false;
        for (txt, style, _) in cells {
            if style != current {
                write_sgr(&mut out, style);
                if !is_plain_style(style) {
                    any_styled = true;
                }
                current = style;
            }
            out.push_str(&txt);
        }
        if any_styled && !is_plain_style(current) {
            out.push_str("\x1b[0m");
        }
        Some((out, wrapped))
    }
}

fn is_plain_style(style: Style) -> bool {
    style.fg_color == StyleColor::None
        && style.bg_color == StyleColor::None
        && !style.bold
        && !style.faint
        && !style.italic
        && style.underline == Underline::None
        && !style.blink
        && !style.inverse
        && !style.invisible
        && !style.strikethrough
}

fn write_sgr(out: &mut String, style: Style) {
    let mut codes: Vec<String> = vec!["0".to_owned()];
    if !is_plain_style(style) {
        if style.bold {
            codes.push("1".to_owned());
        }
        if style.faint {
            codes.push("2".to_owned());
        }
        if style.italic {
            codes.push("3".to_owned());
        }
        if style.underline != Underline::None {
            codes.push("4".to_owned());
        }
        if style.blink {
            codes.push("5".to_owned());
        }
        if style.inverse {
            codes.push("7".to_owned());
        }
        if style.invisible {
            codes.push("8".to_owned());
        }
        if style.strikethrough {
            codes.push("9".to_owned());
        }
        push_color(&mut codes, style.fg_color, true);
        push_color(&mut codes, style.bg_color, false);
    }
    let _ = write!(out, "\x1b[{}m", codes.join(";"));
}

fn push_color(codes: &mut Vec<String>, color: StyleColor, fg: bool) {
    match color {
        StyleColor::None => {}
        StyleColor::Palette(idx) => {
            let n = idx.0;
            if n < 8 {
                codes.push((if fg { 30 } else { 40 } + u16::from(n)).to_string());
            } else if n < 16 {
                codes.push((if fg { 90 } else { 100 } + u16::from(n - 8)).to_string());
            } else {
                codes.push(if fg { "38" } else { "48" }.to_owned());
                codes.push("5".to_owned());
                codes.push(n.to_string());
            }
        }
        StyleColor::Rgb(rgb) => {
            codes.push(if fg { "38" } else { "48" }.to_owned());
            codes.push("2".to_owned());
            codes.push(rgb.r.to_string());
            codes.push(rgb.g.to_string());
            codes.push(rgb.b.to_string());
        }
    }
}

pub(crate) fn read_cell_at(
    grid_ref: &libghostty_vt::screen::GridRef<'_>,
    text: &mut String,
) -> Option<u8> {
    use libghostty_vt::screen::{Cell, CellWide};
    let width = match grid_ref.cell().and_then(Cell::wide).ok()? {
        CellWide::Narrow => 1,
        CellWide::Wide => 2,
        CellWide::SpacerTail | CellWide::SpacerHead => 0,
    };
    text.clear();
    let mut chars = ['\0'; 16];
    match grid_ref.graphemes(&mut chars) {
        Ok(len) => text.extend(&chars[..len]),
        Err(libghostty_vt::Error::OutOfSpace { required }) => {
            let mut chars = vec!['\0'; required];
            let len = grid_ref.graphemes(&mut chars).unwrap_or(0);
            text.extend(&chars[..len]);
        }
        Err(_) => {}
    }
    if width > 0 && (text.is_empty() || text.starts_with('\u{10EEEE}')) {
        text.clear();
        text.push(' ');
    }
    Some(width)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::term::Options;

    #[test]
    fn visible_and_recent_snapshot_respect_lines_and_truncation() {
        let mut term = Terminal::new(20, 4, Options::default()).unwrap();
        for i in 1..=8 {
            if i < 8 {
                term.feed(format!("line-{i}\r\n").as_bytes());
            } else {
                term.feed(format!("line-{i}").as_bytes());
            }
        }
        let visible = term.read_snapshot(ReadSource::Visible, None, ReadFormat::Text);
        let vis_lines: Vec<&str> = visible.text.lines().collect();
        assert_eq!(vis_lines, ["line-5", "line-6", "line-7", "line-8"]);
        assert!(!visible.truncated);

        let vis_last2 = term.read_snapshot(ReadSource::Visible, Some(2), ReadFormat::Text);
        assert!(vis_last2.truncated);
        assert_eq!(vis_last2.text.lines().count(), 2);

        let recent_all = term.read_snapshot(ReadSource::Recent, Some(80), ReadFormat::Text);
        assert!(recent_all.text.contains("line-1"));
        assert!(recent_all.text.contains("line-8"));
        assert!(!recent_all.truncated);

        let recent_3 = term.read_snapshot(ReadSource::Recent, Some(3), ReadFormat::Text);
        assert!(recent_3.truncated);
        assert_eq!(recent_3.text.lines().count(), 3);
    }

    #[test]
    fn recent_unwrapped_joins_soft_wrapped_lines() {
        let mut term = Terminal::new(10, 5, Options::default()).unwrap();
        term.feed(b"ABCDEFGHIJKLMNO\r\nnext");
        let wrapped = term.read_snapshot(ReadSource::Recent, None, ReadFormat::Text);
        assert!(wrapped.text.contains("ABCDEFGHIJ\nKLMNO"));
        let unwrapped = term.read_snapshot(ReadSource::RecentUnwrapped, None, ReadFormat::Text);
        assert!(unwrapped.text.contains("ABCDEFGHIJKLMNO"));
        assert!(unwrapped.text.contains("\nnext"));
    }

    #[test]
    fn ansi_format_emits_sgr_and_detection_stays_plain() {
        let mut term = Terminal::new(40, 4, Options::default()).unwrap();
        term.feed(b"\x1b[1;31mRED\x1b[0m \x1b[38;2;10;20;30mRGB\x1b[0m");
        let ansi = term.read_snapshot(ReadSource::Visible, None, ReadFormat::Ansi);
        assert!(ansi.text.contains("\x1b["), "expected SGR: {:?}", ansi.text);
        assert!(
            ansi.text.contains("1;31"),
            "expected bold red: {:?}",
            ansi.text
        );
        assert!(
            ansi.text.contains("38;2;10;20;30"),
            "expected rgb fg: {:?}",
            ansi.text
        );
        assert!(ansi.text.contains("RED"));
        assert!(ansi.text.contains("RGB"));

        let detection = term.read_snapshot(ReadSource::Detection, None, ReadFormat::Ansi);
        assert!(!detection.text.contains("\x1b["));
        assert!(detection.text.contains("RED RGB"));
    }

    #[test]
    fn recent_trims_trailing_blank_padding_on_tall_screens() {
        let mut term = Terminal::new(40, 120, Options::default()).unwrap();
        term.feed(b"TOP-LINE\r\nSECOND-LINE");
        let recent = term.read_snapshot(ReadSource::Recent, Some(80), ReadFormat::Text);
        assert_eq!(recent.text, "TOP-LINE\nSECOND-LINE");
        let unwrapped = term.read_snapshot(ReadSource::RecentUnwrapped, Some(80), ReadFormat::Text);
        assert_eq!(unwrapped.text, "TOP-LINE\nSECOND-LINE");
    }

    #[test]
    fn visible_with_lines_trims_trailing_blank_padding_on_tall_screens() {
        let mut term = Terminal::new(40, 120, Options::default()).unwrap();
        term.feed(b"TOP-LINE\r\nSECOND-LINE");
        let visible = term.read_snapshot(ReadSource::Visible, Some(30), ReadFormat::Text);
        assert_eq!(visible.text, "TOP-LINE\nSECOND-LINE");
        assert!(visible.truncated);
    }

    #[test]
    fn recent_unwrapped_preserves_trailing_space_across_soft_wrap() {
        let mut term = Terminal::new(10, 5, Options::default()).unwrap();
        term.feed(b"123456789 next");
        let unwrapped = term.read_snapshot(ReadSource::RecentUnwrapped, None, ReadFormat::Text);
        assert!(
            unwrapped.text.contains("123456789 next"),
            "expected preserved space, got {:?}",
            unwrapped.text
        );
    }
}
