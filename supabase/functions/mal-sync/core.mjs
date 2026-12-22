// The MyAnimeList job's rules, with no network or database in them (tests:
// web/api-tests/mal-job.test.mjs).
//
// Same safety rules as the web's sync (web/app.js) and the Mac app's
// (crates/gideon-sync/src/mal.rs); keep the three matchers in step:
//  * write only an entry one of whose titles matches EXACTLY (titleKey);
//  * never move MAL backwards;
//  * a 429 stops the run at once.

export const MATCHER_VERSION = 2;
/** A series MAL did not have is looked for again after this long. */
const RECHECK_MS = 30 * 24 * 3600 * 1000;

const normTitle = (s) =>
  String(s || "").toLowerCase().replace(/[^a-z0-9]+/g, " ").trim();

export function titleKey(s) {
  return String(s || "")
    .toLowerCase()
    .replace(/½/g, " 1 2 ") // before NFKD, which spells it "1⁄2"
    .normalize("NFKD")
    .replace(/[\u0300-\u036f]/g, "")
    .replace(/[^a-z0-9]+/g, " ")
    .trim()
    .replace(/^the /, "")
    .replace(/ /g, "");
}

/** A library folder name as a MAL query, plus any "(Author)" note. */
export function cleanSeries(raw) {
  let hint = "";
  let s = String(raw)
    .replace(/_/g, " ")
    .replace(/\(([^)]*)\)/g, (_, h) => {
      hint += ` ${h}`;
      return " ";
    })
    .replace(/^\s*manga\b\s*[-:]?\s*/i, "");
  if (!/\s/.test(s.trim()) && s.includes("-")) s = s.replace(/-/g, " ");
  s = s.replace(/\s+-\s+/g, ": ").replace(/\s+/g, " ").trim();
  return { query: s || String(raw).replace(/_/g, " ").trim(), hint: hint.trim() };
}

const SERIAL = new Set(["manga", "manhwa", "manhua", "oel", "doujinshi"]);

const isNovel = (n) => ["light_novel", "novel"].includes(n.media_type);
const hasTitle = (n, key) =>
  [n.title, n.alternative_titles?.en, ...(n.alternative_titles?.synonyms || [])].some(
    (t) => t && titleKey(t) === key
  );

/** The MAL entry a cleaned series is, or null. */
export function pickManga(nodes, { query, hint }) {
  const want = titleKey(query);
  if (want.length < 2) return null;
  const hits = (nodes || []).filter((n) => !isNovel(n) && hasTitle(n, want));
  if (!hits.length) return null;
  const hintWords = normTitle(hint).split(" ").filter((w) => w.length > 2);
  const score = (n) => {
    const authors = normTitle(
      (n.authors || []).map((a) => `${a.node?.first_name || ""} ${a.node?.last_name || ""}`).join(" ")
    ).split(" ");
    return hintWords.filter((w) => authors.includes(w)).length * 10 + (SERIAL.has(n.media_type) ? 1 : 0);
  };
  return hits.reduce((best, n) => (score(n) > score(best) ? n : best));
}

/** reading_progress rows → Map(series_key → chapters read to the last page). */
export function finishedBySeries(rows) {
  const out = new Map();
  for (const r of rows) {
    if (!(r.total_pages > 0 && r.current_page + 1 >= r.total_pages)) continue;
    const slash = r.chapter_key.lastIndexOf("/");
    const series = slash < 0 ? r.chapter_key : r.chapter_key.slice(0, slash);
    out.set(series, (out.get(series) || 0) + 1);
  }
  return out;
}

/** "The Apothecary Diaries: Volume 8 (Light Novel)" → { series, volume }, or
 *  null when it can't be placed for certain. Mirrors mal.rs. */
export function parseNovelTitle(title) {
  const words = normTitle(title).split(" ").filter(Boolean);
  if (words.includes("part")) return null; // MAL counts volumes across parts
  const at = words.findIndex((w) => w === "volume" || w === "vol");
  if (at < 0 || !/^\d+$/.test(words[at + 1] || "") || !(+words[at + 1] > 0)) return null;
  if (/^\d+$/.test(words[at + 2] || "")) return null; // "Volume 8.5"
  const series = words.slice(0, at);
  if (series.slice(-2).join(" ") === "light novel") series.splice(-2);
  return series.length ? { series: series.join(" "), volume: +words[at + 1] } : null;
}

/** book_places rows → Map(series → Set of finished volumes). A book is
 *  finished when a device saw its last page, or when its place is past the
 *  start of its last chapter (where a jump from the contents lands). */
export function finishedVolumes(rows) {
  const out = new Map();
  for (const r of rows) {
    const atEnd = r.chapters >= 2 && r.chapter + 1 >= r.chapters && r.block > 0;
    if (!r.finished && !atEnd) continue;
    const file = r.book_key.split("/").pop().replace(/\.epub$/, "").split(" -- ")[0];
    const book = parseNovelTitle(r.title?.trim() || file);
    if (!book) continue;
    if (!out.has(book.series)) out.set(book.series, new Set());
    out.get(book.series).add(book.volume);
  }
  return out;
}

/** The light novel a series is, or null unless exactly one matches. */
export function pickNovel(nodes, series) {
  const hits = (nodes || []).filter((n) => isNovel(n) && hasTitle(n, titleKey(series)));
  return hits.length === 1 ? hits[0] : null;
}

/** Volumes MAL can honestly be moved to: on from `have`, up to a gap. */
export function volumesThrough(have, finished) {
  let n = have;
  while (finished.has(n + 1)) n++;
  return n;
}

/** The entries of a MAL list or search answer. Anything unreadable throws:
 *  taken for "nothing there", it would be written over from zero. */
export function malEntries(answer) {
  if (!Array.isArray(answer?.data)) throw new Error("MyAnimeList sent an unreadable answer");
  return answer.data;
}

/** One entry's list status from its own page; undefined when not listed. */
export function malStatus(answer, id) {
  if (answer?.id !== id) throw new Error("MyAnimeList sent an unreadable answer");
  return answer.my_list_status;
}

/** A refreshed token pair, or a throw: storing half of one would end the
 *  connection for every client. */
export function tokenPair(answer, now = Date.now()) {
  const { access_token, refresh_token, expires_in } = answer || {};
  if (!access_token || !refresh_token) {
    throw new Error("MyAnimeList sent an unreadable token answer");
  }
  return { access_token, refresh_token, expires_at: Math.floor(now / 1000) + (expires_in || 3600) };
}

/** The wait before the next try after `fails` failures in a row: 15 min
 *  doubling to a day; being rate-limited starts at an hour. */
export function backoffMs(fails, rateLimited) {
  const steps = Math.max(fails, rateLimited ? 3 : 1);
  return Math.min(15 * 60_000 * 2 ** (steps - 1), 24 * 3600_000);
}

/** The list write for one entry, or null when MAL is already there. */
export function planWrite(finished, total, current, field = "num_chapters_read") {
  const have = current?.[field] || 0;
  if (finished <= 0 || (current && finished <= have)) return null;
  const completed =
    (total > 0 && finished >= total) || current?.status === "completed";
  return { status: completed ? "completed" : "reading", [field]: finished };
}

/**
 * Bring one account's list up to date.
 *
 * `finished`: finishedBySeries(). `novels`: finishedVolumes(). `known`: Map(series_key → mal_series row).
 * `api`: { list(), entry(id), search(query), update(id, body) }, errors carrying
 * `.status`. `save(rows)` stores mal_series rows as they are learned, so a
 * stopped run resumes where it was; it throws when the run lost its claim on
 * the account. `outOfTime()` ends the run early.
 *
 * Returns { updated, kept, unmatched, done, rateLimited, error }.
 */
export async function runSync({
  finished, novels = new Map(), known, api, save, dryRun = false,
  now = Date.now(), outOfTime = () => false, pause = async (_ms) => {},
}) {
  const out = { updated: [], kept: [], unmatched: [], done: true, rateLimited: false, error: null };
  const stop = (e) => {
    out.done = false;
    out.rateLimited = e?.status === 429;
    out.error = e ? String(e.message || e) : "out of time";
    return out;
  };
  const current = (row) => row && row.matcher_version === MATCHER_VERSION;

  // Only series whose finished count passed what was last sent.
  const read = [
    ...[...finished].map(([key, n]) => ({ key, n, wanted: cleanSeries(key) })),
    // A folder name can't hold a slash, so the two never share a key.
    ...[...novels].map(([series, volumes]) => ({
      key: `novel/${series}`, n: volumes.size, volumes, wanted: { query: series },
    })),
  ];
  const moved = read.filter(({ key, n }) => {
    const row = known.get(key);
    if (!current(row)) return true;
    if (row.mal_id == null) return now - Date.parse(row.checked_at) > RECHECK_MS;
    return n > row.sent;
  });
  if (!moved.length) return out;

  let list;
  try {
    list = await api.list();
  } catch (e) {
    return stop(e);
  }

  // Match, then merge folders of one MAL entry to the furthest.
  const targets = new Map();
  for (const { key, n, volumes, wanted } of moved) {
    let row = known.get(key);
    if (!current(row) || row.mal_id == null) {
      if (outOfTime()) return stop(null);
      let match = null;
      if (titleKey(wanted.query).length >= 2) {
        await pause(250);
        try {
          const nodes = await api.search(wanted.query.slice(0, 64));
          match = volumes ? pickNovel(nodes, wanted.query) : pickManga(nodes, wanted);
        } catch (e) {
          if (e.status === 429) return stop(e);
          out.done = false;
          out.error = `search: ${e.message || e}`;
          continue;
        }
      }
      row = {
        series_key: key,
        mal_id: match?.id ?? null,
        mal_title: match?.title ?? null,
        total: (volumes ? match?.num_volumes : match?.num_chapters) || 0,
        sent: 0,
        matcher_version: MATCHER_VERSION,
        checked_at: new Date(now).toISOString(),
      };
      if (!dryRun) await save([row]);
    }
    if (row.mal_id == null) {
      out.unmatched.push(key);
      continue;
    }
    const t = targets.get(row.mal_id) || { rows: [], finished: 0, volumes: null };
    t.rows.push({ ...row, sent: n });
    t.finished = Math.max(t.finished, n);
    if (volumes) t.volumes = new Set([...(t.volumes || []), ...volumes]);
    targets.set(row.mal_id, t);
  }

  for (const [id, t] of targets) {
    const { mal_title: title, total } = t.rows[0];
    const field = t.volumes ? "num_volumes_read" : "num_chapters_read";
    // Volumes of the same series under a name that did not move this time.
    for (const { key, volumes } of t.volumes ? read : []) {
      if (volumes && known.get(key)?.mal_id === id) volumes.forEach((v) => t.volumes.add(v));
    }
    const plan = (entry) =>
      planWrite(
        t.volumes ? volumesThrough(entry?.[field] || 0, t.volumes) : t.finished,
        total, entry, field,
      );
    let have = list.get(id);
    let body = plan(have);
    if (body && !dryRun) {
      if (outOfTime()) return stop(null);
      await pause(250);
      try {
        // The list is as old as this run: another app, or the reader, may
        // have moved the entry on since.
        have = await api.entry(id);
        body = plan(have);
        if (body) await api.update(id, body);
      } catch (e) {
        // 429, MAL down or a dead token: stop. Anything else is about this
        // entry alone.
        if (!e.status || e.status === 429 || e.status === 401 || e.status >= 500) return stop(e);
        out.done = false;
        out.error = `${title}: ${e.message || e}`;
        continue;
      }
    }
    if (body) {
      out.updated.push({ title, from: have?.[field] || 0, ...body });
    } else {
      out.kept.push(title);
    }
    if (!dryRun) await save(t.rows);
  }
  return out;
}
