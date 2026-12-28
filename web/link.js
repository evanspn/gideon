// The "Link a computer" page's script. It lived inline in link.html; it is a
// file of its own so the site's Content-Security-Policy can refuse every
// inline script (vercel.json: script-src 'self', no 'unsafe-inline').

const $ = (id) => document.getElementById(id);
const b64 = (buf) => btoa(String.fromCharCode(...new Uint8Array(buf)));
const unb64 = (s) => Uint8Array.from(atob(s), (c) => c.charCodeAt(0));
const session = JSON.parse(localStorage.getItem("gideon.session") || "null");

if (!session?.refresh_token) {
  $("link-body").innerHTML =
    `<div class="note err">You're not signed in on this device. <a href="./index.html">Sign in first</a>, then come back to this page.</div>`;
} else {
  $("link-body").innerHTML = `
    <div class="form">
      <div class="field"><label for="pairing">Pairing code</label>
        <div class="inline"><input class="input mono" type="text" id="pairing" placeholder="Pairing code from the computer" autocomplete="off"
          autocapitalize="none" spellcheck="false" /><button class="btn acc" id="make">Create link code</button></div></div>
      <div id="out" role="status"></div>
    </div>`;
  $("make").addEventListener("click", async () => {
    const out = $("out");
    try {
      const spki = unb64($("pairing").value.trim());
      const theirPub = await crypto.subtle.importKey(
        "spki", spki, { name: "ECDH", namedCurve: "P-256" }, false, []);
      const eph = await crypto.subtle.generateKey(
        { name: "ECDH", namedCurve: "P-256" }, false, ["deriveKey"]);
      const aes = await crypto.subtle.deriveKey(
        { name: "ECDH", public: theirPub }, eph.privateKey,
        { name: "AES-GCM", length: 256 }, false, ["encrypt"]);
      const iv = crypto.getRandomValues(new Uint8Array(12));
      const payload = new TextEncoder().encode(JSON.stringify({
        access_token: session.access_token,
        refresh_token: session.refresh_token,
        email: session.email || null,
      }));
      const ct = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, aes, payload);
      const ephPub = await crypto.subtle.exportKey("spki", eph.publicKey);
      const blob = btoa(JSON.stringify({ e: b64(ephPub), i: b64(iv), c: b64(ct) }));
      out.innerHTML = `<div class="form"><div class="note">Link code created. Copy it into the computer:</div>
        <div class="code">${blob}</div>
        <div class="btns"><button class="btn" id="copy">Copy link code</button><span class="hint" style="margin:0">Your password never leaves this page.</span></div></div>`;
      $("copy").addEventListener("click", async () => {
        await navigator.clipboard.writeText(blob).catch(() => {});
        $("copy").textContent = "Copied ✓";
      });
    } catch (e) {
      out.innerHTML = `<div class="note err">That pairing code doesn't look right — paste it exactly as the computer showed it.</div>`;
    }
  });
}
