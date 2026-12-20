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
//! pages. Any other ⌘ shortcut leaves the chapter and is then handled by
//! the window as usual (see `DeskState::pending_key`).
//!
//! The pointer is a magnifying glass over the page: a click zooms to twice
//! the fitted size around the click, a drag (or a scroll) then pans, and
//! another click (or Esc, or a page turn) zooms back out. A click on the
//! reader's background beside the page turns, left or right as the arrows
//! do.
//!
//! The toolbars stay out of the way: moving the mouse over the page never
//! brings them back. They show when the pointer goes to the top or bottom
//! edge of the window ([`EDGE_PT`]), on a click in that edge band, or on
//! Tab, and hide again a few seconds after the pointer leaves them.
//!
//! F (or ⌃⌘F, or the green window button) reads full screen, in a Space of
//! its own. There the edges no longer show the toolbars on hover (only Tab
//! or a click in the edge band does), the pointer hides after
//! [`CURSOR_HIDE`] at rest and comes back on a move without the toolbars,
//! and Esc steps out: zoom first, then the toolbars, then full screen. A
//! chapter left full screen opens the next one full screen too, until the
//! app quits.
//!
//! Progress is saved on every turn, through the same store the Kobo reader
//! uses, so a crash or a quit never loses the place.

use std::time::{Duration, Instant};

use gideon_core::CbzDocument;
use image::DynamicImage;

use super::window::DeskCursor;
use super::*;

/// The reader toolbar's height, in points.
pub(in crate::ui) const RD_TOOLBAR_PT: f32 = 48.0;
/// The scrubber bar's height.
pub(in crate::ui) const RD_BOTTOM_PT: f32 = 54.0;
/// The toolbars hide this long after they were shown, or after the
/// pointer left them.
const CHROME_HIDE: Duration = Duration::from_millis(3000);
/// The band along the top and bottom edges (points) that shows the
/// toolbars: on hover in a window, on a click anywhere.
pub(in crate::ui) const EDGE_PT: f32 = 48.0;
/// Full screen: the pointer hides after resting this long.
pub(in crate::ui) const CURSOR_HIDE: Duration = Duration::from_millis(1500);
/// A click on the page zooms it to this many times its fitted size.
const ZOOM: u32 = 2;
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
    /// The pointer is over the toolbars or an edge: they stay up.
    pub pinned: bool,
    /// Zoomed in: where the zoomed view's top-left corner is drawn.
    pub zoom: Option<(i32, i32)>,
    /// A pan in progress: the drag's start, and `zoom` when it began.
    pan_from: Option<((u32, u32), (i32, i32))>,
    /// When the pointer last moved (full screen hides it after a rest).
    moved_at: Instant,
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
            pinned: false,
            zoom: None,
            pan_from: None,
            moved_at: Instant::now(),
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

    fn hide_chrome(&mut self) {
        self.chrome = false;
        self.pinned = false;
    }

    /// The pages of the current view at their fitted size, left to right,
    /// with where each sits in the window (a page that cannot be read
    /// keeps its slot, with no pixels).
    pub(in crate::ui) fn place(&mut self, g: &ReaderGeom) -> Placed {
        let view = self.view_at(self.page, g.spread);
        let margin = g.px(6.0);
        let area_h = g.height.saturating_sub(margin * 2);
        let n = view.len() as u32;
        let slot_w = g.width.saturating_sub(margin * 2) / n.max(1);
        let mut pages: Vec<(usize, Option<RgbPage>)> = view
            .iter()
            .map(|&i| (i, self.fitted(i, slot_w, area_h)))
            .collect();
        if self.rtl {
            pages.reverse();
        }
        // Centre the whole spread so the two pages meet at the gutter.
        let total_w: u32 = pages
            .iter()
            .map(|(_, p)| p.as_ref().map_or(slot_w, |p| p.width))
            .sum();
        let mut x = g.width.saturating_sub(total_w) / 2;
        let mut out = Vec::with_capacity(pages.len());
        for (i, page) in pages {
            let (w, h) = page
                .as_ref()
                .map_or((slot_w, area_h), |p| (p.width, p.height));
            out.push((i, Rect::new(x, g.height.saturating_sub(h) / 2, w, h), page));
            x += w;
        }
        Placed {
            pages: out,
            slot: (slot_w, area_h),
        }
    }

    /// Zoom in around (x, y), keeping that point of the page under it.
    fn zoom_at(&mut self, g: &ReaderGeom, bbox: Rect, x: u32, y: u32) {
        let k = ZOOM as i64;
        let zx = x as i64 - k * (x as i64 - bbox.x as i64);
        let zy = y as i64 - k * (y as i64 - bbox.y as i64);
        self.zoom = Some(clamp_zoom((zx as i32, zy as i32), bbox, g));
    }

    /// Pan the zoomed view to `to`, kept over the page.
    fn pan_to(&mut self, g: &ReaderGeom, bbox: Rect, to: (i32, i32)) {
        if self.zoom.is_some() {
            self.zoom = Some(clamp_zoom(to, bbox, g));
        }
    }
}

/// A view's pages placed in the window: (page, where, pixels), left to
/// right, and the slot each was fitted into.
pub(in crate::ui) struct Placed {
    pub pages: Vec<(usize, Rect, Option<RgbPage>)>,
    pub slot: (u32, u32),
}

impl Placed {
    /// Everything the pages cover.
    pub fn bbox(&self) -> Rect {
        let Some(first) = self.pages.first() else {
            return Rect::new(0, 0, 0, 0);
        };
        let x0 = first.1.x;
        let y0 = self.pages.iter().map(|p| p.1.y).min().unwrap_or(0);
        let x1 = self.pages.iter().map(|p| p.1.right()).max().unwrap_or(x0);
        let y1 = self.pages.iter().map(|p| p.1.bottom()).max().unwrap_or(y0);
        Rect::new(x0, y0, x1 - x0, y1 - y0)
    }
}

/// Keep a zoomed view over the page: centred on an axis where the zoomed
/// page fits the window, else with no background showing past its edges.
fn clamp_zoom((zx, zy): (i32, i32), bbox: Rect, g: &ReaderGeom) -> (i32, i32) {
    fn axis(z: i32, len: u32, view: u32) -> i32 {
        if len <= view {
            ((view - len) / 2) as i32
        } else {
            z.clamp(view as i32 - len as i32, 0)
        }
    }
    (
        axis(zx, bbox.w * ZOOM, g.width),
        axis(zy, bbox.h * ZOOM, g.height),
    )
}

/// Copy `src` into `dst` with its top-left at (x, y), which may be off the
/// frame on any side.
fn copy_clipped(dst: &mut RgbPage, src: &RgbPage, x: i64, y: i64) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + src.width as i64).min(dst.width as i64);
    let y1 = (y + src.height as i64).min(dst.height as i64);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let w = (x1 - x0) as usize * 3;
    for dy in y0..y1 {
        let s = (((dy - y) * src.width as i64 + (x0 - x)) * 3) as usize;
        let d = ((dy * dst.width as i64 + x0) * 3) as usize;
        dst.pixels[d..d + w].copy_from_slice(&src.pixels[s..s + w]);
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

    /// In the band along the top or bottom edge that brings the toolbars.
    pub fn in_edge(&self, y: u32) -> bool {
        let edge = self.px(EDGE_PT);
        y < edge || y >= self.height.saturating_sub(edge)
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
        // Dark: the pages are drawn pre-flipped, so the frame's dark mapping
        // gives them back their own colours (see `appearance`).
        let dark = self.desk_dark();
        let placed = r.place(&g);
        let gutter = (placed.pages.len() == 2).then(|| placed.pages[0].1.right());
        match r.zoom {
            None => {
                for (i, rect, page) in &placed.pages {
                    match page {
                        Some(p) => {
                            let mut p = p.clone();
                            super::appearance::protect_rgb(&mut p.pixels, dark);
                            copy_into_rgb(&mut frame, &p, rect.x, rect.y);
                        }
                        None => {
                            fill_rect_rgb(&mut frame, rect.x, rect.y, rect.w, rect.h, WHITE);
                            centered_text(
                                &mut frame,
                                *rect,
                                g.pxf(14.0),
                                &format!("Page {} could not be read", i + 1),
                                false,
                                MUTED,
                            );
                        }
                    }
                }
                if let Some(gx) = gutter {
                    // The gutter: a hairline where the pages meet.
                    fill_rect_rgb(&mut frame, gx, 0, 1, g.height, [0xD8, 0xD6, 0xD2]);
                }
            }
            Some(zoom) => {
                // Each page scaled afresh from its source at the zoomed
                // size (sharper than enlarging the fitted one), placed
                // where the zoomed view puts it.
                let bbox = placed.bbox();
                let (zx, zy) = clamp_zoom(zoom, bbox, &g);
                let (sw, sh) = placed.slot;
                let k = ZOOM as i64;
                for (i, rect, page) in &placed.pages {
                    if page.is_none() {
                        continue;
                    }
                    if let Some(mut p) = r.fitted(*i, sw * ZOOM, sh * ZOOM) {
                        super::appearance::protect_rgb(&mut p.pixels, dark);
                        let x = zx as i64 + k * (rect.x as i64 - bbox.x as i64);
                        let y = zy as i64 + k * (rect.y as i64 - bbox.y as i64);
                        copy_clipped(&mut frame, &p, x, y);
                    }
                }
                if let Some(gx) = gutter {
                    let x = zx as i64 + k * (gx as i64 - bbox.x as i64);
                    if (0..g.width as i64).contains(&x) {
                        fill_rect_rgb(&mut frame, x as u32, 0, 1, g.height, [0xD8, 0xD6, 0xD2]);
                    }
                }
            }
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
        // Full screen: carry on as the last chapter was read, and start
        // with the toolbars out of the way.
        let mut fullscreen = self.desk_fullscreen();
        if !fullscreen {
            let again = self.desk.as_ref().is_some_and(|d| d.reader_fullscreen);
            if let Some(desk) = self.desk.as_mut() {
                desk.reader_owns_fullscreen = again;
            }
            if again {
                self.desk_request_fullscreen(true);
                fullscreen = self.desk_fullscreen();
            }
        }
        if fullscreen {
            r.hide_chrome();
        }
        let pointer = self.desk.as_ref().and_then(|d| d.pointer);
        if let Some((x, y)) = pointer {
            let g = self.desk_reader_geom();
            let cursor = self.desk_reader_cursor(&mut r, &g, x, y);
            self.desk_set_cursor(cursor);
        }
        self.paint_desk_reader(&mut r, RefreshMode::Full)?;

        let outcome = loop {
            // Full screen came or went (F, ⌃⌘F, the green button, Esc).
            let now_full = self.desk_fullscreen();
            if now_full != fullscreen {
                fullscreen = now_full;
                if fullscreen {
                    if let Some(desk) = self.desk.as_mut() {
                        desk.reader_owns_fullscreen = true;
                    }
                    if r.chrome {
                        r.hide_chrome();
                        self.paint_desk_reader(&mut r, RefreshMode::Partial)?;
                    }
                    r.moved_at = Instant::now();
                } else {
                    self.desk_set_cursor_visible(true);
                }
            }
            // What comes due without input: the toolbars hiding, and full
            // screen's pointer hiding.
            let chrome_due = (r.chrome && !r.pinned).then(|| r.chrome_at + CHROME_HIDE);
            let cursor_due =
                (fullscreen && !self.desk_cursor_hidden() && !r.pinned && r.pan_from.is_none())
                    .then(|| r.moved_at + CURSOR_HIDE);
            let due = chrome_due.into_iter().chain(cursor_due).min();
            let event = match due {
                Some(due) => {
                    let left = due.saturating_duration_since(Instant::now());
                    match self.input.poll_event(left.max(Duration::from_millis(1))) {
                        Ok(Some(event)) => Ok(event),
                        Ok(None) => {
                            let now = Instant::now();
                            if chrome_due.is_some_and(|d| now >= d) {
                                r.hide_chrome();
                                self.paint_desk_reader(&mut r, RefreshMode::Partial)?;
                            }
                            if cursor_due.is_some_and(|d| now >= d) {
                                self.desk_set_cursor_visible(false);
                            }
                            continue;
                        }
                        Err(e) => Err(e),
                    }
                }
                None => wait_without_sleeper(&mut self.input, &mut self.lights),
            };
            let g = self.desk_reader_geom();
            let event = match event {
                Err(_) => break ReaderOutcome::Quit,
                Ok(event) => event,
            };
            // The mouse moved or clicked: the pointer shows again (never
            // the toolbars).
            if matches!(
                event,
                UiEvent::Hover { .. }
                    | UiEvent::Tap { .. }
                    | UiEvent::Drag { .. }
                    | UiEvent::Swipe { .. }
                    | UiEvent::Scroll { .. }
            ) {
                r.moved_at = Instant::now();
                self.desk_set_cursor_visible(true);
            }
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
            // Where the pointer is now, to give it its shape afterwards.
            let mut point = None;
            let act = match event {
                UiEvent::Tap { x, y } => {
                    point = Some((x, y));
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
                            r.zoom = None;
                            self.desk_save_page_layout("single");
                            Act::Paint
                        }
                        Some((RTool::Spread, _)) => {
                            r.single = false;
                            r.zoom = None;
                            r.align(g.spread);
                            self.desk_save_page_layout("spread");
                            Act::Paint
                        }
                        Some((RTool::Rtl, _)) | Some((RTool::Ltr, _)) => {
                            r.rtl = matches!(hit, Some((RTool::Rtl, _)));
                            r.zoom = None;
                            self.desk_save_direction(series, r.rtl);
                            Act::Paint
                        }
                        Some((RTool::Scrub, track)) => {
                            r.zoom = None;
                            scrub_to(&mut r, track, x, g.spread);
                            Act::Paint
                        }
                        None if in_bars => Act::Nothing,
                        // The edge band: the toolbars.
                        None if !r.chrome && g.in_edge(y) => {
                            r.show_chrome();
                            Act::Paint
                        }
                        None if r.zoom.is_some() => {
                            r.zoom = None;
                            Act::Paint
                        }
                        None => {
                            let bbox = r.place(&g).bbox();
                            if bbox.contains(x, y) {
                                r.zoom_at(&g, bbox, x, y);
                                Act::Paint
                            } else if x < bbox.x {
                                Act::Turn(r.rtl)
                            } else if x >= bbox.right() {
                                Act::Turn(!r.rtl)
                            } else {
                                Act::Nothing
                            }
                        }
                    }
                }
                // Dragging along the scrubber scrubs.
                UiEvent::Drag { x0, y0, x1, .. } | UiEvent::Swipe { x0, y0, x1, .. }
                    if r.chrome && g.bottom.contains(x0, y0) =>
                {
                    r.zoom = None;
                    scrub_to(&mut r, g.track(), x1, g.spread);
                    Act::Paint
                }
                // Dragging a zoomed page pans it.
                UiEvent::Drag { x0, y0, x1, y1 } | UiEvent::Swipe { x0, y0, x1, y1 }
                    if r.zoom.is_some() =>
                {
                    let from = match r.pan_from {
                        Some((start, from)) if start == (x0, y0) => from,
                        _ => r.zoom.unwrap_or_default(),
                    };
                    r.pan_from = matches!(event, UiEvent::Drag { .. }).then_some(((x0, y0), from));
                    let to = (
                        from.0 + (x1 as i32 - x0 as i32),
                        from.1 + (y1 as i32 - y0 as i32),
                    );
                    let bbox = r.place(&g).bbox();
                    r.pan_to(&g, bbox, to);
                    point = Some((x1, y1));
                    Act::Paint
                }
                UiEvent::Hover { x, y } => {
                    point = Some((x, y));
                    if let Some(desk) = self.desk.as_mut() {
                        desk.pointer = Some((x, y));
                    }
                    // Only the edges bring the toolbars, and only in a
                    // window; over the toolbars they stay up.
                    let over_bars =
                        r.chrome && (g.toolbar.contains(x, y) || g.bottom.contains(x, y));
                    let at_edge = !fullscreen && g.in_edge(y);
                    let mut paint = false;
                    if over_bars || at_edge {
                        paint = r.show_chrome();
                        r.pinned = true;
                    } else if r.pinned {
                        // Left them: they hide a while from now.
                        r.pinned = false;
                        r.chrome_at = Instant::now();
                    }
                    let hot = if r.chrome {
                        self.desk_reader_tools(&r, &g)
                            .into_iter()
                            .find(|(_, rect)| rect.contains(x, y))
                            .map(|(t, _)| t)
                    } else {
                        None
                    };
                    if hot != r.hover {
                        r.hover = hot;
                        paint = true;
                    }
                    if paint {
                        Act::Paint
                    } else {
                        Act::Nothing
                    }
                }
                UiEvent::Scroll { x, y, dy } if r.zoom.is_some() => {
                    // Zoomed: the wheel pans down and up the page.
                    point = Some((x, y));
                    let (zx, zy) = r.zoom.unwrap_or_default();
                    let bbox = r.place(&g).bbox();
                    r.pan_to(&g, bbox, (zx, zy - dy));
                    Act::Paint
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
                            // Esc steps out one layer at a time: the zoom,
                            // then (full screen) the toolbars, then full
                            // screen; in a window it leaves the chapter.
                            DeskKey::Escape if r.zoom.is_some() => {
                                r.zoom = None;
                                Act::Paint
                            }
                            DeskKey::Escape if fullscreen && r.chrome => {
                                r.hide_chrome();
                                Act::Paint
                            }
                            DeskKey::Escape if fullscreen => {
                                self.desk_request_fullscreen(false);
                                r.show_chrome();
                                Act::Paint
                            }
                            DeskKey::Escape => Act::Leave(ReaderOutcome::Back),
                            DeskKey::Tab => {
                                if r.chrome {
                                    r.hide_chrome();
                                } else {
                                    r.show_chrome();
                                }
                                Act::Paint
                            }
                            DeskKey::Char('f') | DeskKey::Char('F') if !mods.ctrl && !mods.alt => {
                                self.desk_request_fullscreen(!fullscreen);
                                Act::Nothing
                            }
                            DeskKey::Left => Act::Turn(r.rtl),
                            DeskKey::Right => Act::Turn(!r.rtl),
                            DeskKey::Up | DeskKey::PageUp => Act::Turn(false),
                            DeskKey::Space => Act::Turn(!mods.shift),
                            DeskKey::Down | DeskKey::PageDown | DeskKey::Enter => Act::Turn(true),
                            DeskKey::Home => {
                                r.page = 0;
                                r.zoom = None;
                                Act::Paint
                            }
                            DeskKey::End => {
                                r.page = r.count - 1;
                                r.zoom = None;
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
                        r.zoom = None;
                        r.pan_from = None;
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
                        // Reading hides the toolbars, and shows the new
                        // page whole.
                        if !r.pinned {
                            r.chrome = false;
                        }
                        r.zoom = None;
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
            if let Some((x, y)) = point {
                let cursor = self.desk_reader_cursor(&mut r, &g, x, y);
                self.desk_set_cursor(cursor);
            }
        };
        let spread = self.desk_reader_geom().spread;
        r.save_place(&mut store, key, spread);
        store.merge_save(&progress_file)?;
        self.invalidate_progress_cache();
        self.trigger_sync();
        // Full screen is remembered for the next chapter; going back to the
        // Library leaves the full screen the reader made.
        let full_now = self.desk_fullscreen();
        let owned = self.desk.as_ref().is_some_and(|d| d.reader_owns_fullscreen);
        if let Some(desk) = self.desk.as_mut() {
            desk.reader_fullscreen = full_now;
        }
        if outcome != ReaderOutcome::NextChapter {
            if full_now && owned {
                self.desk_request_fullscreen(false);
            }
            if let Some(desk) = self.desk.as_mut() {
                desk.reader_owns_fullscreen = false;
            }
            self.desk_set_cursor_visible(true);
            self.desk_set_cursor(DeskCursor::Arrow);
        }
        self.rebuild_layout();
        if outcome == ReaderOutcome::Back {
            self.render_current(RefreshMode::Full)?;
            self.input.discard_queued();
        }
        Ok(outcome)
    }

    /// The pointer over (x, y) in the reader: a hand over a toolbar control
    /// (and over the edge band that brings the toolbars, where a click
    /// does), the arrow elsewhere on the toolbars and the background, and a
    /// magnifying glass over the page (or anywhere, once zoomed).
    pub(in crate::ui) fn desk_reader_cursor(
        &self,
        r: &mut DeskReader,
        g: &ReaderGeom,
        x: u32,
        y: u32,
    ) -> DeskCursor {
        if r.chrome {
            if self
                .desk_reader_tools(r, g)
                .iter()
                .any(|(_, rect)| rect.contains(x, y))
            {
                return DeskCursor::Pointer;
            }
            if g.toolbar.contains(x, y) || g.bottom.contains(x, y) {
                return DeskCursor::Arrow;
            }
        } else if g.in_edge(y) {
            // The edge band, where a click brings the toolbars (in a window
            // the hover there has usually shown them already).
            return DeskCursor::Pointer;
        }
        if r.zoom.is_some() {
            return DeskCursor::ZoomOut;
        }
        if r.place(g).bbox().contains(x, y) {
            DeskCursor::ZoomIn
        } else {
            DeskCursor::Arrow
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_zoomed_view_stays_over_the_page() {
        let g = ReaderGeom::new(880, 600, 1.0);
        let page = Rect::new(146, 6, 588, 588);
        // Twice the page (1176) is wider and taller than the window: it
        // pans between its edges and no further.
        assert_eq!(clamp_zoom((50, 50), page, &g), (0, 0));
        assert_eq!(clamp_zoom((-100, -200), page, &g), (-100, -200));
        assert_eq!(clamp_zoom((-900, -900), page, &g), (-296, -576));
        // A page that zoomed still fits is centred.
        let small = Rect::new(390, 250, 100, 100);
        assert_eq!(clamp_zoom((-500, 7), small, &g), (340, 200));
    }

    #[test]
    fn copies_clip_on_every_side() {
        let mut dst = RgbPage::new_white(4, 4);
        let src = RgbPage {
            width: 3,
            height: 3,
            pixels: vec![0; 27],
        };
        copy_clipped(&mut dst, &src, -2, 3);
        assert_eq!(dst.pixel(0, 3), [0, 0, 0]);
        assert_eq!(dst.pixel(1, 3), [255, 255, 255]);
        assert_eq!(dst.pixel(0, 2), [255, 255, 255]);
        copy_clipped(&mut dst, &src, 10, 10);
        copy_clipped(&mut dst, &src, -5, 0);
    }
}
