-- 0009: what each library folder is online, and MyAnimeList as a server job.
--
-- 1. series_links: `reading_progress` is keyed by library path
--    ("Berserk/Chapter 337.cbz"), which says nothing about where the series
--    came from. This maps the folder to its source and manga id, so a device
--    that never had the files can fetch the next chapter.
-- 2. book_places.finished: the last page was seen, which until now only the
--    device that saw it knew.
-- 3. mal_series / mal_sync_state: bookkeeping for the `mal-sync` edge
--    function, which reads progress from here and writes it to MyAnimeList.
-- 4. A cron tick that wakes the function only when someone has unsent
--    progress.
--
-- Idempotent, like the migrations before it.

-- --- 1. series_links -------------------------------------------------------

create table if not exists public.series_links (
    user_id     uuid        not null default auth.uid()
                            references auth.users (id) on delete cascade,
    -- The first path segment of the series' chapter keys.
    series_key  text        not null check (char_length(series_key) between 1 and 1024),
    source_id   text        not null check (char_length(source_id) between 1 and 256),
    source_name text        not null default '' check (char_length(source_name) <= 256),
    manga_id    text        not null check (char_length(manga_id) between 1 and 2048),
    manga_title text        not null default '' check (char_length(manga_title) <= 1024),
    cover_url   text        check (cover_url is null or char_length(cover_url) <= 2048),
    updated_at  timestamptz not null default now(),
    primary key (user_id, series_key)
);

alter table public.series_links enable row level security;

drop policy if exists "series_links: own rows" on public.series_links;
create policy "series_links: own rows" on public.series_links
    for all to authenticated
    using ((select auth.uid()) = user_id)
    with check ((select auth.uid()) = user_id);

revoke all on public.series_links from anon;
grant select, insert, update, delete on public.series_links to authenticated;

-- --- 2. Finished books ----------------------------------------------------

-- A place says where a book was left, not that its last page was seen. Set
-- once by the device that saw it, never unset: MyAnimeList isn't either.
alter table public.book_places
    add column if not exists finished boolean not null default false;

-- False when the account has no place for the book yet.
create or replace function public.finish_book(p_book_key text)
returns boolean
language plpgsql
security definer
set search_path = ''
as $$
begin
    if auth.uid() is null then
        raise exception 'not authenticated';
    end if;
    update public.book_places
        set finished = true,
            updated_at = case when finished then updated_at else now() end
        where user_id = auth.uid() and book_key = p_book_key;
    return found;
end;
$$;
revoke all on function public.finish_book(text) from public, anon;
grant execute on function public.finish_book(text) to authenticated;

-- --- 3. MyAnimeList bookkeeping --------------------------------------------

-- Per folder: the MAL entry it matched, and the count already sent, so a run
-- costs requests only for series that moved.
create table if not exists public.mal_series (
    user_id         uuid        not null references auth.users (id) on delete cascade,
    series_key      text        not null,
    -- Null: searched for and not found (retried after a while).
    mal_id          bigint,
    mal_title       text,
    -- Chapters or volumes MAL says there are; 0 while unknown.
    total           integer     not null default 0,
    -- Finished chapters (manga) or volumes (light novels) already sent.
    sent            integer     not null default 0,
    matcher_version integer     not null,
    checked_at      timestamptz not null default now(),
    primary key (user_id, series_key)
);

create table if not exists public.mal_sync_state (
    user_id        uuid        primary key references auth.users (id) on delete cascade,
    -- The newest updated_at (chapters and books) a finished run took in.
    synced_through timestamptz,
    -- A run in flight holds the account until this passes.
    leased_until   timestamptz,
    -- Which run that is. Bookkeeping is taken only from the run holding it.
    lease          uuid,
    last_ok_at     timestamptz,
    fails          integer     not null default 0,
    next_try_at    timestamptz not null default now(),
    last_error     text
);

alter table public.mal_series enable row level security;
alter table public.mal_sync_state enable row level security;

-- The owner may look; only the job writes.
drop policy if exists "mal_series: owner reads" on public.mal_series;
create policy "mal_series: owner reads" on public.mal_series
    for select to authenticated using ((select auth.uid()) = user_id);
drop policy if exists "mal_sync_state: owner reads" on public.mal_sync_state;
create policy "mal_sync_state: owner reads" on public.mal_sync_state
    for select to authenticated using ((select auth.uid()) = user_id);

revoke all on public.mal_series, public.mal_sync_state from anon, authenticated;
grant select on public.mal_series, public.mal_sync_state to authenticated;
grant all on public.mal_series, public.mal_sync_state to service_role;

-- Disconnecting MAL, or connecting a different MAL account, makes "already
-- sent" untrue: start over for whichever list comes next.
create or replace function public.mal_sync_reset()
returns trigger
language plpgsql
security definer
set search_path = ''
as $$
begin
    if tg_op = 'UPDATE'
       and new.disconnected_at is not distinct from old.disconnected_at
       and (new.username is null or old.username is null
            or new.username = old.username) then
        return null;
    end if;
    -- State first: that ends a running job's lease (waiting out a save in
    -- progress), so it can't put back what the second delete clears.
    delete from public.mal_sync_state where user_id = old.user_id;
    delete from public.mal_series where user_id = old.user_id;
    return null;
end;
$$;
revoke all on function public.mal_sync_reset() from public, anon, authenticated;

drop trigger if exists mal_sync_reset on public.mal_connections;
create trigger mal_sync_reset
    after update or delete on public.mal_connections
    for each row execute function public.mal_sync_reset();

-- Accounts with MAL connected and progress a run has not seen yet.
create or replace function public.mal_sync_due()
returns setof uuid
language sql
stable
security definer
set search_path = ''
as $$
    select c.user_id
    from public.mal_connections c
    left join public.mal_sync_state s on s.user_id = c.user_id
    where c.disconnected_at is null
      and c.refresh_token is not null
      and coalesce(s.next_try_at, '-infinity') <= now()
      and coalesce(s.leased_until, '-infinity') <= now()
      and (exists (
          select 1 from public.reading_progress p
          where p.user_id = c.user_id
            and p.updated_at > coalesce(s.synced_through, '-infinity')
      ) or exists (
          select 1 from public.book_places b
          where b.user_id = c.user_id
            and b.updated_at > coalesce(s.synced_through, '-infinity')
      ))
$$;

-- Take one due account for five minutes, so overlapping ticks never run the
-- same account twice (and never spend its rotating refresh token twice).
create or replace function public.mal_sync_claim()
returns jsonb
language plpgsql
security definer
set search_path = ''
as $$
declare
    due uuid;
    run uuid := gen_random_uuid();
    claimed uuid;
begin
    for due in select public.mal_sync_due() loop
        insert into public.mal_sync_state as s (user_id, leased_until, lease)
        values (due, now() + interval '5 minutes', run)
        on conflict (user_id) do update
            set leased_until = excluded.leased_until, lease = excluded.lease
            where coalesce(s.leased_until, '-infinity') <= now()
        returning s.user_id into claimed;
        if claimed is not null then
            return jsonb_build_object('user_id', claimed, 'lease', run);
        end if;
    end loop;
    return null;
end;
$$;

-- Store what a run learned, while it still holds the account. False: the
-- reader disconnected (or another run took over), and it must stop.
create or replace function public.mal_sync_save(p_user uuid, p_lease uuid, p_rows jsonb)
returns boolean
language plpgsql
security definer
set search_path = ''
as $$
begin
    perform 1 from public.mal_sync_state
        where user_id = p_user and lease = p_lease
        for share;
    if not found then
        return false;
    end if;
    insert into public.mal_series as m
        (user_id, series_key, mal_id, mal_title, total, sent,
         matcher_version, checked_at)
    select p_user, r.series_key, r.mal_id, r.mal_title, r.total,
           r.sent, r.matcher_version, r.checked_at
    from jsonb_to_recordset(p_rows) as r(
        series_key text, mal_id bigint, mal_title text, total integer,
        sent integer, matcher_version integer, checked_at timestamptz)
    on conflict (user_id, series_key) do update
        set mal_id = excluded.mal_id, mal_title = excluded.mal_title,
            total = excluded.total,
            sent = excluded.sent,
            matcher_version = excluded.matcher_version,
            checked_at = excluded.checked_at;
    return true;
end;
$$;

-- --- 4. The schedule -------------------------------------------------------

create extension if not exists pg_cron;
create extension if not exists pg_net;

-- The secret cron sends and the function checks. Made here, kept in Vault,
-- never seen by anyone.
do $$
begin
    if not exists (select 1 from vault.secrets where name = 'mal_sync_job_secret') then
        perform vault.create_secret(
            encode(extensions.gen_random_bytes(32), 'hex'),
            'mal_sync_job_secret',
            'Authenticates pg_cron to the mal-sync edge function'
        );
    end if;
end;
$$;

create or replace function public.mal_sync_authorized(p_secret text)
returns boolean
language sql
stable
security definer
set search_path = ''
as $$
    select exists (
        select 1 from vault.decrypted_secrets
        where name = 'mal_sync_job_secret' and decrypted_secret = p_secret
    )
$$;

-- Wake the function, if there is anything for it to do.
create or replace function public.mal_sync_tick(p_dry_run boolean default false)
returns bigint
language plpgsql
security definer
set search_path = ''
as $$
begin
    if not exists (select 1 from public.mal_sync_due()) then
        return null;
    end if;
    return net.http_post(
        url := 'https://sqlkceqkdtmejhdoycsr.supabase.co/functions/v1/mal-sync',
        headers := jsonb_build_object(
            'Content-Type', 'application/json',
            'x-job-secret', (select decrypted_secret from vault.decrypted_secrets
                             where name = 'mal_sync_job_secret')
        ),
        body := jsonb_build_object('dry_run', p_dry_run),
        timeout_milliseconds := 150000
    );
end;
$$;

revoke all on function public.mal_sync_due() from public, anon, authenticated;
revoke all on function public.mal_sync_claim() from public, anon, authenticated;
revoke all on function public.mal_sync_save(uuid, uuid, jsonb) from public, anon, authenticated;
revoke all on function public.mal_sync_authorized(text) from public, anon, authenticated;
revoke all on function public.mal_sync_tick(boolean) from public, anon, authenticated;
grant execute on function public.mal_sync_due() to service_role;
grant execute on function public.mal_sync_claim() to service_role;
grant execute on function public.mal_sync_save(uuid, uuid, jsonb) to service_role;
grant execute on function public.mal_sync_authorized(text) to service_role;

-- The schedule itself is 0010, applied once the function is deployed.
