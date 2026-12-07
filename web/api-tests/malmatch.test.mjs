// web/malmatch.js: matching library folder names to MyAnimeList entries.
// The fixtures are real MAL search responses (trimmed) for the folder names
// that the old exact-main-title matcher skipped on a real 35-series library.
// Run: npm run test:api
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  matchSeries,
  normalise,
  parseSeries,
  pickBest,
  searchPath,
  CONFIDENT,
} from "../malmatch.js";

const SEARCH = JSON.parse(readFileSync(new URL("./fixtures/mal-search.json", import.meta.url)));

// A search over the recorded responses; records every query asked.
function recorded(asked = []) {
  return async (q) => {
    asked.push(q);
    if (!(q in SEARCH)) throw new Error(`no fixture for ${q}`);
    return SEARCH[q];
  };
}

// --- the eight series the old matcher skipped ------------------------------

const FORMER_FAILURES = [
  // English folder name, romaji main title on MAL.
  ["Cage of Eden", 12586, "Eden no Ori"],
  ["Drifting Dragons", 101479, "Kuutei Dragons"],
  ["Goodnight Punpun", 4632, "Oyasumi Punpun"],
  ["Parasyte", 401, "Kiseijuu"],
  ["PTSD Radio", 61191, "Kouishou Radio"],
  ["Higurashi When They Cry - Abducted by Demons Arc", 1257, "Higurashi no Naku Koro ni: Onikakushi-hen"],
  // Joined words.
  ["Corpse Party - Blood Covered", 19094, "Corpse Party: BloodCovered"],
  // The FAT32 sanitizer's '_' for '/', against MAL's '½'.
  ["Ranma 1_2", 23, "Ranma ½"],
];

for (const [folder, id, title] of FORMER_FAILURES) {
  test(`"${folder}" matches ${title} confidently`, async () => {
    const m = await matchSeries(folder, recorded());
    assert.equal(m.status, "confident", m.reason);
    assert.equal(m.mal_id, id);
    assert.equal(m.title, title);
    assert.ok(m.confidence >= CONFIDENT);
  });
}

// --- authors ---------------------------------------------------------------------

test("an author hint picks Tonogai's Judge over another manga called Judge", async () => {
  const m = await matchSeries("Judge (TONOGAI Yoshiki)", recorded());
  assert.equal(m.mal_id, 17915);
  assert.equal(m.status, "confident");
  assert.match(m.reason, /author matches/);

  // Even when MAL ranks the other Judge first.
  const parsed = parseSeries("Judge (TONOGAI Yoshiki)");
  const reversed = [...SEARCH.Judge].reverse();
  assert.equal(pickBest(parsed, reversed).mal_id, 17915);
});

test("a bare title shared by two entries is a flagged best guess, not a silent pick", async () => {
  const m = await matchSeries("Judge", recorded());
  assert.equal(m.status, "flagged");
  assert.ok(m.mal_id);
  assert.match(m.reason, /check this match/);
});

test("a clearly different author turns an exact title into no match", () => {
  const parsed = parseSeries("Judge (SOMEONE Else)");
  const onlyHosono = SEARCH.Judge.filter((n) => n.id === 48247);
  const m = pickBest(parsed, onlyHosono);
  assert.equal(m.status, "unmatched");
  assert.match(m.reason, /different author/);
});

test("Kasane (MATSUURA Daruma) keeps the name as an author hint", async () => {
  assert.equal(parseSeries("Kasane (MATSUURA Daruma)").authorHint, "MATSUURA Daruma");
  const m = await matchSeries("Kasane (MATSUURA Daruma)", recorded());
  assert.equal(m.status, "confident");
  assert.match(m.reason, /author/);
});

// --- folder decoration -------------------------------------------------------

test("decorated folder names search for the series itself", async () => {
  const cases = [
    ["_______BLEACH", "BLEACH", 12],
    ["Bleach (Color)", "Bleach", 12],
    ["_manga_hajime-no-ippo_", "hajime no ippo", 7],
  ];
  for (const [folder, query, id] of cases) {
    const asked = [];
    const m = await matchSeries(folder, recorded(asked));
    assert.equal(asked[0], query, folder);
    assert.equal(m.mal_id, id, folder);
    assert.equal(m.status, "confident", `${folder}: ${m.reason}`);
  }
  // Bleach's one-shot has the same title; the serialised manga wins.
  assert.equal(parseSeries("Bleach (Color)").authorHint, null);
});

test("parseSeries strips edition, season and volume suffixes", () => {
  assert.equal(parseSeries("Vinland Saga Season 2").core, "Vinland Saga");
  assert.equal(parseSeries("Berserk Vol. 3").core, "Berserk");
  assert.equal(parseSeries("One Piece (Official) [TCB]").core, "One Piece");
  assert.equal(parseSeries("Dorohedoro - Full Color").core, "Dorohedoro");
});

test("normalise folds case, punctuation, ½, accents and a leading The", () => {
  assert.equal(normalise("Ranma ½"), normalise("Ranma 1/2"));
  assert.equal(normalise("The Greatest Estate Developer"), "greatest estate developer");
  assert.equal(normalise("Kōishō Radio"), "koisho radio");
  assert.equal(normalise("Frieren: Beyond Journey’s End"), normalise("Frieren_ Beyond Journey's End"));
});

// --- no match ----------------------------------------------------------------------

test("a nonsense title is unmatched with a reason", async () => {
  const m = await matchSeries("Zxqvbnm Plorktastic Wobble", recorded());
  assert.equal(m.status, "unmatched");
  assert.equal(m.mal_id, null);
  assert.match(m.reason, /no results/);
});

test("a weak resemblance is unmatched and names the closest entry", () => {
  const m = pickBest(parseSeries("Drifting Clouds Over Tokyo"), SEARCH["Drifting Dragons"]);
  assert.equal(m.status, "unmatched");
  assert.match(m.reason, /closest was “.+”.* at \d+%/);
  assert.ok(m.candidates.length > 0, "candidates are offered for a manual pick");
});

test("search errors propagate so the caller can back off", async () => {
  await assert.rejects(
    matchSeries("Berserk", async () => {
      throw Object.assign(new Error("rate limited"), { status: 429 });
    }),
    (e) => e.status === 429
  );
});

test("the search asks for every title, the authors, and ten results", () => {
  const p = searchPath("Parasyte");
  assert.match(p, /limit=10/);
  assert.match(p, /alternative_titles/);
  assert.match(p, /authors\{first_name,last_name\}/);
});
