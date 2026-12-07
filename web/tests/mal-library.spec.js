import { test, expect } from "@playwright/test";

// The Library as one whole library: every series on the reader's
// MyAnimeList list, read on a device or not, with its progress. Mocked at
// the HTTP boundary (Supabase REST and the site's own /api/mal-progress),
// fully offline, as in ui.spec.js.

const SESSION = {
  access_token: "test-access-token",
  refresh_token: "test-refresh-token",
  expires_in: 3600,
  user: { email: "reader@example.com" },
};

const now = Date.now();
const ROWS = [
  { chapter_key: "Harbor Lights/Chapter 9.cbz", current_page: 12, total_pages: 20, updated_at: new Date(now - 4 * 3600e3).toISOString() },
  { chapter_key: "Paper Comet/Chapter 2.cbz", current_page: 3, total_pages: 18, updated_at: new Date(now - 30 * 3600e3).toISOString() },
];

const PAGE = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='10' height='14'/%3E";

const MAL = {
  linked: true,
  username: "sample",
  entries: [
    // On a device (Harbor Lights is read here, by title).
    { mal_id: 1, title: "Harbor Lights", chapters_read: 8, status: "reading", score: 0, num_chapters: 30, cover_url: null },
    // Not read on a device.
    { mal_id: 3, title: "Tidewater Saga", chapters_read: 12, status: "reading", score: 0, num_chapters: 40, cover_url: null },
    { mal_id: 4, title: "Cinder Road", chapters_read: 57, status: "reading", score: 0, num_chapters: 0, cover_url: null },
    { mal_id: 6, title: "Second Spring", chapters_read: 0, status: "plan_to_read", score: 0, num_chapters: 18, cover_url: null },
    { mal_id: 5, title: "Moth and Lantern", chapters_read: 3, status: "on_hold", score: 0, num_chapters: 24, cover_url: null },
    { mal_id: 7, title: "The Long Winter Garden", chapters_read: 31, status: "completed", score: 0, num_chapters: 31, cover_url: null },
    // Dropped stays out of the Library.
    { mal_id: 8, title: "Left Behind", chapters_read: 2, status: "dropped", score: 0, num_chapters: 10, cover_url: null },
  ],
  // The reader said Paper Comet isn't on MAL.
  matches: [{ series: "Paper Comet", mal_id: null, source: "user", confidence: 1 }],
  // A device downloaded Tidewater Saga once (folder name differs from MAL's).
  origins: [
    { series: "Tidewater", mal_id: 3, source_id: "s", source_name: "Fixture Source", manga_id: "m3", manga_title: "Tidewater", cover_url: null },
  ],
};

// Two chapters a device shared for Tidewater Saga (its folder is "Tidewater").
const PAGES = [
  { chapter_key: "Tidewater/Chapter 12.cbz", page_urls: [PAGE, PAGE] },
  { chapter_key: "Tidewater/Chapter 11.cbz", page_urls: [PAGE] },
];

async function signIn(page, { rows = ROWS, mal = MAL, malStatus = 200 } = {}) {
  await page.route(/\/api\/mal\?path=/, (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: '{"data":[]}' })
  );
  await page.route(/\/api\/mal-progress/, (route) =>
    route.fulfill({ status: malStatus, contentType: "application/json", body: JSON.stringify(mal) })
  );
  for (const table of ["send_queue", "book_catalogs", "book_places"]) {
    await page.route(`**/rest/v1/${table}**`, (route) =>
      route.fulfill({ status: 200, contentType: "application/json", body: "[]" })
    );
  }
  await page.route("**/storage/v1/object/**", (route) => route.fulfill({ status: 404, body: "" }));
  await page.route("**/rest/v1/chapter_pages**", (route) => {
    const key = new URL(route.request().url()).searchParams.get("chapter_key");
    const rows = key ? PAGES.filter((p) => `eq.${p.chapter_key}` === key) : PAGES;
    return route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(rows) });
  });
  await page.route("**/rest/v1/reading_progress**", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(rows) })
  );
  await page.route("**/auth/v1/**", (route) =>
    route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify(SESSION) })
  );
  await page.goto("/");
  await page.locator("input[type=email]").fill("reader@example.com");
  await page.locator("input[type=password]").fill("password123");
  await page.getByTestId("signin").click();
  await page.getByTestId("tab-library").click();
}

test.use({ viewport: { width: 430, height: 932 } });

test("the Library lists the whole MAL list with each series' progress", async ({ page }) => {
  await signIn(page);
  await page.getByTestId("view-list").click();
  const items = page.getByTestId("mal-item");
  // Status order (reading, on hold, plan to read, completed), then title;
  // no dropped entry, and nothing read on a device listed twice.
  await expect(items).toHaveCount(5);
  await expect(items.nth(0)).toContainText("Cinder Road");
  await expect(items.nth(1)).toContainText("Tidewater Saga");
  await expect(items.nth(2)).toContainText("Moth and Lantern");
  await expect(items.nth(3)).toContainText("Second Spring");
  await expect(items.nth(4)).toContainText("The Long Winter Garden");
  await expect(page.getByTestId("mal-shelf")).not.toContainText("Left Behind");
  await expect(page.getByTestId("mal-shelf")).not.toContainText("Harbor Lights");
  // Status, chapters read of total, a bar as wide as that share.
  const tide = items.nth(1);
  await expect(tide).toContainText("MAL · Reading");
  await expect(tide.getByTestId("mal-count")).toHaveText("Ch 12 of 40");
  await expect(tide).toContainText("next: Chapter 13");
  await expect(tide).toContainText("2 chapters to read");
  const width = await tide.locator('[data-testid="mal-bar"] > i').evaluate((el) => el.style.width);
  expect(width).toBe("30%");
  // Still running on MAL: no total, an empty bar.
  await expect(items.nth(0).getByTestId("mal-count")).toHaveText("Ch 57");
  await expect(items.nth(0)).toContainText("not on a device");
  // A series read here carries MAL's count on its own row.
  const harbor = page.getByTestId("item").filter({ hasText: "Harbor Lights" });
  await expect(harbor.getByTestId("mal-progress")).toHaveText("MAL · Ch 8 of 30");
  // Paper Comet is "not on MyAnimeList" by the reader's pick: no chip.
  await expect(page.getByTestId("item").filter({ hasText: "Paper Comet" }).getByTestId("mal-progress")).toHaveCount(0);
  await expect(page.getByTestId("manga-count")).toHaveText("2 · 5 more on MAL");
});

test("tapping a MAL series shows its progress and opens a shared chapter", async ({ page }) => {
  await signIn(page);
  await page.getByTestId("view-list").click();
  await page.getByTestId("mal-item").filter({ hasText: "Tidewater Saga" }).click();
  const sheet = page.getByTestId("mal-sheet");
  await expect(sheet).toBeVisible();
  await expect(sheet.getByTestId("mal-sheet-count")).toHaveText("Ch 12 of 40");
  await expect(sheet).toContainText("last from Fixture Source");
  await expect(sheet).toContainText("To get chapter 13");
  // The chapters a device shared, in reading order.
  const chapters = sheet.getByTestId("mal-chapter");
  await expect(chapters).toHaveCount(2);
  await expect(chapters.nth(0)).toContainText("Chapter 11");
  await chapters.nth(1).click();
  await expect(page.getByTestId("reader")).toBeVisible();
  await expect(page.getByTestId("reader-count")).toHaveText("1 / 2");
});

test("a MAL series nothing shared offers no chapters, only its details", async ({ page }) => {
  await signIn(page);
  await page.getByTestId("view-list").click();
  await page.getByTestId("mal-item").filter({ hasText: "Second Spring" }).click();
  const sheet = page.getByTestId("mal-sheet");
  await expect(sheet.getByTestId("mal-sheet-count")).toHaveText("Ch 0 of 18");
  await expect(sheet.getByTestId("mal-chapter")).toHaveCount(0);
  await expect(sheet.getByTestId("mal-sheet-digest")).toBeVisible();
  await sheet.getByTestId("sheet-cancel").click();
  await expect(sheet).toHaveCount(0);
});

test("the cover shelf has a cell for every MAL series too", async ({ page }) => {
  await signIn(page);
  await page.getByTestId("view-grid").click();
  await expect(page.getByTestId("tile")).toHaveCount(2);
  const cells = page.getByTestId("mal-tile");
  await expect(cells).toHaveCount(5);
  await expect(cells.nth(1)).toContainText("MAL · Ch 12 of 40");
  await cells.nth(1).click();
  await expect(page.getByTestId("mal-sheet")).toContainText("Tidewater Saga");
});

test("with nothing read yet, the Library is the MAL list, not the empty state", async ({ page }) => {
  await signIn(page, { rows: [] });
  await expect(page.getByTestId("empty")).toHaveCount(0);
  await page.getByTestId("view-list").click();
  // Harbor Lights too: nothing of it has been read on a device here.
  await expect(page.getByTestId("mal-item")).toHaveCount(6);
});

test("an account without MyAnimeList shows only what was read", async ({ page }) => {
  await signIn(page, { mal: { error: "not-linked", linked: false }, malStatus: 409 });
  await page.getByTestId("view-list").click();
  await expect(page.getByTestId("item")).toHaveCount(2);
  await expect(page.getByTestId("mal-shelf")).toHaveCount(0);
  await expect(page.getByTestId("mal-item")).toHaveCount(0);
});
