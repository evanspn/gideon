-- 0010: run the MyAnimeList job. Every 10 minutes, and a tick with nothing
-- to send stops inside Postgres without calling the function.
-- Deploy supabase/functions/mal-sync first. Naming the job makes this
-- idempotent (cron.schedule replaces a job of the same name).
select cron.schedule('mal-sync', '*/10 * * * *', 'select public.mal_sync_tick()');
