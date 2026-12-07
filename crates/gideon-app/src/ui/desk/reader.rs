//! The desktop layout's manga reader: the chapter takes over the window.
//!
//! The Kobo reader (`crate::reader::Reader`) renders for an e-ink panel —
//! dithered greys, a page indicator stamped in the corner, a refresh policy
//! — and its whole interface is gestures. On the Mac the page is shown in
//! full colour, scaled smoothly, with an auto-hiding toolbar (back, title,
//! chapter, the page, layout and direction) and a page scrubber along the
//! bottom, as the approved design draws it. A landscape window wide enough
//! for two pages shows a spread (the cover alone, then pairs), right to left
//! when the chapter says it is manga or the series was set that way.
//!
//! Input: arrows, Space and Page Up/Down turn pages (← is next in right to
//! left), ⌘→ goes on to the next chapter, Esc or ⌘[ goes back to the
//! Library with the selection kept. The wheel and a two-finger scroll turn
//! pages; a click in the left or right third turns, the middle third
//! toggles the toolbar. Any other ⌘ shortcut leaves the chapter and is then
//! handled by the window as usual (see `DeskState::pending_key`).
//!
//! Progress is saved on every turn, through the same store the Kobo reader
//! uses, so a crash or a quit never loses the place.

use std::time::{Duration, Instant};

use gideon_core::CbzDocument;
use image::DynamicImage;

use super::*;

/// The reader toolbar's height, in points.
pub(in crate::ui) const RD_TOOLBAR_PT: f32 = 48.0;
/// The scrubber bar's height.
pub(in crate::ui) const RD_BOTTOM_PT: f32 = 54.0;
/// The toolbars hide this long after the pointer last moved.
const CHROME_HIDE: Duration = Duration::from_millis(2000);
/// A spread needs a landscape window at least this wide (points) …
const SPREAD_MIN_PT: f32 = 900.0;
/// … and at least this much wider than tall.
const SPREAD_ASPECT: f32 = 1.15;
/// Scroll travel (points) that turns one page.
const WHEEL_STEP_PT: f32 = 60.0;
/// After a wheel turn, ignore the rest of the flick for this long.
const WHEEL_SETTLE: Duration = Duration::from_millis(350);
/// Where no page is.
const READER_BG: [u8; 3] = [0xEC, 0xEB, 0xE8];

/// A reader toolbar control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum RTool {
    Back,
    Single,
    Spread,
    Rtl,
    Ltr,
    Scrub,
    NextChapter,
}

/// One chapter open in the desktop reader.
pub(in crate::ui) struct DeskReader {
    doc: CbzDocument,
    /// The first page of what is shown (the left one of a left-to-right
    /// spread, the right one of a right-to-left one).
    pub page: usize,
    pub count: usize,
    pub rtl: bool,
    /// The user asked for one page at a time even when a spread fits.
    pub single: bool,
    /// The toolbars are showing.
    pub chrome: bool,
    chrome_at: Instant,
    pub hover: Option<RTool>,
    wheel: i32,
    wheel_quiet_until: Option<Instant>,
    pub title: String,
    pub chapter: String,
    pub next_available: bool,
    /// Which pages are wider than tall (a spread page already), once known.
    wide: Vec<Option<bool>>,
    /// Decoded pages, newest last.
    decoded: Vec<(usize, DynamicImage)>,
    /// Pages scaled for the screen: (page, width, height, pixels).
    scaled: Vec<(usize, u32, u32, RgbPage)>,
}

impl DeskReader {
    pub fn new(doc: CbzDocument, title: String, chapter: String) -> Self {
        let count = doc.page_count().max(1);
        Self {
            doc,
            page: 0,
            count,
            rtl: false,
            single: false,
            chrome: true,
            chrome_at: Instant::now(),
            hover: None,
            wheel: 0,
            wheel_quiet_until: None,
            title,
            chapter,
            next_available: false,
            wide: vec![None; count],
            decoded: Vec::new(),
            scaled: Vec::new(),
        }
    }

    fn image(&mut self, i: usize) -> Option<&DynamicImage> {
        if !self.decoded.iter().any(|(p, _)| *p == i) {
            let image = match self.doc.decode_page(i) {
                Ok(image) => image,
                Err(e) => {
                    eprintln!("reader: page {} failed to load: {e:#}", i + 1);
                    return None;
                }
            };
            if let Some(w) = self.wide.get_mut(i) {
                *w = Some(image.width() > image.height());
            }
            self.decoded.push((i, image));
            if self.decoded.len() > 4 {
                self.decoded.remove(0);
            }
        }
        self.decoded.iter().find(|(p, _)| *p == i).map(|(_, im)| im)
    }

    /// Whether page `i` is a spread on its own (wider than tall).
    fn is_wide(&mut self, i: usize) -> bool {
        if i >= self.count {
            return false;
        }
        if let Some(Some(w)) = self.wide.get(i) {
            return *w;
        }
        self.image(i);
        self.wide.get(i).copied().flatten().unwrap_or(false)
    }

    /// The pages a view starting at `start` shows: the cover and wide pages
    /// alone, otherwise two side by side when `spread`.
    pub fn view_at(&mut self, start: usize, spread: bool) -> Vec<usize> {
        let start = start.min(self.count - 1);
        if !spread || self.single || start == 0 || self.is_wide(start) {
            return vec![start];
        }
        if start + 1 < self.count && !self.is_wide(start + 1) {
            vec![start, start + 1]
        } else {
            vec![start]
        }
    }

    /// Line the current page up with the spread pairs (1–2, 3–4, …): a
    /// resume or a scrub can land on the right-hand page of a pair.
    pub fn align(&mut self, spread: bool) {
        if !spread || self.single || self.page == 0 || self.page % 2 == 1 {
            return;
        }
        let left = self.page - 1;
        if left > 0 && !self.is_wide(left) && !self.is_wide(self.page) {
            self.page = left;
        }
    }

    /// Forward one view; false at the end of the chapter.
    pub fn next(&mut self, spread: bool) -> bool {
        let view = self.view_at(self.page, spread);
        let next = view.last().copied().unwrap_or(self.page) + 1;
        if next >= self.count {
            return false;
        }
        self.page = next;
        true
    }

    /// Back one view; false at the first page.
    pub fn prev(&mut self, spread: bool) -> bool {
        if self.page == 0 {
            return false;
        }
        if self.page >= 2 {
            let pair = self.view_at(self.page - 2, spread);
            if pair.len() == 2 && pair[1] == self.page - 1 {
                self.page -= 2;
                return true;
            }
        }
        self.page -= 1;
        true
    }

    /// The last page on screen (what progress records).
    pub fn last_shown(&mut self, spread: bool) -> usize {
        let view = self.view_at(self.page, spread);
        view.last().copied().unwrap_or(self.page)
    }

    /// "11–12 / 14", or "7 / 14".
    pub fn page_label(&mut self, spread: bool) -> String {
        let view = self.view_at(self.page, spread);
        match view.as_slice() {
            [a, b] => format!("{}\u{2013}{} / {}", a + 1, b + 1, self.count),
            _ => format!("{} / {}", self.page + 1, self.count),
        }
    }

    /// Page `i` scaled to fit `w` x `h`, cached.
    fn fitted(&mut self, i: usize, w: u32, h: u32) -> Option<RgbPage> {
        if let Some((_, _, _, page)) = self
            .scaled
            .iter()
            .find(|(p, sw, sh, _)| *p == i && *sw == w && *sh == h)
        {
            return Some(page.clone());
        }
        let image = self.image(i)?;
        let (iw, ih) = (image.width().max(1), image.height().max(1));
        let k = (w as f32 / iw as f32).min(h as f32 / ih as f32);
        let (tw, th) = (
            ((iw as f32 * k).round() as u32).max(1),
            ((ih as f32 * k).round() as u32).max(1),
        );
        let rgb = image
            .resize_exact(tw, th, image::imageops::FilterType::Triangle)
            .to_rgb8();
        let page = RgbPage {
            width: tw,
            height: th,
            pixels: rgb.into_raw(),
        };
        self.scaled.push((i, w, h, page.clone()));
        if self.scaled.len() > 6 {
            self.scaled.remove(0);
        }
        Some(page)
    }

    fn show_chrome(&mut self) -> bool {
        self.chrome_at = Instant::now();
        let was = self.chrome;
        self.chrome = true;
        !was
    }
}

/// Where the reader's parts are in a `width` x `height` window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::ui) struct ReaderGeom {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub toolbar: Rect,
    pub bottom: Rect,
    /// A spread fits.
    pub spread: bool,
}

impl ReaderGeom {
    pub fn new(width: u32, height: u32, scale: f32) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let px = |pt: f32| (pt * scale).round() as u32;
        let points = width as f32 / scale;
        let tb = px(RD_TOOLBAR_PT).min(height);
        let bb = px(RD_BOTTOM_PT).min(height.saturating_sub(tb));
        Self {
            width,
            height,
            scale,
            toolbar: Rect::new(0, 0, width, tb),
            bottom: Rect::new(0, height - bb, width, bb),
            spread: points >= SPREAD_MIN_PT && width as f32 >= height as f32 * SPREAD_ASPECT,
        }
    }

    fn px(&self, pt: f32) -> u32 {
        (pt * self.scale).round() as u32
    }

    fn pxf(&self, pt: f32) -> f32 {
        pt * self.scale
    }

    /// The scrubber's track inside the bottom bar.
    fn track(&self) -> Rect {
        let b = self.bottom;
        let left = self.px(120.0);
        let right = self.px(190.0);
        let h = self.px(10.0).max(2);
        Rect::new(
            left,
            b.y + b.h.saturating_sub(h) / 2,
            b.w.saturating_sub(left + right),
            h,
        )
    }

    /// As a desktop-layout [`Geom`], for the shared drawing helpers.
    fn as_geom(&self) -> Geom {
        Geom::new(self.width, self.height, self.scale, true)
    }
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    pub(in crate::ui) fn desk_reader_geom(&self) -> ReaderGeom {
        let scale = self.desk.as_ref().map_or(1.0, |d| d.scale());
        ReaderGeom::new(self.display.width(), self.display.height(), scale)
    }

    /// The reader's toolbar controls and where they sit.
    pub(in crate::ui) fn desk_reader_tools(
        &self,
        r: &DeskReader,
        g: &ReaderGeom,
    ) -> Vec<(RTool, Rect)> {
        let bar = g.toolbar;
        let icon = g.px(26.0);
        let mut out = vec![(
            RTool::Back,
            Rect::new(
                g.px(10.0),
                bar.y + bar.h.saturating_sub(icon) / 2,
                icon,
                icon,
            ),
        )];
        let h = g.px(22.0);
        let y = bar.y + bar.h.saturating_sub(h) / 2;
        let px = g.pxf(12.0);
        let seg = |label: &str| measure_text(px, label, true) + g.px(18.0);
        let mut right = g.width.saturating_sub(g.px(14.0));
        // ← RTL | LTR →
        let ltr_w = seg("LTR \u{2192}");
        let rtl_w = seg("\u{2190} RTL");
        let ltr = Rect::new(right.saturating_sub(ltr_w), y, ltr_w, h);
        let rtl = Rect::new(ltr.x.saturating_sub(rtl_w - 1), y, rtl_w, h);
        out.push((RTool::Ltr, ltr));
        out.push((RTool::Rtl, rtl));
        right = rtl.x.saturating_sub(g.px(12.0));
        if g.spread {
            let spread_w = seg("Spread");
            let single_w = seg("Single");
            let spread = Rect::new(right.saturating_sub(spread_w), y, spread_w, h);
            let single = Rect::new(spread.x.saturating_sub(single_w - 1), y, single_w, h);
            out.push((RTool::Spread, spread));
            out.push((RTool::Single, single));
        }
        out.push((RTool::Scrub, g.track()));
        if r.next_available {
            let b = g.bottom;
            let label = "Next chapter \u{2318}\u{2192}";
            let w = measure_text(g.pxf(12.0), label, true) + g.px(16.0);
            out.push((
                RTool::NextChapter,
                Rect::new(
                    b.right().saturating_sub(w + g.px(10.0)),
                    b.y + b.h.saturating_sub(h) / 2,
                    w,
                    h,
                ),
            ));
        }
        out
    }

    /// Compose the reader's frame: the page or the spread, and the toolbars
    /// when they are showing.
    pub(in crate::ui) fn compose_desk_reader(&self, r: &mut DeskReader) -> RgbPage {
        let g = self.desk_reader_geom();
        let mut frame = RgbPage::new_white(g.width.max(1), g.height.max(1));
        fill_rect_rgb(&mut frame, 0, 0, g.width, g.height, READER_BG);
        let view = r.view_at(r.page, g.spread);
        let margin = g.px(6.0);
        let area_h = g.height.saturating_sub(margin * 2);
        let n = view.len() as u32;
        let slot_w = g.width.saturating_sub(margin * 2) / n.max(1);
        // Fit every page first, then centre the whole spread so the two
        // pages meet at the gutter.
        // Dark: the pages are drawn pre-flipped, so the frame's dark mapping
        // gives them back their own colours (see `appearance`).
        let dark = self.desk_dark();
        let pages: Vec<(usize, Option<RgbPage>)> = view
            .iter()
            .map(|&i| {
                let mut page = r.fitted(i, slot_w, area_h);
                if let Some(p) = page.as_mut() {
                    super::appearance::protect_rgb(&mut p.pixels, dark);
                }
                (i, page)
            })
            .collect();
        let total_w: u32 = pages
            .iter()
            .map(|(_, p)| p.as_ref().map_or(slot_w, |p| p.width))
            .sum();
        let mut x = g.width.saturating_sub(total_w) / 2;
        let ordered: Vec<&(usize, Option<RgbPage>)> = if r.rtl {
            pages.iter().rev().collect()
        } else {
            pages.iter().collect()
        };
        for (i, page) in ordered {
            match page {
                Some(p) => {
                    let y = g.height.saturating_sub(p.height) / 2;
                    copy_into_rgb(&mut frame, p, x, y);
                    x += p.width;
                }
                None => {
                    let r = Rect::new(x, margin, slot_w, area_h);
                    fill_rect_rgb(&mut frame, r.x, r.y, r.w, r.h, WHITE);
                    centered_text(
                        &mut frame,
                        r,
                        g.pxf(14.0),
                        &format!("Page {} could not be read", i + 1),
                        false,
                        MUTED,
                    );
                    x += slot_w;
                }
            }
        }
        if n == 2 {
            // The gutter: a hairline where the pages meet.
            let gx = g.width.saturating_sub(total_w) / 2
                + ordered_first_width(&pages, r.rtl).unwrap_or(slot_w);
            fill_rect_rgb(&mut frame, gx, 0, 1, g.height, [0xD8, 0xD6, 0xD2]);
        }
        if r.chrome {
            self.draw_desk_reader_chrome(&mut frame, r, &g);
        }
        frame
    }

    fn draw_desk_reader_chrome(&self, frame: &mut RgbPage, r: &mut DeskReader, g: &ReaderGeom) {
        let t = self.desk_theme();
        let dg = g.as_geom();
        let bar = g.toolbar;
        fill_rect_rgb(frame, bar.x, bar.y, bar.w, bar.h, WHITE);
        fill_rect_rgb(frame, 0, bar.bottom(), g.width, 1, BLACK);
        let b = g.bottom;
        fill_rect_rgb(frame, b.x, b.y, b.w, b.h, WHITE);
        fill_rect_rgb(frame, 0, b.y.saturating_sub(1), g.width, 1, BLACK);
        let tools = self.desk_reader_tools(r, g);
        let label = r.page_label(g.spread);
        let spread_on = g.spread && !r.single;
        for (tool, rect) in &tools {
            let hot = r.hover == Some(*tool);
            match tool {
                RTool::Back => {
                    if hot {
                        fill_rect_rgb(frame, rect.x, rect.y, rect.w, rect.h, t.accent_wash());
                    }
                    let s = g.px(10.0) as i32;
                    let (cx, cy) = ((rect.x + rect.w / 2) as i32, (rect.y + rect.h / 2) as i32);
                    stroke_line(frame, cx + s / 4, cy - s / 2, cx - s / 4, cy, &dg, BLACK);
                    stroke_line(frame, cx - s / 4, cy, cx + s / 4, cy + s / 2, &dg, BLACK);
                }
                RTool::Single | RTool::Spread | RTool::Rtl | RTool::Ltr => {
                    let on = match tool {
                        RTool::Single => !spread_on,
                        RTool::Spread => spread_on,
                        RTool::Rtl => r.rtl,
                        _ => !r.rtl,
                    };
                    let text_label = match tool {
                        RTool::Single => "Single",
                        RTool::Spread => "Spread",
                        RTool::Rtl => "\u{2190} RTL",
                        _ => "LTR \u{2192}",
                    };
                    let fill = if on {
                        BLACK
                    } else if hot {
                        t.accent_wash()
                    } else {
                        WHITE
                    };
                    fill_rect_rgb(frame, rect.x, rect.y, rect.w, rect.h, fill);
                    stroke_rect(frame, *rect, &dg, BLACK);
                    centered_text(
                        frame,
                        *rect,
                        g.pxf(12.0),
                        text_label,
                        on,
                        if on { WHITE } else { BLACK },
                    );
                }
                RTool::Scrub => {
                    let track = *rect;
                    fill_rect_rgb(
                        frame,
                        track.x,
                        track.y,
                        track.w,
                        track.h,
                        [0xD8, 0xD8, 0xD8],
                    );
                    let last = r.last_shown(g.spread);
                    let frac = if r.count <= 1 {
                        1.0
                    } else {
                        last as f32 / (r.count - 1) as f32
                    };
                    let filled = (track.w as f32 * frac.clamp(0.0, 1.0)) as u32;
                    let fx = if r.rtl {
                        track.right().saturating_sub(filled)
                    } else {
                        track.x
                    };
                    fill_rect_rgb(frame, fx, track.y, filled, track.h, t.accent);
                    // The grip: where you are, standing proud of the track.
                    let grip = g.px(4.0).max(2);
                    let gx = if r.rtl {
                        fx
                    } else {
                        (track.x + filled).saturating_sub(grip / 2)
                    };
                    fill_rect_rgb(
                        frame,
                        gx.min(track.right().saturating_sub(grip)),
                        track.y.saturating_sub(g.px(3.0)),
                        grip,
                        track.h + g.px(6.0),
                        t.accent,
                    );
                }
                RTool::NextChapter => {
                    if hot {
                        fill_rect_rgb(frame, rect.x, rect.y, rect.w, rect.h, t.accent_wash());
                    }
                    centered_text(
                        frame,
                        *rect,
                        g.pxf(12.0),
                        "Next chapter \u{2318}\u{2192}",
                        true,
                        BLACK,
                    );
                }
            }
        }
        // Title, chapter and the page, after the back button.
        let back_right = tools
            .iter()
            .find(|(t, _)| *t == RTool::Back)
            .map_or(0, |(_, r)| r.right());
        let controls_left = tools
            .iter()
            .filter(|(t, _)| matches!(t, RTool::Single | RTool::Spread | RTool::Rtl | RTool::Ltr))
            .map(|(_, r)| r.x)
            .min()
            .unwrap_or(g.width);
        let tx = back_right + g.px(10.0);
        let px = g.pxf(14.0);
        let ty = bar.y + bar.h.saturating_sub(px as u32) / 2;
        let room = controls_left.saturating_sub(tx + g.px(16.0));
        let w = text(frame, tx, ty, px, &r.title, room * 3 / 5, true, BLACK);
        let cx = tx + w + g.px(10.0);
        let detail = format!("{} \u{00B7} {}", r.chapter, label);
        text(
            frame,
            cx,
            ty + g.px(1.5),
            g.pxf(12.5),
            &detail,
            (tx + room).saturating_sub(cx),
            false,
            BLACK,
        );
        // The page count at the left of the scrubber, the end of the
        // chapter at its right.
        let spx = g.pxf(12.0);
        let sy = b.y + b.h.saturating_sub(spx as u32) / 2;
        text(
            frame,
            g.px(16.0),
            sy,
            spx,
            &label,
            g.px(100.0),
            false,
            BLACK,
        );
        if !r.next_available {
            let end = if r.last_shown(g.spread) + 1 >= r.count {
                "End of chapter"
            } else {
                "Last chapter"
            };
            let ew = measure_text(spx, end, false);
            text(
                frame,
                b.right().saturating_sub(ew + g.px(16.0)),
                sy,
                spx,
                end,
                ew,
                false,
                MUTED,
            );
        }
    }

    fn paint_desk_reader(&mut self, r: &mut DeskReader, mode: RefreshMode) -> Result<()> {
        let mut frame = self.compose_desk_reader(r);
        if self.desk_dark() {
            super::appearance::to_dark(&mut frame);
        }
        self.display.blit_rgb(&frame, 0)?;
        self.display.flush(mode)?;
        Ok(())
    }

    /// Read one chapter in the desktop layout. The same outcomes, progress
    /// and bookkeeping as [`Self::run_reader`]; only the window differs.
    pub(in crate::ui) fn run_desk_reader(
        &mut self,
        path: &Path,
        key: &str,
        next_available: bool,
    ) -> Result<ReaderOutcome> {
        let doc =
            CbzDocument::open(path).with_context(|| format!("couldn't open {}", path.display()))?;
        let progress_file = progress_path(&self.library_dir);
        let mut store = ProgressStore::load(&progress_file).unwrap_or_default();
        // Where this chapter stood before the session, so closing it can tell
        // whether this read is the one that carried it past the MyAnimeList
        // threshold.
        let before = store.get(key);
        store.set_last_opened(series_key_of(key), key);
        let _ = store.merge_save(&progress_file);

        let series = series_key_of(key);
        let title = if series == key {
            entry_title(key)
        } else {
            tidy_title(series)
        };
        let manga_rtl = doc
            .comic_info()
            .and_then(|c| c.manga.as_deref())
            .is_some_and(|m| m.eq_ignore_ascii_case("YesAndRightToLeft"));
        let mut r = DeskReader::new(doc, title, chapter_label(key));
        r.next_available = next_available;
        let prefs = self.desk_prefs();
        r.single = prefs.page_layout == "single";
        r.rtl = prefs.rtl_for(series, manga_rtl);
        if let Some(p) = store.get(key) {
            r.page = p.current_page.min(r.count - 1);
        }
        r.align(self.desk_reader_geom().spread);
        if let Some(desk) = self.desk.as_mut() {
            desk.menu = None;
            desk.hover = None;
        }
        self.paint_desk_reader(&mut r, RefreshMode::Full)?;

        let outcome = loop {
            let event = if r.chrome && r.hover.is_none() {
                let left = CHROME_HIDE.saturating_sub(r.chrome_at.elapsed());
                match self.input.poll_event(left.max(Duration::from_millis(1))) {
                    Ok(Some(event)) => Ok(event),
                    Ok(None) => {
                        if r.chrome_at.elapsed() >= CHROME_HIDE {
                            r.chrome = false;
                            self.paint_desk_reader(&mut r, RefreshMode::Partial)?;
                        }
                        continue;
                    }
                    Err(e) => Err(e),
                }
            } else {
                wait_without_sleeper(&mut self.input, &mut self.lights)
            };
            let g = self.desk_reader_geom();
            let event = match event {
                Err(_) => break ReaderOutcome::Quit,
                Ok(event) => event,
            };
            let turn = |r: &mut DeskReader, forward: bool| -> Option<bool> {
                // Some(moved); None: past the end.
                if forward {
                    if r.next(g.spread) {
                        Some(true)
                    } else {
                        None
                    }
                } else {
                    Some(r.prev(g.spread))
                }
            };
            // What the event asks for: a page turn (forward?), leaving, or
            // just a repaint.
            enum Act {
                Turn(bool),
                Leave(ReaderOutcome),
                Paint,
                Nothing,
            }
            let act = match event {
                UiEvent::Tap { x, y } => {
                    let hit = if r.chrome {
                        self.desk_reader_tools(&r, &g)
                            .into_iter()
                            .find(|(_, rect)| rect.contains(x, y))
                    } else {
                        None
                    };
                    let in_bars = r.chrome && (g.toolbar.contains(x, y) || g.bottom.contains(x, y));
                    match hit {
                        Some((RTool::Back, _)) => Act::Leave(ReaderOutcome::Back),
                        Some((RTool::NextChapter, _)) => Act::Leave(ReaderOutcome::NextChapter),
                        Some((RTool::Single, _)) => {
                            r.single = true;
                            self.desk_save_page_layout("single");
                            Act::Paint
                        }
                        Some((RTool::Spread, _)) => {
                            r.single = false;
                            r.align(g.spread);
                            self.desk_save_page_layout("spread");
                            Act::Paint
                        }
                        Some((RTool::Rtl, _)) | Some((RTool::Ltr, _)) => {
                            r.rtl = matches!(hit, Some((RTool::Rtl, _)));
                            self.desk_save_direction(series, r.rtl);
                            Act::Paint
                        }
                        Some((RTool::Scrub, track)) => {
                            scrub_to(&mut r, track, x, g.spread);
                            Act::Paint
                        }
                        None if in_bars => Act::Nothing,
                        None => {
                            let third = g.width / 3;
                            if x < third {
                                Act::Turn(r.rtl)
                            } else if x >= g.width - third {
                                Act::Turn(!r.rtl)
                            } else {
                                r.chrome = !r.chrome;
                                r.chrome_at = Instant::now();
                                Act::Paint
                            }
                        }
                    }
                }
                // Dragging along the scrubber scrubs.
                UiEvent::Drag { x0, y0, x1, .. } | UiEvent::Swipe { x0, y0, x1, .. }
                    if r.chrome && g.bottom.contains(x0, y0) =>
                {
                    scrub_to(&mut r, g.track(), x1, g.spread);
                    Act::Paint
                }
                UiEvent::Hover { x, y } => {
                    let shown = r.show_chrome();
                    let hot = self
                        .desk_reader_tools(&r, &g)
                        .into_iter()
                        .find(|(_, rect)| rect.contains(x, y))
                        .map(|(t, _)| t);
                    // Over a toolbar the chrome stays; elsewhere it hides
                    // again once the pointer rests.
                    let over_bars = g.toolbar.contains(x, y) || g.bottom.contains(x, y);
                    let changed = hot != r.hover;
                    r.hover = hot;
                    if over_bars {
                        // Keep it up while the pointer is over a bar.
                        r.chrome_at = Instant::now() + Duration::from_secs(3600);
                    }
                    if shown || changed {
                        Act::Paint
                    } else {
                        Act::Nothing
                    }
                }
                UiEvent::Scroll { dy, .. } => {
                    let now = Instant::now();
                    if r.wheel_quiet_until.is_some_and(|t| now < t) {
                        r.wheel_quiet_until = Some(now + WHEEL_SETTLE);
                        Act::Nothing
                    } else {
                        r.wheel = r.wheel.saturating_add(dy);
                        let step = g.px(WHEEL_STEP_PT).max(1) as i32;
                        if r.wheel.abs() >= step {
                            let forward = r.wheel > 0;
                            r.wheel = 0;
                            r.wheel_quiet_until = Some(now + WHEEL_SETTLE);
                            Act::Turn(forward)
                        } else {
                            Act::Nothing
                        }
                    }
                }
                UiEvent::Key { key, mods } => {
                    if mods.cmd {
                        match key {
                            DeskKey::Char('[') => Act::Leave(ReaderOutcome::Back),
                            DeskKey::Right if next_available => {
                                Act::Leave(ReaderOutcome::NextChapter)
                            }
                            DeskKey::Right | DeskKey::Left => Act::Nothing,
                            // Anything else is the window's: leave, and let
                            // it run once the Library is back.
                            _ => {
                                if let Some(desk) = self.desk.as_mut() {
                                    desk.pending_key = Some((key, mods));
                                }
                                Act::Leave(ReaderOutcome::Back)
                            }
                        }
                    } else {
                        match key {
                            DeskKey::Escape => Act::Leave(ReaderOutcome::Back),
                            DeskKey::Left => Act::Turn(r.rtl),
                            DeskKey::Right => Act::Turn(!r.rtl),
                            DeskKey::Up | DeskKey::PageUp => Act::Turn(false),
                            DeskKey::Space => Act::Turn(!mods.shift),
                            DeskKey::Down | DeskKey::PageDown | DeskKey::Enter => Act::Turn(true),
                            DeskKey::Home => {
                                r.page = 0;
                                Act::Paint
                            }
                            DeskKey::End => {
                                r.page = r.count - 1;
                                r.align(g.spread);
                                Act::Paint
                            }
                            _ => Act::Nothing,
                        }
                    }
                }
                UiEvent::PageForward | UiEvent::RemoteNext => Act::Turn(true),
                UiEvent::PageBack | UiEvent::RemotePrev => Act::Turn(false),
                UiEvent::Appearance { dark } => {
                    let before = self.desk_dark();
                    if let Some(desk) = self.desk.as_mut() {
                        desk.system_dark = dark;
                        desk.dark.set(None);
                    }
                    if self.desk_dark() != before {
                        self.paint_desk_reader(&mut r, RefreshMode::Full)?;
                    }
                    Act::Nothing
                }
                UiEvent::Resize { width, height } => {
                    if self.display.resize(width, height) {
                        self.rebuild_layout();
                        r.scaled.clear();
                        let spread = self.desk_reader_geom().spread;
                        r.align(spread);
                        self.paint_desk_reader(&mut r, RefreshMode::Full)?;
                    }
                    Act::Nothing
                }
                _ => Act::Nothing,
            };
            // A wheel turn's settle time runs from when the new page is on
            // screen: decoding and painting a page must not use it up, or
            // the rest of the same flick would turn another page.
            let wheel_turn = matches!(event, UiEvent::Scroll { .. }) && matches!(act, Act::Turn(_));
            match act {
                Act::Turn(forward) => match turn(&mut r, forward) {
                    Some(true) => {
                        // Reading hides the toolbars.
                        if r.hover.is_none() {
                            r.chrome = false;
                        }
                        r.save_place(&mut store, key, g.spread);
                        let _ = store.merge_save(&progress_file);
                        self.paint_desk_reader(&mut r, RefreshMode::Partial)?;
                    }
                    Some(false) => {}
                    None if forward && next_available => break ReaderOutcome::NextChapter,
                    None => {
                        // The end: say so on the toolbars.
                        r.show_chrome();
                        self.paint_desk_reader(&mut r, RefreshMode::Partial)?;
                    }
                },
                Act::Leave(outcome) => break outcome,
                Act::Paint => {
                    r.save_place(&mut store, key, g.spread);
                    self.paint_desk_reader(&mut r, RefreshMode::Partial)?;
                }
                Act::Nothing => {}
            }
            if wheel_turn {
                r.wheel_quiet_until = Some(Instant::now() + WHEEL_SETTLE);
            }
        };
        let spread = self.desk_reader_geom().spread;
        r.save_place(&mut store, key, spread);
        store.merge_save(&progress_file)?;
        crate::sync::note_chapter(&self.library_dir, key, before, false);
        self.invalidate_progress_cache();
        self.trigger_sync();
        self.rebuild_layout();
        if outcome == ReaderOutcome::Back {
            self.render_current(RefreshMode::Full)?;
            self.input.discard_queued();
        }
        Ok(outcome)
    }

    /// The desktop's own preferences (`desktop.json` beside the settings).
    pub(in crate::ui) fn desk_prefs(&self) -> DeskPrefs {
        DeskPrefs::load(self.settings_dir.as_deref())
    }

    fn desk_save_page_layout(&self, value: &str) {
        let mut prefs = self.desk_prefs();
        prefs.page_layout = value.to_string();
        prefs.save(self.settings_dir.as_deref());
    }

    fn desk_save_direction(&self, series: &str, rtl: bool) {
        let mut prefs = self.desk_prefs();
        prefs.rtl_series.insert(series.to_string(), rtl);
        prefs.save(self.settings_dir.as_deref());
    }
}

impl DeskReader {
    fn save_place(&mut self, store: &mut ProgressStore, key: &str, spread: bool) {
        let last = self.last_shown(spread);
        // The first page of the view is where a resume lands; finishing is
        // the last page being on screen.
        let page = if last + 1 >= self.count {
            last
        } else {
            self.page
        };
        store.update(key, page, self.count);
    }
}

/// Jump to the page under `x` on the scrubber.
fn scrub_to(r: &mut DeskReader, track: Rect, x: u32, spread: bool) {
    if track.w == 0 || r.count == 0 {
        return;
    }
    let mut frac = (x.saturating_sub(track.x) as f32 / track.w as f32).clamp(0.0, 1.0);
    if r.rtl {
        frac = 1.0 - frac;
    }
    r.page = ((frac * (r.count - 1) as f32).round() as usize).min(r.count - 1);
    r.align(spread);
}

/// The width of the page drawn first (leftmost) in a two-page view.
fn ordered_first_width(pages: &[(usize, Option<RgbPage>)], rtl: bool) -> Option<u32> {
    let first = if rtl { pages.last() } else { pages.first() };
    first.and_then(|(_, p)| p.as_ref().map(|p| p.width))
}
