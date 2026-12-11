# Development commands for the cronchk engine.
# Run `make help` to see the targets.

# The development database from compose.dev.yml. An environment variable does
# not change it, so the checks do not migrate a different database by mistake.
# Only an explicit command-line value (make DATABASE_URL=...) changes it.
DEV_DATABASE_URL := postgres://cronchk:cronchk@localhost:5433/cronchk
export DATABASE_URL := $(DEV_DATABASE_URL)
ifeq ($(origin DATABASE_URL),environment override)
$(error Do not use "make -e": it lets DATABASE_URL from the environment replace the development database)
endif

COMPOSE_DEV := docker compose -f compose.dev.yml
MIGRATIONS := crates/engine/migrations

.PHONY: help providers markers-check fmt fmt-check lint sqlx-check sqlx-prepare deps-check test check db-up db-down db-migrate

help: ## Show the targets.
	@grep -E '^[a-z-]+:.*## ' $(MAKEFILE_LIST) | awk -F ':.*## ' '{printf "  %-14s %s\n", $$1, $$2}'

providers: ## Check that the provider catalog is in providers/ (the engine needs it to build).
	@test -f providers/Cargo.toml || { echo "error: the provider catalog is missing. Clone it into providers/ (see README.md)." >&2; exit 1; }

fmt: providers ## Format the code.
	cargo fmt -p cronchk -p cronchk-loadtest

fmt-check: providers ## Check the code format.
	cargo fmt -p cronchk -p cronchk-loadtest -- --check

lint: providers db-migrate ## Run clippy. Warnings are errors.
	cargo clippy --workspace --all-targets -- -D warnings

sqlx-check: providers db-migrate ## Check that the sqlx offline data in .sqlx/ is current.
	cargo sqlx prepare --workspace --check -- --all-targets

sqlx-prepare: providers db-migrate ## Write the sqlx offline data in .sqlx/.
	cargo sqlx prepare --workspace -- --all-targets

deps-check: providers ## Fail if a crate brings in aws-lc-rs. The project uses the ring crypto provider only.
	@scripts/deps-check.sh

test: providers db-migrate ## Run the tests with cargo nextest.
	cargo nextest run --workspace --no-tests=pass

markers-check: ## Fail if a tracked file has a merge conflict marker.
	@if git grep --untracked -n -E '^(<<<<<<<|>>>>>>>)( |$$)' -- . ':!Cargo.lock'; then \
		echo "a file has a merge conflict marker"; exit 1; \
	fi

check: markers-check fmt-check lint sqlx-check deps-check test test-sh website-check ## Run all checks.

db-up: ## Start Postgres and Mailpit for development and tests.
	$(COMPOSE_DEV) up -d --wait

db-down: ## Stop Postgres and Mailpit. The data volume stays.
	$(COMPOSE_DEV) down

db-migrate: db-up ## Start the services if necessary, then apply the migrations to the development database.
	cargo sqlx migrate run --source $(MIGRATIONS)

# cronchk.sh (T20). The tests need curl and python3 (the fake server).
.PHONY: test-sh test-sh-docker

test-sh: ## Run shellcheck on the scripts and the cronchk.sh tests with /bin/bash.
	shellcheck scripts/*.sh
	/bin/bash scripts/test-cronchk-sh.sh

test-sh-docker: ## Run the cronchk.sh tests with bash 5 in Docker (image bash:5).
	docker build -t cronchk-sh-test -f scripts/test-cronchk-sh.Dockerfile scripts
	docker run --rm cronchk-sh-test

.PHONY: smoke-test

smoke-test: ## Build the image, start docker-compose.yml and test an install (Docker; some minutes).
	scripts/smoke-test.sh

.PHONY: release load-test

load-test: ## Measure the pings and the checker of a docker-compose.yml install with 1,000, 10,000 and 100,000 jobs (Docker; about 20 minutes).
	scripts/load-test.sh

release: providers ## Build the release: 4 binaries in dist/<version>/ and the image cronchk:<version> (macOS host, cargo-zigbuild, zig, Docker buildx).
	scripts/release.sh

.PHONY: website website-check

website: ## Build the website (website/) into target/website with Zola (in PATH, or through mise).
	scripts/website.sh

website-check: ## Build the website and check its internal links.
	scripts/check-links.sh
