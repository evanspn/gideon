import { test, expect } from "@playwright/test";

// Password reset (web/reset.html): Supabase's recovery flow, mocked at the
// HTTP boundary like the rest of the suite.

const json = (status, body) => ({ status, contentType: "application/json", body: JSON.stringify(body) });

test("sign-in links to the reset page", async ({ page }) => {
  await page.goto("/");
  await page.getByTestId("forgot").click();
  await expect(page).toHaveURL(/\/reset\.html$/);
  await expect(page.getByTestId("send-link")).toBeVisible();
});

test("request: same answer whether or not the account exists", async ({ page }) => {
  // 200 (no account / sent), 400 (not-authorized sender), 429 (per-address
  // cooldown), 500 (SMTP failure): all must look identical to the visitor.
  for (const status of [200, 400, 429, 500]) {
    await page.unroute("**/auth/v1/recover**");
    let sent = null;
    await page.route("**/auth/v1/recover**", (route) => {
      sent = route.request();
      return route.fulfill(json(status, status === 200 ? {} : { msg: "x", error_code: "x" }));
    });
    await page.goto("/reset.html");
    await page.locator("#email").fill("someone@example.com");
    await page.getByTestId("send-link").click();
    await expect(page.getByTestId("sent")).toContainText("If there's a gideon account for someone@example.com");
    expect(JSON.parse(sent.postData())).toEqual({ email: "someone@example.com" });
    expect(new URL(sent.url()).searchParams.get("redirect_to")).toMatch(/\/reset\.html$/);
  }
});

test("request: a network failure is reported, not faked as sent", async ({ page }) => {
  await page.route("**/auth/v1/recover**", (route) => route.abort("internetdisconnected"));
  await page.goto("/reset.html");
  await page.locator("#email").fill("someone@example.com");
  await page.getByTestId("send-link").click();
  await expect(page.getByTestId("note")).toContainText("Couldn't reach the server");
  await expect(page.getByTestId("sent")).toHaveCount(0);
});

test("request: rejects a malformed email locally", async ({ page }) => {
  let called = false;
  await page.route("**/auth/v1/recover**", (route) => ((called = true), route.fulfill(json(200, {}))));
  await page.goto("/reset.html");
  await page.locator("#email").fill("not-an-email");
  await page.getByTestId("send-link").click();
  await expect(page.getByTestId("note")).toContainText("valid email");
  expect(called).toBe(false);
});

test("expired or used link shows the expired state", async ({ page }) => {
  await page.goto("/reset.html#error=access_denied&error_code=otp_expired&error_description=Email+link+is+invalid+or+has+expired");
  await expect(page.getByTestId("expired")).toBeVisible();
  expect(new URL(page.url()).hash).toBe("");
  await page.getByTestId("new-link").click();
  await expect(page.getByTestId("send-link")).toBeVisible();
});

test("a recovery token Supabase rejects shows the expired state", async ({ page }) => {
  await page.route("**/auth/v1/user", (route) => route.fulfill(json(401, { msg: "invalid JWT" })));
  await page.goto("/reset.html#access_token=dead&refresh_token=r&type=recovery&expires_in=3600");
  await expect(page.getByTestId("expired")).toBeVisible();
});

test("set a new password: validation, save, global sign-out", async ({ page }) => {
  const calls = [];
  await page.route("**/auth/v1/user", (route) => {
    const r = route.request();
    calls.push({ method: r.method(), auth: r.headers().authorization, body: r.postData() });
    return route.fulfill(json(200, { email: "reader@example.com" }));
  });
  let logout = null;
  await page.route("**/auth/v1/logout**", (route) => ((logout = route.request()), route.fulfill({ status: 204 })));
  await page.addInitScript(() => localStorage.setItem("gideon.session", JSON.stringify({ access_token: "old" })));
  await page.goto("/reset.html#access_token=rec-at&refresh_token=rec-rt&type=recovery&expires_in=3600");

  await expect(page.getByTestId("save-password")).toBeVisible();
  await expect(page.locator("#for-email")).toHaveText("reader@example.com");
  expect(new URL(page.url()).hash).toBe("");

  await page.locator("#pw1").fill("abc");
  await page.locator("#pw2").fill("abc");
  await page.getByTestId("save-password").click();
  await expect(page.getByTestId("note")).toContainText("at least 6");

  await page.locator("#pw1").fill("correct horse");
  await page.locator("#pw2").fill("correct hose");
  await page.getByTestId("save-password").click();
  await expect(page.getByTestId("note")).toContainText("don't match");
  expect(calls.filter((c) => c.method === "PUT")).toHaveLength(0);

  await page.locator("#pw2").fill("correct horse");
  await page.getByTestId("save-password").click();
  await expect(page.getByTestId("done")).toBeVisible();
  const put = calls.find((c) => c.method === "PUT");
  expect(put.auth).toBe("Bearer rec-at");
  expect(JSON.parse(put.body)).toEqual({ password: "correct horse" });
  expect(new URL(logout.url()).searchParams.get("scope")).toBe("global");
  expect(await page.evaluate(() => localStorage.getItem("gideon.session"))).toBeNull();
});

test("set a new password: weak password message from Supabase is shown", async ({ page }) => {
  await page.route("**/auth/v1/user", (route) =>
    route.request().method() === "PUT"
      ? route.fulfill(json(422, { error_code: "weak_password", msg: "Password should contain at least one digit." }))
      : route.fulfill(json(200, { email: "reader@example.com" }))
  );
  await page.goto("/reset.html#access_token=rec-at&type=recovery");
  await page.locator("#pw1").fill("abcdefgh");
  await page.locator("#pw2").fill("abcdefgh");
  await page.getByTestId("save-password").click();
  await expect(page.getByTestId("note")).toContainText("at least one digit");
  await expect(page.getByTestId("save-password")).toBeEnabled();
});

test("set a new password: network failure keeps the form", async ({ page }) => {
  await page.route("**/auth/v1/user", (route) =>
    route.request().method() === "PUT" ? route.abort("internetdisconnected") : route.fulfill(json(200, { email: "a@b.c" }))
  );
  await page.goto("/reset.html#access_token=rec-at&type=recovery");
  await page.locator("#pw1").fill("abcdefgh");
  await page.locator("#pw2").fill("abcdefgh");
  await page.getByTestId("save-password").click();
  await expect(page.getByTestId("note")).toContainText("Couldn't reach the server");
  await expect(page.getByTestId("save-password")).toBeEnabled();
});
