//! The desktop layout's Today: the Kobo screen's parts (stat tiles, the
//! heatmap, Continue, Waiting for you) arranged for a window, as the
//! approved design draws it. Stats and a year of reading activity on the
//! left; what to read next on the right, with a real Resume button. Below
//! 900 points the two columns stack.
//!
//! Nothing here is new data: the figures come from `reading_stats`, the
//! card from `continue_target`, the list from `waiting_rows_all`, and the
//! rows are the Library's own (`draw_desk_row`).

use super::*;

/// Around the content.
const PAD_PT: f32 = 24.0;
/// The right-hand column (Continue, Waiting for you).
const RIGHT_PT: f32 = 360.0;
/// Below this content width the columns stack.
const TWO_COLUMN_MIN_PT: f32 = 900.0;
/// A heatmap cell, at most and at least (points), and the gap between.
const CELL_MAX_PT: f32 = 13.0;
const CELL_MIN_PT: f32 = 8.0;
const CELL_GAP_PT: f32 = 3.0;
/// A year.
const MAX_WEEKS: u32 = 52;
const STATS_PT: f32 = 84.0;
const HEAD_PT: f32 = 28.0;
const CARD_PT: f32 = 124.0;

/// What a click on Today can land on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum TodayHit {
    /// The Continue card's Resume button (also ⌘↵ and Enter).
    Resume,
    /// The Continue card's Chapters button (manga).
    Chapters,
    /// A Waiting-for-you row.
    Row(usize),
    /// A Recently finished item.
    Finished(usize),
    /// A Recently added item.
    Added(usize),
}

/// What to show under the heatmap: Recently finished, Recently added.
pub(in crate::ui) struct Shelves {
    pub finished: Vec<Entry>,
    pub added: Vec<Entry>,
}

/// Where Today's parts sit, in content coordinates.
pub(in crate::ui) struct TodayLayout {
    pub stats: Rect,
    pub heat_head: Rect,
    pub heat: heatmap::HeatmapLayout,
    card_label_y: u32,
    pub card: Rect,
    pub hits: Vec<(TodayHit, Rect)>,
    wait_head: Rect,
    /// The Recently finished and Recently added headers (two columns only).
    shelf_heads: Option<(Rect, Rect)>,
    /// Each shelf's item cells, two to a line.
    shelf_cell_w: u32,
    /// How many Waiting rows fit.
    rows: usize,
    row_w: u32,
}

impl<D: Display, I: InputSource, G: SourceGateway> UiApp<D, I, G> {
    /// The desktop Today is on screen.
    pub(in crate::ui) fn desk_today_active(&self) -> bool {
        self.desk.is_some() && self.stack.len() == 1 && matches!(self.stack[0], Screen::Stats)
    }

    pub(in crate::ui) fn desk_today_layout(&self, g: &Geom) -> TodayLayout {
        let (w, h) = (g.content.w, g.content.h);
        let pad = g.px(PAD_PT);
        let gap = g.px(PAD_PT);
        let two = w as f32 / g.scale >= TWO_COLUMN_MIN_PT;
        let right_w = if two {
            g.px(RIGHT_PT)
        } else {
            w.saturating_sub(pad * 2)
        };
        let left_w = if two {
            w.saturating_sub(pad * 2 + gap + right_w)
        } else {
            w.saturating_sub(pad * 2)
        };
        let stats = Rect::new(pad, pad, left_w, g.px(STATS_PT));
        let heat_head = Rect::new(pad, stats.bottom() + g.px(16.0), left_w, g.px(HEAD_PT));
        // A year of weeks when it fits at a readable cell size; fewer weeks
        // rather than cells too small to see. Never stretched past 13 pt.
        let cgap = g.px(CELL_GAP_PT);
        let fit = |weeks: u32| left_w.saturating_sub(cgap * (weeks - 1)) / weeks;
        let (weeks, cell) = if fit(MAX_WEEKS) >= g.px(CELL_MIN_PT) {
            (MAX_WEEKS, fit(MAX_WEEKS).min(g.px(CELL_MAX_PT)))
        } else {
            let cell = g.px(CELL_MIN_PT).max(1);
            (((left_w + cgap) / (cell + cgap)).clamp(1, MAX_WEEKS), cell)
        };
        let heat = heatmap::HeatmapLayout {
            x: pad,
            y: heat_head.bottom() + g.px(26.0),
            weeks,
            cell: cell.max(1),
            gap: cgap,
        };
        let left_bottom = heat.y + heat.height() + g.px(34.0);
        let row_h = g.px(LIST_ROW_PT);
        // Recently finished and Recently added, under the heatmap, each a
        // header over lines of two rows: as many lines as the window has
        // room for, shared between the two.
        let mut shelf_heads = None;
        let shelf_cell_w = left_w / 2;
        let mut shelf_hits = Vec::new();
        if two {
            let head = g.px(HEAD_PT);
            let gap_y = g.px(18.0);
            let room = h.saturating_sub(left_bottom + g.px(8.0) + (head + g.px(4.0)) * 2 + gap_y);
            let lines = (room / row_h.max(1)) as usize;
            // Each shelf takes the lines its items need (one at least), the
            // finished first, at most two lines each when both want more.
            let shelves = self.desk_today_shelves();
            let need = |n: usize| n.div_ceil(2).max(1);
            let first = need(shelves.finished.len())
                .min(2)
                .min(lines.saturating_sub(1));
            let second = need(shelves.added.len())
                .min(lines.saturating_sub(first))
                .min(3);
            if first > 0 && second > 0 {
                let fh = Rect::new(pad, left_bottom, left_w, head);
                let mut y = fh.bottom() + g.px(4.0);
                for i in 0..first * 2 {
                    let (c, l) = ((i % 2) as u32, (i / 2) as u32);
                    shelf_hits.push((
                        TodayHit::Finished(i),
                        Rect::new(pad + c * shelf_cell_w, y + l * row_h, shelf_cell_w, row_h),
                    ));
                }
                y += first as u32 * row_h + gap_y;
                let ah = Rect::new(pad, y, left_w, head);
                y = ah.bottom() + g.px(4.0);
                for i in 0..second * 2 {
                    let (c, l) = ((i % 2) as u32, (i / 2) as u32);
                    shelf_hits.push((
                        TodayHit::Added(i),
                        Rect::new(pad + c * shelf_cell_w, y + l * row_h, shelf_cell_w, row_h),
                    ));
                }
                shelf_heads = Some((fh, ah));
            }
        }

        let (rx, ry) = if two {
            (pad + left_w + gap, pad)
        } else {
            (pad, left_bottom)
        };
        let card_label_y = ry;
        let card = Rect::new(rx, ry + g.px(20.0), right_w, g.px(CARD_PT));
        let mut hits = Vec::new();
        let bh = g.px(26.0);
        let by = card.bottom().saturating_sub(bh + g.px(14.0));
        let bx = card.x + g.px(92.0);
        let bpx = g.pxf(12.5);
        let resume_w = measure_text(bpx, "Resume \u{21B5}", true) + g.px(22.0);
        hits.push((TodayHit::Resume, Rect::new(bx, by, resume_w, bh)));
        let chapters_w = measure_text(bpx, "Chapters", true) + g.px(22.0);
        hits.push((
            TodayHit::Chapters,
            Rect::new(bx + resume_w + g.px(8.0), by, chapters_w, bh),
        ));
        let wait_head = Rect::new(rx, card.bottom() + g.px(22.0), right_w, g.px(HEAD_PT));
        let top = wait_head.bottom() + g.px(4.0);
        let rows = (h.saturating_sub(top + g.px(8.0)) / row_h.max(1)) as usize;
        for i in 0..rows {
            hits.push((
                TodayHit::Row(i),
                Rect::new(rx, top + i as u32 * row_h, right_w, row_h),
            ));
        }
        hits.extend(shelf_hits);
        TodayLayout {
            stats,
            heat_head,
            heat,
            card_label_y,
            card,
            hits,
            wait_head,
            shelf_heads,
            shelf_cell_w,
            rows,
            row_w: right_w,
        }
    }

    pub(in crate::ui) fn compose_desk_today(&self) -> RgbPage {
        let g = self.desk_geom().expect("desktop layout");
        let mut canvas = RgbPage::new_white(g.content.w.max(1), g.content.h.max(1));
        let t = self.desk_theme();
        let settings = self.load_settings();
        let palette = heatmap::Palette::from_setting(&settings.color_profile);
        let lay = self.desk_today_layout(&g);
        let stats = self.reading_stats();
        let hover = self.desk.as_ref().and_then(|d| d.hover);

        // The four totals.
        let books = gideon_core::books::scan(&self.books_dir).unwrap_or_default();
        let places = gideon_core::BookPlaces::load(&self.books_dir);
        let finished = books
            .iter()
            .filter(|b| {
                places
                    .get(&b.relative_path)
                    .is_some_and(|p| p.is_finished())
            })
            .count();
        let s = &lay.stats;
        widgets::draw_stat_tiles(
            &mut canvas,
            s.x,
            s.y,
            s.w,
            s.h,
            &[
                widgets::StatTile {
                    value: &stats.current_streak.to_string(),
                    label: "day streak",
                    sub: &format!("best {}", stats.longest_streak),
                },
                widgets::StatTile {
                    value: &stats.chapters_finished.to_string(),
                    label: "chapters",
                    sub: &format!("{} series", stats.series_count),
                },
                widgets::StatTile {
                    value: &group_thousands(stats.pages_read),
                    label: "pages read",
                    sub: &format!("{} days", stats.active_days),
                },
                widgets::StatTile {
                    value: &books.len().to_string(),
                    label: "books",
                    sub: &format!("{finished} finished"),
                },
            ],
            g.pxf(18.0),
            &t,
        );

        // Reading activity: the heatmap at its own size, months above,
        // the key below.
        let weeks = lay.heat.weeks;
        let heading = if weeks >= MAX_WEEKS {
            "Reading activity \u{00B7} last 12 months".to_string()
        } else {
            format!("Reading activity \u{00B7} last {weeks} weeks")
        };
        let hh = lay.heat_head;
        widgets::draw_section_header(
            &mut canvas,
            hh.x,
            hh.y,
            hh.w,
            hh.h,
            &heading,
            g.pxf(14.0),
            &t,
        );
        let start = stats.heatmap_start(weeks as usize);
        let step = lay.heat.cell + lay.heat.gap;
        let mut last_month = 0;
        for week in 0..weeks {
            let day = start + i64::from(week) * 7;
            let (_, month, _) = gideon_core::stats::civil_from_days(day);
            if month != last_month && week + 2 < weeks {
                if last_month != 0 {
                    text(
                        &mut canvas,
                        lay.heat.x + week * step,
                        lay.heat.y.saturating_sub(g.px(16.0)),
                        g.pxf(10.5),
                        &month_name(month)[..3],
                        step * 4,
                        false,
                        MUTED,
                    );
                }
                last_month = month;
            }
        }
        heatmap::draw_heatmap(
            &mut canvas,
            &lay.heat,
            &stats.heatmap(weeks as usize),
            &palette,
        );
        let ky = lay.heat.y + lay.heat.height() + g.px(8.0);
        let right = lay.heat.x + lay.heat.width();
        let kc = g.px(10.0);
        let kgap = g.px(3.0);
        let kpx = g.pxf(10.5);
        let more_w = measure_text(kpx, "More", false);
        let strip = 5 * kc + 4 * kgap;
        let strip_x = right.saturating_sub(more_w + g.px(6.0) + strip);
        text(
            &mut canvas,
            right - more_w,
            ky,
            kpx,
            "More",
            more_w,
            false,
            MUTED,
        );
        let less_w = measure_text(kpx, "Less", false);
        text(
            &mut canvas,
            strip_x.saturating_sub(less_w + g.px(6.0)),
            ky,
            kpx,
            "Less",
            less_w,
            false,
            MUTED,
        );
        for (i, c) in palette.steps.iter().enumerate() {
            fill_rect_rgb(
                &mut canvas,
                strip_x + i as u32 * (kc + kgap),
                ky,
                kc,
                kc,
                *c,
            );
        }

        // Continue.
        let card = lay.card;
        text(
            &mut canvas,
            card.x,
            lay.card_label_y,
            g.pxf(11.0),
            "CONTINUE",
            card.w,
            true,
            GROUP,
        );
        let target = self.continue_target();
        let entry = match &target {
            Some(ContinueTarget::Manga(c)) => Some(Entry::Series(c.clone())),
            Some(ContinueTarget::Book(b, _)) => self
                .book_cards(std::slice::from_ref(b))
                .into_iter()
                .next()
                .map(Entry::Book),
            None => None,
        };
        stroke_rect_color(&mut canvas, card, 1, RULE);
        match (self.continue_card(), entry) {
            (Some((title, chapter, pct)), Some(entry)) => {
                let cover = Rect::new(
                    card.x + g.px(14.0),
                    card.y + g.px(14.0),
                    g.px(66.0),
                    g.px(96.0),
                );
                self.draw_desk_cover(&mut canvas, &entry, cover, 8);
                let tx = card.x + g.px(92.0);
                let tw = card.right().saturating_sub(tx + g.px(14.0));
                text(
                    &mut canvas,
                    tx,
                    card.y + g.px(14.0),
                    g.pxf(16.0),
                    &title,
                    tw,
                    true,
                    BLACK,
                );
                let chapter = chapter.replace(" \u{2014} ", " \u{00B7} ");
                text(
                    &mut canvas,
                    tx,
                    card.y + g.px(38.0),
                    g.pxf(12.5),
                    &chapter,
                    tw,
                    false,
                    BLACK,
                );
                let bar_y = card.y + g.px(60.0);
                let bh = g.px(4.0).max(2);
                fill_rect_rgb(&mut canvas, tx, bar_y, tw, bh, ROW_RULE);
                fill_rect_rgb(
                    &mut canvas,
                    tx,
                    bar_y,
                    (tw as f32 * pct.clamp(0.0, 1.0)) as u32,
                    bh,
                    t.bar,
                );
                for (hit, r) in &lay.hits {
                    let hot = hover == Some(Hot::Today(*hit));
                    match hit {
                        TodayHit::Resume => {
                            let fill = if hot { darken(t.accent) } else { t.accent };
                            fill_rect_rgb(&mut canvas, r.x, r.y, r.w, r.h, fill);
                            centered_text(
                                &mut canvas,
                                *r,
                                g.pxf(12.5),
                                "Resume \u{21B5}",
                                true,
                                WHITE,
                            );
                        }
                        TodayHit::Chapters if matches!(target, Some(ContinueTarget::Manga(_))) => {
                            let fill = if hot { t.accent_wash() } else { WHITE };
                            fill_rect_rgb(&mut canvas, r.x, r.y, r.w, r.h, fill);
                            stroke_rect(&mut canvas, *r, &g, BLACK);
                            centered_text(&mut canvas, *r, g.pxf(12.5), "Chapters", true, BLACK);
                        }
                        _ => {}
                    }
                }
            }
            _ => {
                let px = g.pxf(13.0);
                text(
                    &mut canvas,
                    card.x + g.px(16.0),
                    card.y + g.px(18.0),
                    px,
                    "Nothing in progress yet.",
                    card.w.saturating_sub(g.px(32.0)),
                    true,
                    BLACK,
                );
                text(
                    &mut canvas,
                    card.x + g.px(16.0),
                    card.y + g.px(18.0) + (px * 1.6) as u32,
                    g.pxf(12.0),
                    "Open something from Manga or Books (\u{2318}2, \u{2318}3).",
                    card.w.saturating_sub(g.px(32.0)),
                    false,
                    MUTED,
                );
            }
        }

        // Waiting for you: the Library's rows.
        let rows = self.waiting_rows_all();
        let wh = lay.wait_head;
        if lay.rows > 0 {
            widgets::draw_section_header(
                &mut canvas,
                wh.x,
                wh.y,
                wh.w,
                wh.h,
                "Waiting for you",
                g.pxf(14.0),
                &t,
            );
        }
        if rows.is_empty() && lay.rows > 0 {
            text(
                &mut canvas,
                wh.x + g.px(4.0),
                wh.bottom() + g.px(14.0),
                g.pxf(12.5),
                "All caught up.",
                wh.w,
                false,
                MUTED,
            );
        }
        let index = gideon_core::SeriesIndex::load(&self.library_dir);
        self.with_progress(|app, store| {
            for (i, row) in rows.iter().take(lay.rows).enumerate() {
                let Some((_, r)) = lay.hits.iter().find(|(h, _)| *h == TodayHit::Row(i)) else {
                    continue;
                };
                let entry = match row {
                    WaitingRow::Manga(card, _) => Entry::Series(card.clone()),
                    WaitingRow::Book(book) => match app
                        .book_cards(std::slice::from_ref(book))
                        .into_iter()
                        .next()
                    {
                        Some(card) => Entry::Book(card),
                        None => continue,
                    },
                };
                let mut page = RgbPage::new_white(lay.row_w.max(1), r.h.max(1));
                let hot = hover == Some(Hot::Today(TodayHit::Row(i)));
                app.draw_desk_row(
                    &mut page, &entry, store, &index, &places, false, hot, &g, &t, 16,
                );
                copy_into_rgb(&mut canvas, &page, r.x, r.y);
            }
        });

        // Recently finished, Recently added.
        if let Some((fh, ah)) = lay.shelf_heads {
            let shelves = self.desk_today_shelves();
            for (head, label, note, items, hit) in [
                (
                    fh,
                    "Recently finished",
                    "",
                    &shelves.finished,
                    TodayHit::Finished as fn(usize) -> TodayHit,
                ),
                (
                    ah,
                    "Recently added",
                    "drop .cbz / .epub anywhere to add",
                    &shelves.added,
                    TodayHit::Added,
                ),
            ] {
                widgets::draw_section_header(
                    &mut canvas,
                    head.x,
                    head.y,
                    head.w,
                    head.h,
                    label,
                    g.pxf(14.0),
                    &t,
                );
                if !note.is_empty() {
                    let px = g.pxf(11.5);
                    let nw = measure_text(px, note, false);
                    text(
                        &mut canvas,
                        head.right().saturating_sub(nw + g.px(10.0)),
                        head.y + head.h.saturating_sub(px as u32) / 2,
                        px,
                        note,
                        nw + 1,
                        false,
                        BLACK,
                    );
                }
                if items.is_empty() {
                    let empty = if label == "Recently finished" {
                        "Nothing finished yet."
                    } else {
                        "Nothing added yet."
                    };
                    text(
                        &mut canvas,
                        head.x + g.px(4.0),
                        head.bottom() + g.px(14.0),
                        g.pxf(12.5),
                        empty,
                        head.w,
                        false,
                        MUTED,
                    );
                }
                self.with_progress(|app, store| {
                    for (i, entry) in items.iter().enumerate() {
                        let Some((_, r)) = lay.hits.iter().find(|(h, _)| *h == hit(i)) else {
                            break;
                        };
                        let mut page = RgbPage::new_white(lay.shelf_cell_w.max(1), r.h.max(1));
                        let hot = hover == Some(Hot::Today(hit(i)));
                        app.draw_desk_row(
                            &mut page, entry, store, &index, &places, false, hot, &g, &t, 16,
                        );
                        copy_into_rgb(&mut canvas, &page, r.x, r.y);
                    }
                });
            }
        }
        canvas
    }

    /// Recently finished (every chapter of a series read, or a book read to
    /// its end) and recently added (a series' folder or a book's file,
    /// newest first), Today's two shelves.
    pub(in crate::ui) fn desk_today_shelves(&self) -> Shelves {
        // What is on this Mac: a series carried over from another device was
        // not added here, and its logged chapters don't say it was finished.
        let mut series = self.scan_library_items().unwrap_or_default();
        series.retain(|card| !self.is_cloud_card(card));
        let books = gideon_core::books::scan(&self.books_dir).unwrap_or_default();
        let places = gideon_core::BookPlaces::load(&self.books_dir);
        let born = |path: &std::path::Path| -> u64 {
            std::fs::metadata(path)
                .and_then(|m| m.created().or_else(|_| m.modified()))
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs())
        };
        let mut finished: Vec<(u64, Entry)> = Vec::new();
        let mut added: Vec<(u64, Entry)> = Vec::new();
        self.with_progress(|_, store| {
            for card in &series {
                let done = card
                    .chapters
                    .iter()
                    .all(|c| store.get(&c.relative_path).is_some_and(|p| p.is_finished()));
                if done {
                    finished.push((card.latest_read_at(store), Entry::Series(card.clone())));
                }
                let dir = card
                    .series
                    .clone()
                    .unwrap_or_else(|| card.chapters[0].relative_path.clone());
                added.push((
                    born(&self.library_dir.join(dir)),
                    Entry::Series(card.clone()),
                ));
            }
        });
        for card in self.book_cards(&books) {
            let Some(book) = card.books.first() else {
                continue;
            };
            if let Some(p) = places.get(&book.relative_path).filter(|p| p.is_finished()) {
                let at = p.finished_at.unwrap_or(p.updated_at);
                finished.push((at, Entry::Book(card.clone())));
            }
            added.push((
                born(&self.books_dir.join(&book.relative_path)),
                Entry::Book(card),
            ));
        }
        finished.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        // Newest first; the same moment (a fixture, a batch copy) by title.
        added.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.title().cmp(&b.1.title())));
        Shelves {
            finished: finished.into_iter().map(|(_, e)| e).collect(),
            added: added.into_iter().map(|(_, e)| e).collect(),
        }
    }

    /// What is under (`x`, `y`) in content coordinates, if it does
    /// something.
    pub(in crate::ui) fn desk_today_hit(&self, g: &Geom, x: u32, y: u32) -> Option<TodayHit> {
        let lay = self.desk_today_layout(g);
        let hit = lay
            .hits
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(h, _)| *h)?;
        match hit {
            TodayHit::Resume => self.continue_target().map(|_| hit),
            TodayHit::Chapters => {
                matches!(self.continue_target(), Some(ContinueTarget::Manga(_))).then_some(hit)
            }
            TodayHit::Row(i) => (i < self.waiting_rows_all().len()).then_some(hit),
            TodayHit::Finished(i) => (i < self.desk_today_shelves().finished.len()).then_some(hit),
            TodayHit::Added(i) => (i < self.desk_today_shelves().added.len()).then_some(hit),
        }
    }

    pub(in crate::ui) fn desk_tap_today(&mut self, g: &Geom, x: u32, y: u32) -> Result<Flow> {
        match self.desk_today_hit(g, x, y) {
            Some(TodayHit::Resume) => self.desk_resume(),
            Some(TodayHit::Chapters) => {
                let Some(ContinueTarget::Manga(card)) = self.continue_target() else {
                    return Ok(Flow::Continue);
                };
                self.desk_open_chapters(&card)
            }
            Some(TodayHit::Row(i)) => match self.waiting_rows_all().into_iter().nth(i) {
                Some(WaitingRow::Manga(card, _)) => self.open_series_card(&card),
                Some(WaitingRow::Book(book)) => {
                    self.open_book_reader(book)?;
                    Ok(Flow::Continue)
                }
                None => Ok(Flow::Continue),
            },
            Some(TodayHit::Finished(i)) => match self.desk_today_shelves().finished.get(i) {
                Some(entry) => self.desk_open(&entry.clone()),
                None => Ok(Flow::Continue),
            },
            Some(TodayHit::Added(i)) => match self.desk_today_shelves().added.get(i) {
                Some(entry) => self.desk_open(&entry.clone()),
                None => Ok(Flow::Continue),
            },
            None => Ok(Flow::Continue),
        }
    }

    /// Continue reading: what the Continue card names.
    pub(in crate::ui) fn desk_resume(&mut self) -> Result<Flow> {
        match self.continue_target() {
            Some(ContinueTarget::Manga(card)) => self.open_series_card(&card),
            Some(ContinueTarget::Book(book, _)) => {
                self.open_book_reader(book)?;
                Ok(Flow::Continue)
            }
            None => Ok(Flow::Continue),
        }
    }
}

/// "1,208".
fn group_thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}
