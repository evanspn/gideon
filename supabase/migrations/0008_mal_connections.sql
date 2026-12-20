-- The reader's MyAnimeList connection, kept with their gideon account.
--
-- Until now the MAL tokens lived only in the browser that connected, so only
-- the web dashboard could update the reader's list, and only while it was
-- open. Keeping one copy here lets every gideon client the reader signs in to
-- (the Mac app now, the Kobo later) keep their MAL list current with what
-- they read, without connecting MAL again on each one.
--
-- One row per user. Owner-only: RLS lets a signed-in user read and write
-- their own row and nothing else; anon has no access at all. This is the
-- same exposure the browser copy already has (readable by that user's own
-- session), not a shared secret.
--
-- Refresh-token rotation: MAL issues a new refresh token on every refresh
-- and may retire the old one. Whichever client refreshes writes the new pair
-- back here; a client whose refresh is rejected re-reads this row before
-- giving up on its own copy (another client probably rotated it). Clients
-- never delete this row on a failed refresh: it may hold the only pair that
-- still works. `expires_at` (unix seconds) is what clients compare: a later
-- expiry is a newer pair.
--
-- Disconnect is a tombstone, not a delete: `disconnected_at` is set and the
-- tokens are cleared. A missing row means "never stored here yet" (an older
-- browser copy may upload itself); a tombstone means "the reader said stop",
-- so no copy anywhere may bring the connection back — only a new Connect
-- (made after the tombstone) clears it.

create table if not exists public.mal_connections (
    user_id uuid primary key default auth.uid()
        references auth.users (id) on delete cascade,
    access_token text,
    refresh_token text,
    expires_at bigint,
    username text,
    disconnected_at timestamptz,
    updated_at timestamptz not null default now()
);
-- For projects that applied the first draft of this migration.
alter table public.mal_connections add column if not exists disconnected_at timestamptz;
alter table public.mal_connections alter column access_token drop not null;
alter table public.mal_connections alter column refresh_token drop not null;
alter table public.mal_connections alter column expires_at drop not null;

alter table public.mal_connections enable row level security;

drop policy if exists "mal_connections: owner reads" on public.mal_connections;
create policy "mal_connections: owner reads" on public.mal_connections
    for select to authenticated using ((select auth.uid()) = user_id);

drop policy if exists "mal_connections: owner inserts" on public.mal_connections;
create policy "mal_connections: owner inserts" on public.mal_connections
    for insert to authenticated with check ((select auth.uid()) = user_id);

drop policy if exists "mal_connections: owner updates" on public.mal_connections;
create policy "mal_connections: owner updates" on public.mal_connections
    for update to authenticated
    using ((select auth.uid()) = user_id)
    with check ((select auth.uid()) = user_id);

drop policy if exists "mal_connections: owner deletes" on public.mal_connections;
create policy "mal_connections: owner deletes" on public.mal_connections
    for delete to authenticated using ((select auth.uid()) = user_id);

revoke all on public.mal_connections from anon;
grant select, insert, update, delete on public.mal_connections to authenticated;

-- Keep updated_at honest on upserts (the upsert's UPDATE branch).
create or replace function public.mal_connections_touch()
returns trigger
language plpgsql
set search_path = ''
as $$
begin
    new.updated_at := now();
    return new;
end;
$$;

drop trigger if exists mal_connections_touch on public.mal_connections;
create trigger mal_connections_touch
    before update on public.mal_connections
    for each row execute function public.mal_connections_touch();
