#!/usr/bin/env sh
set -eu

psql -X --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" \
  --set ON_ERROR_STOP=1 --set "forge_database=$POSTGRES_DB" \
  --set "forge_password=$FORGED_POSTGRES_PASSWORD" <<'SQL'
CREATE ROLE forged LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD :'forge_password';
ALTER DATABASE :"forge_database" OWNER TO forged;
CREATE EXTENSION IF NOT EXISTS citext;
SQL
