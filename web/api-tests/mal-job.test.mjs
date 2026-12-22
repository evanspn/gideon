// The Supabase MyAnimeList job's rules (supabase/functions/mal-sync/core.mjs).
import test from "node:test";
import assert from "node:assert/strict";
import {
  backoffMs, cleanSeries, finishedBySeries, finishedVolumes, malEntries, malStatus, pickManga, planWrite,
  parseNovelTitle, runSync, titleKey, tokenPair,
  MATCHER_VERSION,
} from "../../supabase/functions/mal-sync/core.mjs";

const read = (chapter_key, current_page, total_pages) => ({ chapter_key, current_page, total_pages });
const node = (id, title, extra = {}) => ({ id, title, media_type: "manga", num_chapters: 0, ...extra });
const httpError = (status) => Object.assign(new Error(`HTTP ${status}`), { status });

function fake({ list = [], now, found = {}, failUpdate } = {}) {
  const calls = { list: 0, searches: [], updates: [], saved: [] };
  return {
    calls,
    save: async (rows) => calls.saved.push(...rows),
    api: {
      list: async () => (calls.list++, new Map(list)),
      entry: async (id) => new Map(now || list).get(id),
      search: async (q) => {
        calls.searches.push(q);
        if (found[q] instanceof Error) throw found[q];
        return found[q] || [];
      },
      update: async (id, body) => {
        if (failUpdate) throw failUpdate;
        calls.updates.push([id, body]);
      },
    },
  };
}
const run = (f, finished, known = new Map(), extra = {}) =>
  runSync({ finished: new Map(finished), known, api: f.api, save: f.save, ...extra });

test("folder names and MAL titles compare equal", () => {
  assert.equal(titleKey("Ranma ½"), titleKey(cleanSeries("Ranma 1_2").query));
  assert.equal(titleKey("Vagabond"), titleKey(cleanSeries("_______Vagabond").query));
  assert.equal(cleanSeries("_manga_hajime-no-ippo_").query, "hajime no ippo");
  assert.deepEqual(cleanSeries("Judge (TONOGAI Yoshiki)"), { query: "Judge", hint: "TONOGAI Yoshiki" });
});

test("only an exact title matches, and the author decides between two", () => {
  assert.equal(pickManga([node(1, "Berserk Gaiden")], cleanSeries("Berserk")), null);
  const judges = [
    node(1, "Judge"),
    node(2, "Judge", { authors: [{ node: { first_name: "Yoshiki", last_name: "Tonogai" } }] }),
  ];
  assert.equal(pickManga(judges, cleanSeries("Judge (TONOGAI Yoshiki)")).id, 2);
});

test("only chapters read to the last page count", () => {
  const got = finishedBySeries([
    read("Berserk/Chapter 1.cbz", 19, 20), read("Berserk/Chapter 2.cbz", 3, 20), read("B/x.cbz", 0, 0),
  ]);
  assert.deepEqual([...got], [["Berserk", 1]]);
});

test("MAL never moves backwards, and completed stays completed", () => {
  assert.equal(planWrite(22, 0, { num_chapters_read: 300 }), null);
  assert.equal(planWrite(5, 0, { num_chapters_read: 5 }), null);
  assert.deepEqual(planWrite(6, 0, { num_chapters_read: 5, status: "completed" }), {
    status: "completed", num_chapters_read: 6,
  });
  assert.deepEqual(planWrite(76, 76, undefined), { status: "completed", num_chapters_read: 76 });
});

test("two folders of one series write once, the furthest", async () => {
  const f = fake({ found: { Vagabond: [node(656, "Vagabond")] } });
  const out = await run(f, [["Vagabond", 26], ["_______Vagabond", 104]]);
  assert.deepEqual(f.calls.updates, [[656, { status: "reading", num_chapters_read: 104 }]]);
  assert.equal(out.done, true);
  assert.equal(f.calls.saved.filter((r) => r.sent > 0).length, 2);
});

test("a series already sent costs no MAL request at all", async () => {
  const f = fake();
  const row = {
    series_key: "Berserk", mal_id: 2, mal_title: "Berserk", total: 0,
    sent: 22, matcher_version: MATCHER_VERSION, checked_at: new Date().toISOString(),
  };
  const out = await run(f, [["Berserk", 22]], new Map([["Berserk", row]]));
  assert.equal(out.done, true);
  assert.equal(f.calls.list, 0);
  // One more chapter: written without searching again.
  await run(f, [["Berserk", 23]], new Map([["Berserk", row]]));
  assert.deepEqual(f.calls.searches, []);
  assert.deepEqual(f.calls.updates, [[2, { status: "reading", num_chapters_read: 23 }]]);
});

test("an entry moved on since the list was read is left alone", async () => {
  const at = (n) => [[2, { status: "reading", num_chapters_read: n }]];
  const f = fake({ list: at(5), now: at(10), found: { Berserk: [node(2, "Berserk")] } });
  const out = await run(f, [["Berserk", 7]]);
  assert.deepEqual(f.calls.updates, []);
  assert.deepEqual(out.kept, ["Berserk"]);
});

test("a run that lost the account stops before writing to MAL", async () => {
  const f = fake({ found: { Berserk: [node(2, "Berserk")] } });
  const save = async () => { throw new Error("disconnected during the run"); };
  await assert.rejects(run(f, [["Berserk", 22]], new Map(), { save }));
  assert.deepEqual(f.calls.updates, []);
});

test("an unreadable answer is an error, never an empty list or half a token", () => {
  for (const bad of [null, {}, { data: null }]) assert.throws(() => malEntries(bad));
  assert.deepEqual(malEntries({ data: [] }), []);
  for (const bad of [null, {}, { id: 3 }]) assert.throws(() => malStatus(bad, 2));
  assert.equal(malStatus({ id: 2 }, 2), undefined);
  for (const bad of [null, {}, { access_token: "a" }]) assert.throws(() => tokenPair(bad));
  assert.deepEqual(tokenPair({ access_token: "a", refresh_token: "r", expires_in: 10 }, 5000), {
    access_token: "a", refresh_token: "r", expires_at: 15,
  });
});

test("a rate limit stops the run and is not recorded as sent", async () => {
  const f = fake({ found: { Berserk: [node(2, "Berserk")] }, failUpdate: httpError(429) });
  const out = await run(f, [["Berserk", 22]]);
  assert.equal(out.rateLimited, true);
  assert.equal(out.done, false);
  assert.ok(f.calls.saved.every((r) => r.sent === 0));
});

test("a failed search leaves the run unfinished but the rest still goes", async () => {
  const f = fake({ found: { Judge: httpError(502), Berserk: [node(2, "Berserk")] } });
  const out = await run(f, [["Judge", 3], ["Berserk", 22]]);
  assert.equal(out.done, false);
  assert.equal(f.calls.updates.length, 1);
});

test("a dry run reports and writes nothing", async () => {
  const f = fake({ found: { Berserk: [node(2, "Berserk")] } });
  const out = await run(f, [["Berserk", 22]], new Map(), { dryRun: true });
  assert.equal(out.updated.length, 1);
  assert.deepEqual([f.calls.updates, f.calls.saved], [[], []]);
});

test("backoff doubles to a day, and a rate limit starts at an hour", () => {
  assert.deepEqual([1, 2, 20].map((n) => backoffMs(n, false) / 60_000), [15, 30, 1440]);
  assert.equal(backoffMs(1, true) / 60_000, 60);
});

const book = (title, extra = {}) =>
  ({ book_key: "x/y.epub", title, chapter: 3, block: 9, chapters: 20, finished: true, ...extra });
const novel = (id, title, num_volumes = 0) => node(id, title, { media_type: "light_novel", num_volumes });

test("a book title gives a series and volume, or nothing", () => {
  assert.deepEqual(parseNovelTitle("The Apothecary Diaries: Volume 8 (Light Novel)"),
    { series: "the apothecary diaries", volume: 8 });
  assert.deepEqual(parseNovelTitle("Mushoku Tensei Light Novel Vol 2"), { series: "mushoku tensei", volume: 2 });
  for (const t of ["Bookworm: Part 1 Volume 1", "Project Hail Mary", "Volume 3", "Overlord, Vol. 8.5"]) {
    assert.equal(parseNovelTitle(t), null);
  }
});

test("finished is the last page seen, or a place inside the last chapter", () => {
  const got = finishedVolumes([
    book("Overlord Vol 1"),
    book("Overlord Vol 2", { finished: false, chapter: 19 }),
    book("Overlord Vol 3", { finished: false, chapter: 19, block: 0 }),
    book("Overlord Vol 4", { finished: false }),
    book(null, { book_key: "a/Overlord Vol 5 -- Maruyama.epub" }),
  ]);
  assert.deepEqual([...got.get("overlord")], [1, 2, 5]);
});

test("light novels move MAL's volume count, up to a gap, on the novel entry", async () => {
  const found = { overlord: [node(1, "Overlord"), novel(2, "Overlord", 16)] };
  const novels = (...v) => ({ novels: new Map([["overlord", new Set(v)]]) });
  let f = fake({ found });
  await run(f, [], new Map(), novels(1, 2, 4));
  assert.deepEqual(f.calls.updates, [[2, { status: "reading", num_volumes_read: 2 }]]);
  const row = f.calls.saved.at(-1);
  assert.deepEqual([row.series_key, row.total, row.sent], ["novel/overlord", 16, 3]);

  f = fake({ found });
  await run(f, [], new Map(), novels(8)); // would claim volumes 1-7
  assert.deepEqual(f.calls.updates, []);

  f = fake({ found, list: [[2, { num_volumes_read: 7 }]] });
  await run(f, [], new Map(), novels(8));
  assert.deepEqual(f.calls.updates, [[2, { status: "reading", num_volumes_read: 8 }]]);
});

test("two light novels with one title are left alone", async () => {
  const f = fake({ found: { overlord: [novel(2, "Overlord"), novel(3, "Overlord")] } });
  const out = await run(f, [], new Map(), { novels: new Map([["overlord", new Set([1])]]) });
  assert.deepEqual(f.calls.updates, []);
  assert.equal(out.unmatched.length, 1);
});
