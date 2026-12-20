import { test, expect } from "@playwright/test";
import { readFileSync } from "node:fs";

// The app's design system on the web: the shell at its three widths, both
// themes, the Appearance control, control sizes, and the wide-screen
// library inspector. Mocked at the Supabase HTTP boundary like the rest.

const SESSION = {
  access_token: "test-access-token",
  refresh_token: "test-refresh-token",
  expires_in: 3600,
  user: { email: "reader@example.com" },
};
const ROWS = [
  { chapter_key: "One Piece/vol3.cbz", current_page: 10, total_pages: 20, updated_at: new Date(Date.now() - 3600e3).toISOString() },
  { chapter_key: "Naruto/vol1.cbz", current_page: 4, total_pages: 18, updated_at: new Date(Date.now() - 2 * 86400e3).toISOString() },
];
const PAGES = ["https://cdn.test/p1.png", "https://cdn.test/p2.png"];

async function mockAll(page) {
  const json = (body) => ({ status: 200, contentType: "application/json", body: JSON.stringify(body) });
  await page.route(/\/api\/mal\?path=/, (r) => r.fulfill(json({ data: [] })));
  await page.route("**/auth/v1/**", (r) => r.fulfill(json(SESSION)));
  await page.route("**/rest/v1/reading_progress**", (r) => r.fulfill(json(ROWS)));
  await page.route("**/rest/v1/send_queue**", (r) => r.fulfill(json([])));
  await page.route("**/rest/v1/book_catalogs**", (r) => r.fulfill(json([])));
  await page.route("**/rest/v1/book_places**", (r) => r.fulfill(json([])));
  await page.route("**/rest/v1/mal_connections**", (r) => r.fulfill(json([])));
  await page.route("**/rest/v1/chapter_pages**", (r) => r.fulfill(json([{ page_urls: PAGES }])));
  await page.route("**/storage/v1/object/**", (r) => r.fulfill({ status: 404, body: "" }));
}

async function signIn(page) {
  await mockAll(page);
  await page.goto("/");
  await page.locator("input[type=email]").fill("reader@example.com");
  await page.locator("input[type=password]").fill("password123");
  await page.getByTestId("signin").click();
  await expect(page.getByTestId("calendar")).toBeVisible();
}

const bg = (page) => page.evaluate(() => getComputedStyle(document.body).backgroundColor);

// --- shell breakpoints -------------------------------------------------------

test("≥980px: the full sidebar, no bottom nav", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await signIn(page);
  const sb = page.locator("nav.sb");
  await expect(sb).toBeVisible();
  expect((await sb.boundingBox()).width).toBe(210);
  await expect(page.getByTestId("side-stats")).toContainText("Stats");
  await expect(page.locator("nav.navbar")).toBeHidden();
  await expect(page.getByTestId("account")).toBeHidden();
  // The sidebar navigates, and its Kobo entries land on their place on Stats.
  await page.getByTestId("side-send").click();
  await expect(page.locator("#send")).toBeInViewport();
  await expect(page.getByTestId("side-send")).toHaveClass(/on/);
  await page.getByTestId("side-library").click();
  await expect(page.getByRole("heading", { name: "Library" })).toBeVisible();
});

test("the sidebar collapses to the icon rail and stays collapsed", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await signIn(page);
  await page.locator("#sb-toggle").click();
  await expect(page.locator(".shell")).toHaveClass(/rail/);
  expect((await page.locator("nav.sb").boundingBox()).width).toBe(56);
  await page.getByTestId("side-stats").click();
  expect((await page.locator("nav.sb").boundingBox()).width).toBe(56);
});

test("640–979px: the icon rail", async ({ page }) => {
  await page.setViewportSize({ width: 800, height: 900 });
  await signIn(page);
  const sb = page.locator("nav.sb");
  await expect(sb).toBeVisible();
  expect((await sb.boundingBox()).width).toBe(56);
  await expect(page.getByTestId("side-stats").locator(".lb")).toBeHidden();
  await expect(page.locator("nav.navbar")).toBeHidden();
});

test("<640px: top bar plus the bottom nav, no sidebar", async ({ page }) => {
  await page.setViewportSize({ width: 430, height: 932 });
  await signIn(page);
  await expect(page.locator("nav.sb")).toBeHidden();
  await expect(page.locator("nav.navbar")).toBeVisible();
  await expect(page.getByTestId("tab-today")).toHaveClass(/on/);
  for (const t of ["today", "stats", "library", "discover"]) {
    const box = await page.getByTestId(`tab-${t}`).boundingBox();
    expect(box.height).toBeGreaterThanOrEqual(44); // a thumb-sized target
  }
  expect((await page.getByTestId("account").boundingBox()).height).toBeGreaterThanOrEqual(44);
});

// --- controls ----------------------------------------------------------------

test("sign-in fields are compact: 28px on a desktop, 36px with 16px text on a phone", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");
  const email = page.locator("#email");
  expect((await email.boundingBox()).height).toBe(28);
  await expect(email).toHaveAccessibleName("Email");
  await expect(page.locator("#password")).toHaveAccessibleName("Password");

  await page.setViewportSize({ width: 430, height: 932 });
  expect((await email.boundingBox()).height).toBe(36);
  expect(await email.evaluate((el) => getComputedStyle(el).fontSize)).toBe("16px");
});

test("keyboard focus is visible", async ({ page }) => {
  await page.goto("/");
  await page.locator("#email").focus();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Tab");
  const outline = await page.evaluate(() => getComputedStyle(document.activeElement).outlineStyle);
  expect(outline).toBe("solid");
});

// --- themes and the Appearance control --------------------------------------

test("System follows the OS: light", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await page.goto("/");
  expect(await bg(page)).toBe("rgb(255, 255, 255)");
});

test("System follows the OS: dark uses the desktop's dark palette", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto("/");
  expect(await bg(page)).toBe("rgb(28, 28, 30)");
});

test("Appearance persists across reloads, and System un-pins it", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await signIn(page);
  await page.getByTestId("account").click();
  await page.getByTestId("theme-dark").click();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  expect(await bg(page)).toBe("rgb(28, 28, 30)");

  await page.reload();
  await expect(page.locator("html")).toHaveAttribute("data-theme", "dark");
  expect(await bg(page)).toBe("rgb(28, 28, 30)");
  await page.getByTestId("account").click();
  await expect(page.getByTestId("theme-dark")).toHaveClass(/on/);

  await page.getByTestId("theme-system").click();
  await expect(page.locator("html")).not.toHaveAttribute("data-theme", /./);
  await page.reload();
  await expect(page.locator("html")).not.toHaveAttribute("data-theme", /./);
  expect(await bg(page)).toBe("rgb(255, 255, 255)");
});

test("the reset page wears the stored theme too", async ({ page }) => {
  await page.emulateMedia({ colorScheme: "light" });
  await page.addInitScript(() => localStorage.setItem("gideon.theme", "dark"));
  await page.goto("/reset.html");
  await expect(page.getByTestId("send-link")).toBeVisible();
  expect(await bg(page)).toBe("rgb(28, 28, 30)");
});

// --- the library inspector (≥1200px) ----------------------------------------

test("wide library: a click selects into the inspector, a double-click opens the reader", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.addInitScript(() => localStorage.setItem("gideon.libview", "list"));
  await signIn(page);
  await page.getByTestId("side-library").click();

  const insp = page.getByTestId("inspector");
  await expect(insp).toContainText("Select a title");
  const naruto = page.getByTestId("item").filter({ hasText: "Naruto" });
  await naruto.locator("summary").click();
  await expect(insp).toContainText("Naruto");
  await expect(page.getByTestId("item").filter({ hasText: "Naruto" })).toHaveClass(/sel/);
  await expect(page.getByTestId("reader")).toHaveCount(0); // selected, not opened

  // Enter on the selected row opens it.
  await page.getByTestId("item").filter({ hasText: "Naruto" }).locator("summary").press("Enter");
  await expect(page.getByTestId("reader-img")).toBeVisible();
  await expect(page.locator(".reader-title")).toContainText("Naruto");
  await page.getByTestId("reader-back").click();

  await page.getByTestId("side-library").click();
  await page.getByTestId("item").filter({ hasText: "One Piece" }).locator("summary").dblclick();
  await expect(page.locator(".reader-title")).toContainText("One Piece");
});

test("phones keep tap-to-expand in the list, and no inspector", async ({ page }) => {
  await page.setViewportSize({ width: 430, height: 932 });
  await page.addInitScript(() => localStorage.setItem("gideon.libview", "list"));
  await signIn(page);
  await page.getByTestId("tab-library").click();
  await expect(page.getByTestId("inspector")).toBeHidden();
  const card = page.getByTestId("item").first();
  await card.locator("summary").click();
  await expect(card.getByTestId("chapters")).toBeVisible();
});

// --- tokens ------------------------------------------------------------------

test("styles.css holds no raw colours: every colour is a token from tokens.css", () => {
  const css = readFileSync(new URL("../styles.css", import.meta.url), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
  // Only declaration values: strip selectors so an id like #add can't match.
  const values = [...css.matchAll(/:\s*([^;{}]+)[;}]/g)].map((m) => m[1]);
  const hex = values.filter((v) => /#[0-9a-fA-F]{3,8}\b/.test(v));
  const rgb = values.filter((v) => /\b(rgba?|hsla?)\(/.test(v));
  expect(hex, "raw hex colour in styles.css — add a token to tokens.css").toEqual([]);
  expect(rgb, "raw rgb()/hsl() colour in styles.css — add a token to tokens.css").toEqual([]);
});
