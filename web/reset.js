// gideon web — reset a forgotten password (served at /reset).
//
// Supabase Auth's built-in recovery flow, over plain fetch like app.js:
//
//   1. No link in the URL: ask for an email and POST /auth/v1/recover with
//      redirect_to=<this page>. The answer is the SAME whether or not an
//      account exists (no user enumeration): every HTTP response shows "if an
//      account exists, a link is on its way". Only a network failure (fetch
//      throwing) is reported as an error.
//   2. The emailed link lands back here with #access_token=…&type=recovery
//      (or #error_code=otp_expired… when the link is stale or already used).
//      The tokens are scrubbed from the address bar immediately and kept in
//      memory only, never in localStorage. The new password is set with
//      PUT /auth/v1/user, then every session for the account is revoked
//      (POST /auth/v1/logout?scope=global), so anyone holding the old
//      password's sessions (a lost device, an attacker) is signed out too.
//
// Never log tokens or passwords from here.

const SUPABASE_URL = "https://sqlkceqkdtmejhdoycsr.supabase.co";
const SUPABASE_ANON_KEY =
  "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJpc3MiOiJzdXBhYmFzZSIsInJlZiI6InNxbGtjZXFrZHRtZWpoZG95Y3NyIiwicm9sZSI6ImFub24iLCJpYXQiOjE3ODMyOTE5MDAsImV4cCI6MjA5ODg2NzkwMH0.K8kXfcIihjw0Mz5qm1hW7nXHcymhN-yMLrV6CaLU1eo";
const SESSION_KEY = "gideon.session";
// Same floor as the sign-in form (minlength=6) and Supabase's default. A
// stricter project setting is still enforced server-side and its message shown.
const MIN_PASSWORD = 6;

document.documentElement.dataset.theme = localStorage.getItem("gideon.theme") || "dark";

const card = document.getElementById("reset");

function el(html) {
  card.innerHTML = html;
}
function note(text, ok = false) {
  const n = document.getElementById("note");
  n.className = ok ? "note ok" : "note";
  n.textContent = text;
}

// --- 1. request a link ------------------------------------------------------

function renderRequest(message = "") {
  el(`
    <h1>Forgot your password?</h1>
    <p>Enter the email you use for gideon sync. If there's an account for it, we'll email you a link to set a new password.</p>
    <form id="request" novalidate>
      <div class="stack">
        <input type="email" id="email" placeholder="you@example.com" autocomplete="email" required />
      </div>
      <div class="field actions">
        <button class="primary" type="submit" data-testid="send-link">Send reset link</button>
        <a class="ghost-link" href="./">Back to sign in</a>
      </div>
    </form>
    <div class="note" id="note" data-testid="note"></div>`);
  if (message) note(message);
  const form = document.getElementById("request");
  const emailEl = document.getElementById("email");
  const button = form.querySelector("button");
  emailEl.focus();
  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const email = emailEl.value.trim();
    if (!email || !emailEl.checkValidity()) {
      note("Enter a valid email address.");
      return;
    }
    button.disabled = true;
    note("Sending…");
    let res;
    try {
      const redirect = `${location.origin}${location.pathname}`;
      res = await fetch(`${SUPABASE_URL}/auth/v1/recover?redirect_to=${encodeURIComponent(redirect)}`, {
        method: "POST",
        headers: { apikey: SUPABASE_ANON_KEY, "Content-Type": "application/json" },
        body: JSON.stringify({ email }),
      });
    } catch {
      button.disabled = false;
      note("Couldn't reach the server. Check your connection and try again.");
      return;
    }
    // Every HTTP answer gets the same response, so this page never reveals
    // whether an address has an account. That includes 429: Supabase's
    // per-address cooldown and its email-send limit only trip for addresses
    // that exist, and 5xx (SMTP send failure) likewise only for real users.
    void res;
    renderSent(email);
  });
}

function renderSent(email) {
  el(`
    <h1>Check your email</h1>
    <p data-testid="sent">If there's a gideon account for <b id="sent-email"></b>, a link to reset its password is on its way. The link works once. Check your spam folder if it doesn't arrive in a few minutes.</p>
    <div class="field actions">
      <button class="ghost" type="button" id="again" data-testid="again">Use a different email</button>
      <a class="ghost-link" href="./">Back to sign in</a>
    </div>`);
  document.getElementById("sent-email").textContent = email;
  document.getElementById("again").addEventListener("click", () => renderRequest());
}

// --- 2. set a new password --------------------------------------------------

function renderExpired() {
  el(`
    <h1>This link has expired</h1>
    <p data-testid="expired">Reset links work once and only for a short time. Request a new one and use the newest email.</p>
    <div class="field actions">
      <button class="primary" type="button" id="new-link" data-testid="new-link">Send a new link</button>
      <a class="ghost-link" href="./">Back to sign in</a>
    </div>`);
  document.getElementById("new-link").addEventListener("click", () => renderRequest());
}

function renderNewPassword(accessToken, email) {
  el(`
    <h1>Set a new password</h1>
    <p>For <b id="for-email"></b>. You'll use it here and on your Kobo.</p>
    <form id="setpw" novalidate>
      <div class="stack">
        <input type="password" id="pw1" placeholder="new password" autocomplete="new-password" required minlength="${MIN_PASSWORD}" />
        <input type="password" id="pw2" placeholder="repeat new password" autocomplete="new-password" required minlength="${MIN_PASSWORD}" />
      </div>
      <div class="field actions">
        <button class="primary" type="submit" data-testid="save-password">Save password</button>
      </div>
    </form>
    <div class="note" id="note" data-testid="note">At least ${MIN_PASSWORD} characters.</div>`);
  document.getElementById("for-email").textContent = email || "your account";
  const form = document.getElementById("setpw");
  const button = form.querySelector("button");
  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    const pw1 = document.getElementById("pw1").value;
    const pw2 = document.getElementById("pw2").value;
    if (pw1.length < MIN_PASSWORD) return note(`Use at least ${MIN_PASSWORD} characters.`);
    if (pw1 !== pw2) return note("The two passwords don't match.");
    button.disabled = true;
    note("Saving…");
    let res;
    try {
      res = await fetch(`${SUPABASE_URL}/auth/v1/user`, {
        method: "PUT",
        headers: {
          apikey: SUPABASE_ANON_KEY,
          Authorization: `Bearer ${accessToken}`,
          "Content-Type": "application/json",
        },
        body: JSON.stringify({ password: pw1 }),
      });
    } catch {
      button.disabled = false;
      return note("Couldn't reach the server. Check your connection and try again.");
    }
    if (res.status === 401 || res.status === 403) return renderExpired();
    if (!res.ok) {
      const data = await res.json().catch(() => ({}));
      button.disabled = false;
      // weak_password / same_password come back as 422 with a readable message.
      return note(data.msg || data.error_description || data.message || "Couldn't save that password. Try another.");
    }
    // Revoke every session for the account, this recovery one included.
    // Best effort: the password is already changed if this fails.
    await fetch(`${SUPABASE_URL}/auth/v1/logout?scope=global`, {
      method: "POST",
      headers: { apikey: SUPABASE_ANON_KEY, Authorization: `Bearer ${accessToken}` },
    }).catch(() => {});
    localStorage.removeItem(SESSION_KEY);
    renderDone();
  });
}

function renderDone() {
  el(`
    <h1>Password updated</h1>
    <p data-testid="done">You've been signed out everywhere. Sign in again with your new password, here and on your Kobo.</p>
    <div class="field actions"><a class="primary-link" href="./" data-testid="to-signin">Sign in</a></div>`);
}

// --- boot ------------------------------------------------------------------

async function boot() {
  const h = new URLSearchParams(location.hash.replace(/^#/, ""));
  // Get the tokens out of the address bar (and history) before anything else.
  if (location.hash) history.replaceState(null, "", location.pathname);
  if (h.get("error") || h.get("error_code")) return renderExpired();
  const token = h.get("access_token");
  if (!token || h.get("type") !== "recovery") return renderRequest();
  let res;
  try {
    res = await fetch(`${SUPABASE_URL}/auth/v1/user`, {
      headers: { apikey: SUPABASE_ANON_KEY, Authorization: `Bearer ${token}` },
    });
  } catch {
    // Offline on landing: the link may still be good, so let them try.
    return renderNewPassword(token, null);
  }
  if (!res.ok) return renderExpired();
  const user = await res.json().catch(() => ({}));
  renderNewPassword(token, user.email || null);
}

boot();
