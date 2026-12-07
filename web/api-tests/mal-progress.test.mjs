// api/mal-progress.js: MyAnimeList-authoritative reading progress for every
// gideon device. Security boundaries (whose MAL connection a request can
// reach), the reconcile rules (MAL never lowered by a stale update), and the
// failure handling (401 refresh, 429 stop). Run: npm run test:api
import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import handler, { plan } from "../../api/mal-progress.js";
import { fakeBackend, runner, as } from "./fake-backend.mjs";

process.env.MAL_CLIENT_ID = "cid-test";
process.env.MAL_CLIENT_SECRET = "secret-test";

const run = runner(handler);
let b;

// Alice connects MAL account "mal-alice" (tokens at1/rt1) the legacy way:
// a browser hands over its tokens once.
async function linkAlice() {
  b.grant("mal-alice", "at1", "rt1");
  const res = await run({
    method: "POST",
    headers: as("jwt-alice"),
    query: { action: "link" },
    body: { access_token: "at1", refresh_token: "rt1", expires_in: 2678400, username: "alice" },
  });
  assert.equal(res.statusCode, 200);
}

const listOf = (acct) => b.lists.get(acct);
const malCalls = () => b.calls.filter((c) => c.url.includes("myanimelist.net"));

beforeEach(() => {
  b = fakeBackend();
});

// --- who can reach what ------------------------------------------------------

test("no session, or a bad one, is refused before MyAnimeList is touched", async () => {
  for (const headers of [{}, as("jwt-forged")]) {
    const res = await run({ headers });
    assert.equal(res.statusCode, 401);
  }
  assert.equal(malCalls().length, 0);
});

test("another user's JWT never reaches this user's MAL connection", async () => {
  await linkAlice();
  listOf("mal-alice").set(1, { num_chapters_read: 9, status: "reading", score: 0 });
  b.catalog.set(1, 0);

  // Bob has no connection of his own: he gets "not linked", not Alice's list.
  const read = await run({ headers: as("jwt-bob") });
  assert.equal(read.statusCode, 409);
  assert.equal(read.body.linked, false);
  assert.equal(read.body.entries, undefined);

  // Nor can a body claim to be Alice.
  const write = await run({
    method: "POST",
    headers: as("jwt-bob"),
    body: { user_id: "user-alice", updates: [{ mal_id: 1, chapters_read: 1, allow_decrease: true }] },
  });
  assert.equal(write.statusCode, 409);
  assert.equal(listOf("mal-alice").get(1).num_chapters_read, 9, "Alice's list untouched");

  // Alice's sealed tokens copied into Bob's row don't open for Bob.
  b.links.set("user-bob", { ...b.links.get("user-alice") });
  const stolen = await run({ headers: as("jwt-bob") });
  assert.equal(stolen.statusCode, 409);
});

test("tokens are stored sealed and never returned", async () => {
  await linkAlice();
  const row = b.links.get("user-alice");
  assert.ok(row.sealed.startsWith("v1."));
  assert.ok(!row.sealed.includes("at1") && !row.sealed.includes("rt1"));
  const res = await run({ headers: as("jwt-alice") });
  assert.equal(res.statusCode, 200);
  assert.ok(!/at1|rt1|at-|rt-/.test(JSON.stringify(res.body)));
  assert.equal(res.headers["cache-control"], "no-store");
});

// --- pull --------------------------------------------------------------------

test("pull returns the whole list across pages", async () => {
  await linkAlice();
  b.pageSize = 2;
  for (let id = 1; id <= 5; id++) {
    listOf("mal-alice").set(id, { num_chapters_read: id * 10, status: "reading", score: id });
  }
  const res = await run({ headers: as("jwt-alice") });
  assert.equal(res.statusCode, 200);
  assert.equal(res.body.linked, true);
  assert.equal(res.body.username, "alice");
  assert.deepEqual(
    res.body.entries.map((e) => [e.mal_id, e.chapters_read, e.score]),
    [[1, 10, 1], [2, 20, 2], [3, 30, 3], [4, 40, 4], [5, 50, 5]]
  );
});

// --- push: the reconcile rules ---------------------------------------------------

async function push(updates) {
  return run({ method: "POST", headers: as("jwt-alice"), body: { updates } });
}

test("a stale queued count never lowers MAL", async () => {
  await linkAlice();
  b.catalog.set(1, 0);
  listOf("mal-alice").set(1, { num_chapters_read: 9, status: "reading", score: 0 });
  const res = await push([{ mal_id: 1, chapters_read: 5 }]);
  assert.deepEqual(res.body.results, [{ mal_id: 1, outcome: "kept" }]);
  assert.equal(listOf("mal-alice").get(1).num_chapters_read, 9);
});

test("an explicit unread does lower MAL", async () => {
  await linkAlice();
  b.catalog.set(1, 0);
  listOf("mal-alice").set(1, { num_chapters_read: 9, status: "reading", score: 0 });
  const res = await push([{ mal_id: 1, chapters_read: 5, status: "reading", allow_decrease: true }]);
  assert.equal(res.body.results[0].outcome, "applied");
  assert.equal(listOf("mal-alice").get(1).num_chapters_read, 5);
});

test("progress is written, and reaching the final chapter completes it", async () => {
  await linkAlice();
  b.catalog.set(1, 0); // ongoing
  b.catalog.set(2, 3); // three chapters
  const res = await push([
    { mal_id: 1, chapters_read: 4 },
    { mal_id: 2, chapters_read: 3 },
  ]);
  assert.deepEqual(res.body.results.map((r) => r.outcome), ["applied", "applied"]);
  assert.deepEqual(listOf("mal-alice").get(1), { score: 0, num_chapters_read: 4, status: "reading" });
  assert.equal(listOf("mal-alice").get(2).status, "completed");
});

test("plan keeps completed, and only says completed at the last chapter", () => {
  assert.deepEqual(plan({ chapters_read: 2, status: null }, { num_chapters: 3 }), {
    num_chapters_read: 2,
    status: "reading",
  });
  assert.equal(plan({ chapters_read: 3, status: null }, { num_chapters: 3 }).status, "completed");
  const done = { num_chapters: 0, my_list_status: { num_chapters_read: 50, status: "completed" } };
  assert.equal(plan({ chapters_read: 50, status: null }, done), null, "nothing to write");
});

test("unknown ids and malformed updates fail without retry; the rest go through", async () => {
  await linkAlice();
  b.catalog.set(1, 0);
  const res = await push([
    { mal_id: 404404, chapters_read: 1 },
    { mal_id: "x", chapters_read: 1 },
    { mal_id: 1, chapters_read: 1, status: "evil" },
    { mal_id: 1, chapters_read: 2 },
  ]);
  assert.deepEqual(
    res.body.results.map((r) => [r.outcome, r.retryable]),
    [["failed", false], ["failed", false], ["failed", false], ["applied", undefined]]
  );
});

// --- failures ------------------------------------------------------------------------

test("a 401 from MyAnimeList refreshes the stored token once and retries", async () => {
  await linkAlice();
  b.catalog.set(1, 0);
  b.malAccess.delete("at1"); // MAL revoked the access token; rt1 still good
  const res = await push([{ mal_id: 1, chapters_read: 3 }]);
  assert.equal(res.body.results[0].outcome, "applied");
  assert.equal(listOf("mal-alice").get(1).num_chapters_read, 3);
  const tokenCalls = b.calls.filter((c) => c.url.includes("/oauth2/token"));
  assert.equal(tokenCalls.length, 1, "one refresh for the whole request");
  // The rotated pair was stored (rt1 is spent).
  const again = await run({ headers: as("jwt-alice") });
  assert.equal(again.statusCode, 200);
});

test("a refused refresh means not linked, so the device stops asking", async () => {
  await linkAlice();
  b.malAccess.delete("at1");
  b.malRefresh.delete("rt1");
  const res = await run({ headers: as("jwt-alice") });
  assert.equal(res.statusCode, 409);
  assert.equal(res.body.linked, false);
});

test("a 429 stops the batch: what's done is acknowledged, the rest stays queued", async () => {
  await linkAlice();
  b.catalog.set(1, 0);
  b.catalog.set(2, 0);
  b.catalog.set(3, 0);
  const first = await push([{ mal_id: 1, chapters_read: 1 }]);
  assert.equal(first.body.results[0].outcome, "applied");
  b.rateLimitNext = 1;
  const res = await push([
    { mal_id: 2, chapters_read: 1 },
    { mal_id: 3, chapters_read: 1 },
  ]);
  assert.deepEqual(res.body.results, [
    { mal_id: 2, outcome: "failed", retryable: true },
    { mal_id: 3, outcome: "failed", retryable: true },
  ]);
  assert.ok(!listOf("mal-alice").has(3), "no write attempted after the 429");
  b.rateLimitNext = 1;
  const pull = await run({ headers: as("jwt-alice") });
  assert.equal(pull.statusCode, 429);
  assert.equal(pull.headers["retry-after"], "120");
});

test("disconnect removes only the caller's own link", async () => {
  await linkAlice();
  b.grant("mal-bob", "atb", "rtb");
  await run({
    method: "POST",
    headers: as("jwt-bob"),
    query: { action: "link" },
    body: { access_token: "atb", refresh_token: "rtb", expires_in: 100000 },
  });
  const res = await run({ method: "DELETE", headers: as("jwt-bob") });
  assert.equal(res.statusCode, 200);
  assert.ok(!b.links.has("user-bob"));
  assert.ok(b.links.has("user-alice"));
});

// --- series → MAL matches for devices ---------------------------------------------

test("GET returns the caller's series matches, and only the caller's", async () => {
  await linkAlice();
  b.matches.set("user-alice", [
    { series_key: "Parasyte", mal_id: 401, title: "Kiseijuu", confidence: 1, source: "auto" },
    { series_key: "Odd Doujin", mal_id: null, title: null, confidence: null, source: "user" },
  ]);
  b.matches.set("user-bob", [{ series_key: "Bob's", mal_id: 7, title: "x", confidence: 0.95, source: "auto" }]);

  const res = await run({ headers: as("jwt-alice") });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(res.body.matches, [
    { series: "Parasyte", mal_id: 401, source: "auto", confidence: 1 },
    { series: "Odd Doujin", mal_id: null, source: "user", confidence: null },
  ]);
  // The read went out with Alice's own JWT, so RLS scoped it.
  const read = b.calls.find((c) => c.url.includes("/rest/v1/mal_matches"));
  assert.equal(read.init.headers.Authorization, "Bearer jwt-alice");

  // Bob, linked to his own MAL account, sees his matches, never Alice's.
  b.grant("mal-bob", "atb", "rtb");
  await run({
    method: "POST",
    headers: as("jwt-bob"),
    query: { action: "link" },
    body: { access_token: "atb", refresh_token: "rtb", expires_in: 2678400 },
  });
  const bob = await run({ headers: as("jwt-bob") });
  assert.equal(bob.statusCode, 200);
  assert.deepEqual(bob.body.matches.map((m) => m.series), ["Bob's"]);
  assert.ok(!JSON.stringify(bob.body).includes("Parasyte"));
});

test("a failed matches read returns matches: [] and still pulls the list", async () => {
  await linkAlice();
  listOf("mal-alice").set(1, { num_chapters_read: 3, status: "reading", score: 0 });
  b.matchesDown = true;
  const res = await run({ headers: as("jwt-alice") });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(res.body.matches, []);
  assert.equal(res.body.entries.length, 1);
});

// --- the whole list for every device's Library --------------------------------

test("GET carries chapter totals, covers and the caller's series origins only", async () => {
  await linkAlice();
  listOf("mal-alice").set(10, { num_chapters_read: 12, status: "reading", score: 0 });
  listOf("mal-alice").set(11, { num_chapters_read: 0, status: "plan_to_read", score: 0 });
  b.catalog.set(10, 40);
  b.origins.set("user-alice", [
    { series_key: "Ten", mal_id: 10, source_id: "src", source_name: "Src", manga_id: "m10", manga_title: "Ten", cover_url: null },
    { series_key: "", source_id: "src", manga_id: "bad" },
  ]);
  b.origins.set("user-bob", [{ series_key: "Bob's", mal_id: 7, source_id: "s", manga_id: "m" }]);
  const res = await run({ headers: as("jwt-alice") });
  assert.equal(res.statusCode, 200);
  const ten = res.body.entries.find((e) => e.mal_id === 10);
  assert.equal(ten.num_chapters, 40);
  assert.equal(ten.cover_url, "https://cdn.myanimelist.net/images/manga/10.jpg");
  assert.equal(res.body.entries.find((e) => e.mal_id === 11).num_chapters, 0, "ongoing");
  assert.deepEqual(res.body.origins, [
    { series: "Ten", mal_id: 10, source_id: "src", source_name: "Src", manga_id: "m10", manga_title: "Ten", cover_url: null },
  ]);
  const read = b.calls.find((c) => c.url.includes("/rest/v1/series_origins"));
  assert.equal(read.init.headers.Authorization, "Bearer jwt-alice");
  const list = malCalls().find((c) => c.url.includes("mangalist"));
  assert.ok(list.url.includes("num_chapters"), "asks MAL for chapter totals");
});

test("GET carries MAL's English title and synonyms for the source search", async () => {
  await linkAlice();
  listOf("mal-alice").set(10, { num_chapters_read: 12, status: "reading", score: 0 });
  listOf("mal-alice").set(11, { num_chapters_read: 0, status: "reading", score: 0 });
  b.altTitles.set(10, { en: "Tide Saga", ja: "\u6f6e", synonyms: ["Tidewater", "tide saga", "", "Manga 10"] });
  const res = await run({ headers: as("jwt-alice") });
  assert.equal(res.statusCode, 200);
  // English first, then synonyms; no Japanese, no blanks, no repeats, never the main title.
  assert.deepEqual(res.body.entries.find((e) => e.mal_id === 10).alt_titles, ["Tide Saga", "Tidewater"]);
  assert.deepEqual(res.body.entries.find((e) => e.mal_id === 11).alt_titles, []);
  const list = malCalls().find((c) => c.url.includes("mangalist"));
  assert.ok(list.url.includes("alternative_titles"), "asks MAL for the other titles");
});
