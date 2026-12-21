ifneq (,$(wildcard ./.env))
	include .env
endif

PGDATA := $(CURDIR)/.dev/postgres
DATABASE_URL ?= postgres://postgres@localhost/postgres?host=$(PGDATA)

PORT ?= 8000
INTERNAL_PORT ?= $(shell expr $(PORT) + 1)
IDP_PORT ?= $(shell expr $(PORT) + 2)
DISCORD_PORT ?= $(shell expr $(PORT) + 3)
PUBLIC_BIND ?= 127.0.0.1:$(PORT)
INTERNAL_BIND ?= 127.0.0.1:$(INTERNAL_PORT)
DISCORD_BIND ?= 127.0.0.1:$(DISCORD_PORT)
SCRAPER_INGEST_TOKEN ?= epicfreegames-development-ingest-token
DASH_URL ?= http://127.0.0.1:$(PORT)
SITE_URL ?= http://localhost:$(PORT)
SITE_DIR ?= $(CURDIR)/.dev/site
DEV_IDP_URL ?= http://127.0.0.1:$(IDP_PORT)
ENV ?= notprod
ROLES ?= web

OAUTH_AUTHORIZE_URL ?= $(DEV_IDP_URL)/oauth2/authorize
OAUTH_TOKEN_URL ?= $(DEV_IDP_URL)/api/oauth2/token
OAUTH_USER_URL ?= $(DEV_IDP_URL)/api/users/@me
OAUTH_CLIENT_ID ?= epicfreegames-dev
OAUTH_CLIENT_SECRET ?= epicfreegames-dev-secret
DEV_ADMIN_DISCORD_USER_ID ?= 100000000000000001
ADMIN_DISCORD_USER_IDS ?= $(DEV_ADMIN_DISCORD_USER_ID)
SESSION_ENCRYPTION_KEY ?= f/HGP+VLA41YaUwW1ufnIjL2dUkt8gcgmUJLuVyY7Zg=
VAPID_SUBJECT ?= mailto:admin@example.com
VAPID_PUBLIC_KEY ?= BFjYQ69CfMNltBhWI-LmvSz46Fh2PRUNnQYb7AJu1Qr8CZX-wTtj2LZnz3oz40Gb7F4XCS49rIKj_Ug7WO_w_qg
VAPID_PRIVATE_KEY ?= bCRQ19YZLcoCzm3R2VSeoI1od03XLVnSELYIEKpl7W0
ALLOW_INSECURE_OAUTH ?= 1

export PUBLIC_BIND INTERNAL_BIND DISCORD_BIND SCRAPER_INGEST_TOKEN DASH_URL SITE_URL SITE_DIR DEV_IDP_URL
export OAUTH_AUTHORIZE_URL OAUTH_TOKEN_URL OAUTH_USER_URL
export OAUTH_CLIENT_ID OAUTH_CLIENT_SECRET
export DEV_ADMIN_DISCORD_USER_ID ADMIN_DISCORD_USER_IDS SESSION_ENCRYPTION_KEY
export VAPID_SUBJECT VAPID_PUBLIC_KEY VAPID_PRIVATE_KEY ALLOW_INSECURE_OAUTH
export ENV DATABASE_URL DATABASE_MAX_CONNECTIONS DISCORD_BOT_TOKEN DISCORD_PUBLIC_KEY DISCORD_APPLICATION_ID
export OTEL_EXPORTER_OTLP_ENDPOINT OTEL_EXPORTER_OTLP_HEADERS OTEL_SERVICE_NAME

.PHONY: dev devi otel run migrate build build-release check e2e fmt watch-dash dev-idp site dbstart dbstop db

dev: dbstart site
	@$(MAKE) --no-print-directory migrate
	@$(MAKE) --no-print-directory watch-dash

devi: dbstart site
	@$(MAKE) --no-print-directory migrate
	@$(MAKE) --no-print-directory -j2 watch-dash dev-idp

otel:
	@otel-tui

watch-dash:
	@EPICFREEGAMES_ROLES="$(ROLES)" topcoat dev --bin epicfreegames

dev-idp:
	@HOST=127.0.0.1 PORT="$(IDP_PORT)" cargo run --features dev-tools --bin dev_idp

run: dbstart site
	@cargo run -- run --roles "$(ROLES)"

migrate: dbstart
	@cargo run -- migrate

build:
	@topcoat asset bundle --bin epicfreegames
	@cargo build --features dev-tools --bin dev_idp

build-release:
	@topcoat asset bundle --release --bin epicfreegames

check: dbstart
	@cargo fmt --check
	@cargo test --all-features --bins
	@cargo clippy --all-features --all-targets -- -D warnings
	@deno task check

e2e:
	@deno task e2e

fmt:
	@cargo fmt
	@deno fmt

site:
	@nix build .#site --out-link "$(SITE_DIR)"

dbstart:
	@mkdir -p "$(PGDATA)"
	@test -f "$(PGDATA)/PG_VERSION" || initdb -D "$(PGDATA)" -U postgres --auth=trust --no-locale --encoding=UTF8
	@if ! pg_isready -h "$(PGDATA)" -q 2>/dev/null; then \
		pg_ctl -D "$(PGDATA)" status >/dev/null 2>&1 && pg_ctl -D "$(PGDATA)" -m fast -w stop || true; \
		setsid pg_ctl -D "$(PGDATA)" -l "$(PGDATA)/postgres.log" -o "-h '' -k '$(PGDATA)'" -w start; \
	fi

dbstop:
	@pg_ctl -D "$(PGDATA)" stop

db:
	@psql "$(DATABASE_URL)"
