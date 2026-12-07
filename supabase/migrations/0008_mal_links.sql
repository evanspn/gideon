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

-- Which MyAnimeList entry each library series is, per user, so a match is
-- made once and every device agrees on it (devices read it through
-- GET /api/mal-progress → `matches`). series_key is the series folder name —
-- the first path segment of reading_progress.chapter_key.
--
-- source 'auto': a confident match the matcher made (web/malmatch.js).
-- source 'user': the reader picked it; mal_id null means "not on
-- MyAnimeList". A user pick always wins: auto writes insert only
-- (resolution=ignore-duplicates), and the trigger below refuses an auto
-- write over a user row even if a client gets that wrong.

create table if not exists public.mal_matches (
    user_id    uuid        not null default auth.uid() references auth.users (id) on delete cascade,
    series_key text        not null check (char_length(series_key) between 1 and 1024),
    mal_id     integer     check (mal_id is null or mal_id > 0),
    title      text        check (title is null or char_length(title) <= 512),
    confidence real        check (confidence is null or (confidence >= 0 and confidence <= 1)),
    source     text        not null check (source in ('auto', 'user')),
    updated_at timestamptz not null default now(),
    primary key (user_id, series_key)
);

alter table public.mal_matches enable row level security;

drop policy if exists "mal_matches: own select" on public.mal_matches;
create policy "mal_matches: own select" on public.mal_matches
    for select using (auth.uid() = user_id);

drop policy if exists "mal_matches: own write" on public.mal_matches;
create policy "mal_matches: own write" on public.mal_matches
    for all using (auth.uid() = user_id) with check (auth.uid() = user_id);

create or replace function public.mal_matches_keep_user_pick()
returns trigger
language plpgsql
set search_path = ''
as $$
begin
    if old.source = 'user' and new.source = 'auto' then
        return null; -- skip: the reader's own pick stands
    end if;
    new.updated_at := now();
    return new;
end;
$$;

drop trigger if exists mal_matches_keep_user_pick on public.mal_matches;
create trigger mal_matches_keep_user_pick
    before update on public.mal_matches
    for each row execute function public.mal_matches_keep_user_pick();

-- Signed-in users only; never anon.
revoke all on public.mal_matches from anon;
grant select, insert, update, delete on public.mal_matches to authenticated;

-- Where each library series was downloaded from, per user, so a series on
-- the reader's MyAnimeList that one device downloaded can be offered for
-- download on the others (their Library lists the whole MAL list; see
-- docs/SYNC.md). Devices upsert their own rows with their own JWT
-- (on_conflict=user_id,series_key); GET /api/mal-progress returns them as
-- `origins`. No tokens, no content: a source id, the source's manga id and
-- titles. series_key is the series folder name, as in mal_matches.

create table if not exists public.series_origins (
    user_id     uuid        not null default auth.uid() references auth.users (id) on delete cascade,
    series_key  text        not null check (char_length(series_key) between 1 and 1024),
    mal_id      integer     check (mal_id is null or mal_id > 0),
    source_id   text        not null check (char_length(source_id) between 1 and 256),
    source_name text        check (source_name is null or char_length(source_name) <= 256),
    manga_id    text        not null check (char_length(manga_id) between 1 and 1024),
    manga_title text        check (manga_title is null or char_length(manga_title) <= 512),
    cover_url   text        check (cover_url is null or char_length(cover_url) <= 2048),
    updated_at  timestamptz not null default now(),
    primary key (user_id, series_key)
);

alter table public.series_origins enable row level security;

drop policy if exists "series_origins: own select" on public.series_origins;
create policy "series_origins: own select" on public.series_origins
    for select using (auth.uid() = user_id);

drop policy if exists "series_origins: own write" on public.series_origins;
create policy "series_origins: own write" on public.series_origins
    for all using (auth.uid() = user_id) with check (auth.uid() = user_id);

create or replace function public.series_origins_touch()
returns trigger
language plpgsql
set search_path = ''
as $$
begin
    new.updated_at := now();
    return new;
end;
$$;

drop trigger if exists series_origins_touch on public.series_origins;
create trigger series_origins_touch
    before update on public.series_origins
    for each row execute function public.series_origins_touch();

-- Signed-in users only; never anon.
revoke all on public.series_origins from anon;
grant select, insert, update, delete on public.series_origins to authenticated;
