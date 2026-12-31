# Review instructions

What a review of this repo looks for on top of `CLAUDE.md`. Most rules name the
past bug behind them.

## What Important means here

A finding is Important if the change could rewind or lose reading progress,
touch the user's books or settings, crash or strand the Kobo, slow a page turn,
expose one account's data to another, stop a release or an update, or relax a
rule in this file. Style and naming are Nit at most. Report at most five Nits.

Do not report what CI enforces (rustfmt, Clippy, shellcheck), or lockfile lines
other than what "Dependency changes" below asks for.

## Always check

- **Reader changes** hold the invariants in `.claude/agents/reader-guardian.md`:
  no full-page copy per turn at rotation 0, black and white pages stay gray and
  colour pages stay RGB, and the cache is cleared when rotation or fit changes.
- **Refresh mode** follows `docs/REFRESH.md`, and a test pins it.
- **A new event variant** is handled at every place that matches on "some event".
  Page buttons were once read as a sleep press (#35).
- **Remotes and bezel buttons differ.** A remote's page direction does not follow
  screen rotation (#101).
- **Background work is bounded** when it is triggered again. Pre-download once
  moved further ahead on every exit from the reader (#63).
- **Progress only moves forward**, on the server as well as the client. Writes go
  through a temp file and a rename. The one exception is mark-unread
  (`docs/SYNC.md`).
- **Text from a book, comic or catalogue** can hold anything. It is never sliced
  at a byte that may fall inside a character: a `%` before a curly quote in the
  name of a file inside a book once crashed the app on opening it (#285).
- **MyAnimeList rules** stay the same in `core.mjs`, the web and the Mac.
- **Supabase**: row-level security covers every new table. A function that users
  can call takes the user from `auth.uid()`; one that takes a user id is granted
  to `service_role` only. No service key is in a client.
- **Tokens** are written to owner-only files, and the site keeps `script-src
  'self'` (#281).
- **Nothing touches the Bluetooth or Wi-Fi radio on exit** (#121 crashed the Kobo
  and #122 reverted it).
- **Workflows**: commit messages and PR titles reach the shell through `env`,
  never `${{ }}`. The desktop-only path lists in `ci.yml` and `post-merge.yml`
  match.

## Dependency changes

- Say what the bump is for. If it is a security fix, name the advisory and check
  that the new version is one that fixes it.
- A major bump lists the breaking changes that touch code here. New deprecations
  fail the build (`-D warnings`): move to the replacement, do not silence them.
- The lockfile adds no package the bump does not need, and no new registry or git
  source. For the `aidoku` git dependency, read the upstream commits in between.
- A bump that reaches `gideon-device`, `gideon-render` or the installer has not
  been tried on a Kobo by CI. Say so in the PR.
