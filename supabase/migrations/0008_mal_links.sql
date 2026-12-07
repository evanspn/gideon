-- MyAnimeList connections, held server-side so every gideon device can sync
-- reading progress with MAL (the authority for chapters read and status)
-- without any device holding a MAL token. See docs/SYNC.md.
--
-- One row per gideon user. The gideon-sync site (api/_lib/mallink.js) reads
-- and writes it with the CALLER's own JWT, so row-level security below is
-- what guarantees a request only ever touches its own user's connection —
-- the site never uses a service-role key.
--
-- `sealed` is the MAL access/refresh token pair encrypted by the site
-- (AES-256-GCM, key derived from the MAL client secret, bound to user_id), so
-- the user's own JWT reading the row back through the REST API — e.g. from a
-- device — gets ciphertext, never a usable token.
--
-- `updated_at` doubles as an optimistic-concurrency token: a refresh only
-- lands if the row hasn't changed since it was read, so two devices
-- refreshing at once can't both rotate the pair.

create table if not exists public.mal_links (
    user_id    uuid        not null default auth.uid() references auth.users (id) on delete cascade,
    sealed     text        not null check (char_length(sealed) between 1 and 8192),
    username   text        check (username is null or char_length(username) <= 64),
    updated_at timestamptz not null default now(),
    primary key (user_id)
);

alter table public.mal_links enable row level security;

drop policy if exists "mal_links: own select" on public.mal_links;
create policy "mal_links: own select" on public.mal_links
    for select using (auth.uid() = user_id);

drop policy if exists "mal_links: own write" on public.mal_links;
create policy "mal_links: own write" on public.mal_links
    for all using (auth.uid() = user_id) with check (auth.uid() = user_id);

-- Signed-in users only; never anon.
revoke all on public.mal_links from anon;
grant select, insert, update, delete on public.mal_links to authenticated;
