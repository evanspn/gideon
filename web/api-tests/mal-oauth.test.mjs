// Function-level tests for the OAuth helper: verifier bounds, response
// minimization, and the per-instance rate limit. Run: npm run test:api
import { test, beforeEach } from "node:test";
import assert from "node:assert/strict";
import handler from "../../api/mal-oauth.js";
import { fakeBackend, as } from "./fake-backend.mjs";

process.env.MAL_CLIENT_ID = "cid-test";
process.env.MAL_CLIENT_SECRET = "secret-test";

let upstreamBodies;
beforeEach(() => {
  upstreamBodies = [];
  globalThis.fetch = async (url, init) => {
    upstreamBodies.push(String(init?.body ?? ""));
    return new Response(
      JSON.stringify({ access_token: "AT", refresh_token: "RT", expires_in: 1, extra: "never-forward" }),
      { status: 200 }
    );
  };
});

let ipCounter = 0;
function run(req) {
  const res = {
    headers: {},
    statusCode: 200,
    body: null,
    setHeader(k, v) {
      this.headers[k.toLowerCase()] = v;
    },
    status(c) {
      this.statusCode = c;
      return this;
    },
    json(b) {
      this.body = b;
      return this;
    },
  };
  return handler(
    {
      method: "POST",
      headers: { "x-forwarded-for": req.ip || `10.0.0.${++ipCounter}`, ...(req.headers || {}) },
      query: {},
      body: undefined,
      ...req,
    },
    res
  ).then(() => res);
}

test("config exposes the client id and nothing else", async () => {
  const res = await run({ method: "GET", query: { action: "config" } });
  assert.deepEqual(Object.keys(res.body).sort(), ["client_id", "redirect_uri"]);
});

test("verifier outside RFC 7636 bounds is refused", async () => {
  const res = await run({ query: { action: "token" }, body: { code: "c", verifier: "short" } });
  assert.equal(res.statusCode, 400);
  assert.equal(upstreamBodies.length, 0);
});

test("an exchange needs a gideon session, and spends no code without one", async () => {
  const res = await run({ query: { action: "token" }, body: { code: "good-code", verifier: "v".repeat(60) } });
  assert.equal(res.statusCode, 401);
  assert.equal(upstreamBodies.length, 0);
});

test("a valid exchange stores the connection server-side and returns no tokens", async () => {
  const b = fakeBackend();
  const res = await run({
    query: { action: "token" },
    headers: as("jwt-alice"),
    body: { code: "good-code", verifier: "v".repeat(60) },
  });
  assert.equal(res.statusCode, 200);
  assert.deepEqual(res.body, { linked: true, username: "mal-alice" });
  const exchange = b.calls.find((c) => c.url.includes("/oauth2/token"));
  assert.match(exchange.init.body.toString(), /client_secret=secret-test/);
  assert.match(exchange.init.body.toString(), /code_verifier=v{60}/);
  assert.ok(b.links.get("user-alice").sealed.startsWith("v1."));
});

test("there is no browser refresh action any more", async () => {
  const res = await run({ query: { action: "refresh" }, body: { refresh_token: "r" } });
  assert.equal(res.statusCode, 400);
});

test("the same source is rate limited after a burst", async () => {
  let last;
  for (let i = 0; i < 11; i++) {
    last = await run({
      ip: "10.9.9.9",
      query: { action: "token" },
      body: { code: "c", verifier: "short" },
    });
  }
  assert.equal(last.statusCode, 429);
});
