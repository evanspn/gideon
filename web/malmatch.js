// Matching a library series (its folder name on the Kobo) to a MyAnimeList
// entry. Pure functions, no DOM and no network, so node can test them
// (web/api-tests/malmatch.test.mjs); app.js supplies the search.
//
// Why this is more than "titles equal": folder names are whatever the
// download was called. MAL's main title is usually the romaji one ("Kiseijuu"
// for "Parasyte"), words get joined or split ("BloodCovered"), the device's
// FAT32-safe sanitizer turns ':' '/' '?' into '_' ("Ranma 1_2" for
// "Ranma ½"), and folders carry decoration: "_______BLEACH",
// "_manga_hajime-no-ippo_", "Bleach (Color)", "Kasane (MATSUURA Daruma)".
//
// So a candidate is scored against EVERY title MAL lists for it (main,
// English, Japanese, synonyms):
//   exact normalised match      1.0   (0.96 when only a synonym matches)
//   same with spaces removed    0.95  (0.91 for a synonym)
//   otherwise                   0.9 × the best of token Dice / bigram Dice
//                               (and never "confident" on its own)
// then adjusted: +0.1 when a "(LAST First)" author hint matches the entry's
// authors, -0.3 when a full-name hint clearly doesn't; a small bonus for
// MAL's own ranking (≤ 0.02); comics are preferred over novels on ties.
//
//   confidence ≥ 0.9        confident — safe to write and to remember
//   0.75 ≤ confidence < 0.9 best guess — used, but flagged for a check
//   below 0.75              unmatched, with a human reason

export const CONFIDENT = 0.9;
export const BEST_GUESS = 0.75;

// What the search must ask MAL for, so every title and the authors are there.
export const SEARCH_FIELDS =
  "alternative_titles,media_type,num_chapters,mean,authors{first_name,last_name}";
export const SEARCH_LIMIT = 10;

/// The MAL API path (for the api/mal proxy) that searches for `q`.
export function searchPath(q) {
  return `manga?q=${encodeURIComponent(String(q).slice(0, 64))}&limit=${SEARCH_LIMIT}&fields=${SEARCH_FIELDS}`;
}

const FRACTIONS = { "½": " 1/2 ", "⅓": " 1/3 ", "⅔": " 2/3 ", "¼": " 1/4 ", "¾": " 3/4 " };

/// Comparable form of a title: case, accents, punctuation, "½" → "1 2",
/// "&" → "and", apostrophes dropped ("Journey's" = "Journeys"), underscores
/// and dashes are spaces, a leading "The" is ignored.
export function normalise(s) {
  let t = String(s ?? "");
  t = t.replace(/[½⅓⅔¼¾]/g, (c) => FRACTIONS[c]);
  t = t.normalize("NFKD").replace(/\p{M}+/gu, "");
  t = t.toLowerCase();
  t = t.replace(/&/g, " and ");
  t = t.replace(/['’‘`´]/g, "");
  t = t.replace(/[^\p{L}\p{N}]+/gu, " ").trim();
  t = t.replace(/^the\s+/, "");
  return t;
}

/// normalise() with the spaces taken out: "Blood Covered" = "BloodCovered".
export const compact = (s) => normalise(s).replace(/ /g, "");

// Parenthetical / suffix words that describe the copy, not the work.
const EDITION_WORDS = new Set(
  (
    "color colour colored coloured colorized official digital raw raws complete english eng en jp " +
    "scan scans scanlation scanlations fan fanmade uncensored censored remastered deluxe edition " +
    "omnibus full webtoon version ver hd hq translated volume volumes vol chapters chapter ch " +
    "season part manga manhwa manhua oneshot one shot ongoing completed finished series collection " +
    "kodansha viz yen press dark horse seven seas mangadex tcb"
  ).split(" ")
);

const looksLikeEdition = (inner) => {
  const words = normalise(inner).split(" ").filter(Boolean);
  return !words.length || words.some((w) => EDITION_WORDS.has(w) || /^\d+$/.test(w));
};

// "(TONOGAI Yoshiki)", "(MATSUURA Daruma)": 1–4 alphabetic words, at least
// one capitalised, nothing edition-like.
const looksLikeAuthor = (inner) => {
  const words = inner.trim().split(/\s+/).filter(Boolean);
  if (!words.length || words.length > 4) return false;
  if (!words.every((w) => /^[\p{L}][\p{L}.'’-]*$/u.test(w))) return false;
  if (!words.some((w) => /^\p{Lu}/u.test(w))) return false;
  return !looksLikeEdition(inner);
};

/// Folder name → { folder, display, core, authorHint, queries }.
/// `core` is the title the candidates are scored against; `queries` are the
/// searches to try, in order (core first, then fallbacks).
export function parseSeries(folder) {
  let s = String(folder ?? "");
  // FAT32 sanitizer: '/' between digits ("1_2" → "1/2"), everything else a space.
  s = s.replace(/(\d)_(\d)/g, "$1/$2").replace(/_+/g, " ");
  s = s.replace(/\s+/g, " ").trim();

  let authorHint = null;
  // Parentheticals: an author name becomes a hint; anything else is decoration.
  s = s.replace(/\s*\(([^()]*)\)/g, (_, inner) => {
    if (!authorHint && looksLikeAuthor(inner)) authorHint = inner.trim();
    return " ";
  });
  // Bracketed group/scan tags.
  s = s.replace(/\s*[[{][^\]}]*[\]}]/g, " ");
  s = s.replace(/\s+/g, " ").trim();
  // Leading "manga" token ("_manga_hajime-no-ippo_").
  s = s.replace(/^manga(?:[\s:-]+)(?=\S)/i, "");
  // A single hyphenated slug ("hajime-no-ippo") is spaced words.
  if (!/\s/.test(s) && /\p{L}-\p{L}/u.test(s)) s = s.replace(/-+/g, " ");
  // Trailing edition / season / volume / colour suffixes, repeatedly.
  const SUFFIXES = [
    /[\s:–—-]+(?:season|s)\s*\d+$/i,
    /[\s:–—-]+(?:vol(?:ume)?\.?|v)\s*\d+(?:\s*-\s*\d+)?$/i,
    /[\s:–—-]+(?:full\s+)?colou?r(?:ed|ized)?(?:\s+edition)?$/i,
    /[\s:–—-]+(?:official|digital|complete|uncensored|remastered|deluxe)(?:\s+edition)?$/i,
  ];
  for (let changed = true; changed; ) {
    changed = false;
    for (const re of SUFFIXES) {
      const next = s.replace(re, "").trim();
      if (next && next !== s) {
        s = next;
        changed = true;
      }
    }
  }
  s = s.replace(/^[\s:–—-]+|[\s:–—-]+$/g, "").trim();
  const core = s || String(folder ?? "").trim();

  const queries = [core];
  // "Higurashi When They Cry - Abducted by Demons Arc": the series name alone
  // finds the arc when the full title doesn't.
  const main = core.split(/\s+[–—-]\s+|:\s+/)[0].trim();
  if (main && main !== core && normalise(main).length >= 3) queries.push(main);
  // Joined-vs-spaced words: the compacted title as a last resort.
  const joined = core.replace(/[^\p{L}\p{N}]+/gu, "");
  if (joined.length >= 3 && joined !== core && !queries.includes(joined)) queries.push(joined);

  return {
    folder: String(folder ?? ""),
    display: core,
    core,
    authorHint,
    queries: [...new Set(queries)].filter((q) => normalise(q).length >= 1),
  };
}

// --- scoring --------------------------------------------------------------------

const tokens = (s) => normalise(s).split(" ").filter(Boolean);

function dice(a, b) {
  if (!a.length || !b.length) return 0;
  const counts = new Map();
  for (const x of a) counts.set(x, (counts.get(x) || 0) + 1);
  let common = 0;
  for (const x of b) {
    const n = counts.get(x) || 0;
    if (n > 0) {
      common++;
      counts.set(x, n - 1);
    }
  }
  return (2 * common) / (a.length + b.length);
}

const bigrams = (s) => {
  const out = [];
  for (let i = 0; i < s.length - 1; i++) out.push(s.slice(i, i + 2));
  return out;
};

/// 0..1 likeness of two titles that aren't equal after normalising.
export function similarity(a, b) {
  return Math.max(dice(tokens(a), tokens(b)), dice(bigrams(compact(a)), bigrams(compact(b))));
}

/// Every title MAL lists for a node, labelled by where it came from.
export function candidateTitles(node) {
  const alt = node?.alternative_titles || {};
  const out = [];
  if (node?.title) out.push({ via: "title", text: node.title });
  if (alt.en) out.push({ via: "English title", text: alt.en });
  for (const syn of alt.synonyms || []) if (syn) out.push({ via: "synonym", text: syn });
  if (alt.ja) out.push({ via: "Japanese title", text: alt.ja });
  return out;
}

const COMIC = new Set(["manga", "manhwa", "manhua", "oel"]);
// Ties go to the serialised comic, then shorter comic forms, then prose.
const TYPE_ADJUST = { one_shot: -0.01, doujinshi: -0.02, novel: -0.04, light_novel: -0.04 };

function authorFit(hint, node) {
  if (!hint) return { adjust: 0, note: null };
  const want = tokens(hint);
  const authors = (node.authors || []).map((a) => a.node || a).filter(Boolean);
  if (!authors.length) return { adjust: 0, note: null };
  const have = new Set(authors.flatMap((a) => tokens(`${a.first_name || ""} ${a.last_name || ""}`)));
  const hits = want.filter((t) => have.has(t)).length;
  if (hits >= Math.min(2, want.length)) return { adjust: 0.1, note: "author matches" };
  if (hits > 0) return { adjust: 0.03, note: "author partly matches" };
  if (want.length >= 2) return { adjust: -0.3, note: "different author" };
  return { adjust: 0, note: null };
}

/// Score one MAL node against a parsed series. `rank` is its position in
/// MAL's results (0 = first).
export function scoreCandidate(parsed, node, rank = 0) {
  const target = normalise(parsed.core);
  const targetCompact = target.replace(/ /g, "");
  let best = { base: 0, kind: "fuzzy", via: "title", text: node?.title || "" };
  for (const t of candidateTitles(node)) {
    const n = normalise(t.text);
    let base;
    let kind;
    // A synonym is weaker evidence than the main or English title: MAL lists
    // "Hajime no Ippo!" as a synonym of an unrelated anthology.
    const weak = t.via === "synonym" ? 0.04 : 0;
    if (n && n === target) {
      base = 1 - weak;
      kind = "exact";
    } else if (n && n.replace(/ /g, "") === targetCompact) {
      base = 0.95 - weak;
      kind = "compact";
    } else {
      base = 0.9 * similarity(t.text, parsed.core);
      kind = "fuzzy";
    }
    if (base > best.base) best = { base, kind, via: t.via, text: t.text };
  }
  const author = authorFit(parsed.authorHint, node);
  const raw =
    best.base +
    author.adjust +
    0.02 * Math.max(0, 1 - rank / SEARCH_LIMIT) +
    (TYPE_ADJUST[node?.media_type] || 0);
  let confidence = Math.max(0, Math.min(1, raw));
  // A fuzzy resemblance alone is never "confident".
  if (best.kind === "fuzzy") confidence = Math.min(confidence, CONFIDENT - 0.01);
  return { node, raw, confidence, kind: best.kind, via: best.via, matched: best.text, author: author.note };
}

/// A summary of a candidate for reports and the picker.
export function summarise(scored) {
  const n = scored.node;
  return {
    id: n.id,
    title: n.title || "",
    en: n.alternative_titles?.en || "",
    media_type: n.media_type || "",
    num_chapters: n.num_chapters || 0,
    picture: n.main_picture?.medium || n.main_picture?.large || null,
    confidence: Math.round(scored.confidence * 100) / 100,
  };
}

const pct = (x) => `${Math.round(x * 100)}%`;

/// Pick the best of `results` ([{ node, rank }] or plain nodes) for a parsed
/// series. Returns { mal_id, title, confidence, status, reason, candidates }.
export function pickBest(parsed, results) {
  const scored = results
    .map((r, i) => (r && r.node && "rank" in r ? scoreCandidate(parsed, r.node, r.rank) : scoreCandidate(parsed, r, i)))
    .filter((s) => s.node?.id)
    .sort((a, b) => b.raw - a.raw);
  const candidates = scored.slice(0, 8).map(summarise);
  if (!scored.length) {
    return {
      mal_id: null,
      title: null,
      confidence: 0,
      status: "unmatched",
      reason: `no results on MyAnimeList for “${parsed.core}”`,
      candidates,
    };
  }
  const top = scored[0];
  let confidence = top.confidence;
  let reason;
  // Two different entries with the same title and the same kind of
  // publication, and no author to tell them apart: a guess, not a match.
  const twin = scored.find(
    (s) =>
      s !== top &&
      s.kind !== "fuzzy" &&
      top.kind !== "fuzzy" &&
      top.raw - s.raw < 0.025 &&
      (COMIC.has(s.node.media_type) ? "comic" : s.node.media_type) ===
        (COMIC.has(top.node.media_type) ? "comic" : top.node.media_type)
  );
  if (twin && top.author !== "author matches") {
    confidence = Math.min(confidence, 0.85);
    reason = `${scored.filter((s) => s.kind !== "fuzzy" && top.raw - s.raw < 0.025).length} entries are called “${top.matched}” — check this match`;
  }
  const status = confidence >= CONFIDENT ? "confident" : confidence >= BEST_GUESS ? "flagged" : "unmatched";
  if (!reason) {
    const how =
      top.kind === "exact"
        ? `same ${top.via}`
        : top.kind === "compact"
          ? `same ${top.via} ignoring spaces`
          : `closest ${top.via} “${top.matched}”`;
    if (status === "confident") reason = `${how}${top.author ? `, ${top.author}` : ""}`;
    else if (status === "flagged") reason = `best guess: ${how} (${pct(confidence)}) — check this match`;
    else
      reason = `no confident match — closest was “${top.node.title}”${
        top.matched !== top.node.title ? ` (“${top.matched}”)` : ""
      } at ${pct(confidence)}${top.author === "different author" ? ", by a different author" : ""}`;
  }
  return {
    mal_id: status === "unmatched" ? null : top.node.id,
    title: status === "unmatched" ? null : top.node.title,
    num_chapters: status === "unmatched" ? 0 : top.node.num_chapters || 0,
    confidence: Math.round(confidence * 1000) / 1000,
    status,
    reason,
    candidates,
  };
}

/// Match a folder name using `search(q)` → Promise<MAL nodes>. Tries the
/// query variants in order until one gives a confident answer; candidates
/// from every search made are pooled. Search errors propagate to the caller
/// (it decides about backoff); nothing is swallowed here.
export async function matchSeries(folder, search) {
  const parsed = parseSeries(folder);
  const pool = new Map();
  let result = null;
  for (const q of parsed.queries) {
    // MAL refuses searches under 3 characters.
    if (q.length < 3) continue;
    const nodes = (await search(q)) || [];
    nodes.forEach((node, rank) => {
      if (node?.id && !pool.has(node.id)) pool.set(node.id, { node, rank });
    });
    result = pickBest(parsed, [...pool.values()]);
    if (result.status === "confident") break;
  }
  if (!result) result = pickBest(parsed, []);
  return { ...result, query: parsed.core, authorHint: parsed.authorHint };
}
