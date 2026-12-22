#!/usr/bin/env bash
# Does the live Supabase project have every table supabase/migrations creates?
#
# A migration that is merged but never applied fails quietly: the Kobo logs
# "Could not find the table 'public.book_places'" on every sync and carries
# on, so nobody notices until a feature simply doesn't work. That is exactly
# what happened to 0007_book_places.sql. This script turns that into a red
# build.
#
# It needs no secrets: it asks the public REST API with the anon key the web
# dashboard already ships (public by design; RLS scopes the rows). A missing
# table answers HTTP 404 with code PGRST205; a present one answers 200 (with
# no rows for an anonymous caller), whatever RLS says.
#
# Usage: ci/check_migrations.sh [migrations dir]   (default: supabase/migrations)
# Env:   SUPABASE_URL, SUPABASE_ANON_KEY override the values read from web/app.js.
#        CHECK_ATTEMPTS (default 1): retries per table, 10s apart, for right
#        after an apply while PostgREST reloads its schema cache.
set -euo pipefail

dir="${1:-supabase/migrations}"
root="$(cd "$(dirname "$0")/.." && pwd)"
app_js="$root/web/app.js"

# One source of truth for the project and key: the dashboard's own constants.
url="${SUPABASE_URL:-$(grep -o 'SUPABASE_URL = "[^"]*"' "$app_js" | cut -d'"' -f2)}"
key="${SUPABASE_ANON_KEY:-$(grep -A1 'const SUPABASE_ANON_KEY' "$app_js" | grep -o '"eyJ[^"]*"' | tr -d '"')}"
attempts="${CHECK_ATTEMPTS:-1}"

if [ -z "$url" ] || [ -z "$key" ]; then
  echo "::error::could not read SUPABASE_URL / SUPABASE_ANON_KEY from web/app.js" >&2
  exit 2
fi

tables=$(cat "$dir"/*.sql \
  | grep -o -i -E 'create table (if not exists )?public\.[a-z_][a-z0-9_]*' \
  | sed -E 's/.*public\.//' | sort -u)

if [ -z "$tables" ]; then
  echo "::error::no 'create table public.*' found in $dir" >&2
  exit 2
fi

missing=0
for t in $tables; do
  code=""
  for i in $(seq 1 "$attempts"); do
    code=$(curl -s -o /tmp/check_migrations_body -w '%{http_code}' \
      -H "apikey: $key" -H "Authorization: Bearer $key" \
      "$url/rest/v1/$t?select=*&limit=0" || echo 000)
    [ "$code" = "200" ] && break
    [ "$i" -lt "$attempts" ] && sleep 10
  done
  if [ "$code" = "200" ]; then
    echo "public.$t ✓"
  else
    echo "::error::public.$t is missing from the live project (HTTP $code: $(head -c 200 /tmp/check_migrations_body)). A migration in $dir was never applied."
    missing=$((missing + 1))
  fi
done

if [ "$missing" -gt 0 ]; then
  echo "$missing table(s) missing. Apply the migrations: set the SUPABASE_ACCESS_TOKEN repo secret and re-run the 'Apply database migrations' workflow, or paste the file into the Supabase SQL editor." >&2
  exit 1
fi
