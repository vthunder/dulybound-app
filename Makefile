# Dulybound service — standard targets (same vocabulary as mingo, browserid-ng):
#
#   make build    compile the deployed binary locally
#   make test     run the workspace test suite
#   make run      run the server in dev mode on http://localhost:7895
#
#   make deploy   push main and watch the release (checks, then CI builds the
#                 image and releases it to app.dulybound.org)
#   make release  fallback: release the image CI built for HEAD by hand, over
#                 the mini-ops dokku key (no checks)
#
# Push to main = release, as browserid-pay (no staging copy yet).
#
# On the dev box, run these through ssh (macOS Gatekeeper stalls test
# binaries otherwise):  ssh localtest 'cd ~/src/dulybound-app && make test'
# The cargo target directory is shared with other projects: never `cargo clean`.

BIND ?= 127.0.0.1:7895
DB   ?= $(CURDIR)/dulybound-dev.sqlite
KEY  ?= $(CURDIR)/dulybound-dev-idp-key.json

.PHONY: build test run deploy watch release

## Build the deployed binary locally (validates before pushing).
build:
	cargo build --release -p dulybound

test:
	cargo test --workspace

## Dev mode: templates, db.css and the sample content are read from the
## source tree on every request, so an edit shows on reload. Handles are
## issued at localhost:7895 itself, with a key kept beside the database.
run:
	DULYBOUND_DEV=1 DULYBOUND_BIND=$(BIND) DULYBOUND_ORIGIN=http://localhost:7895 DULYBOUND_DB=$(DB) \
	    DULYBOUND_HANDLE_DOMAIN=localhost:7895 DULYBOUND_IDP_KEY_FILE=$(KEY) \
	    cargo run -p dulybound

## Push main and watch the release run for that commit.
deploy:
	git push origin main
	$(MAKE) watch

watch:
	@sha="$$(git rev-parse HEAD)"; \
	for i in $$(seq 1 30); do \
	  id="$$(gh run list -w release --commit "$$sha" --json databaseId --jq '.[0].databaseId')"; \
	  [ -n "$$id" ] && break; sleep 5; \
	done; \
	[ -n "$$id" ] || { echo "no release run for $$sha"; exit 1; }; \
	gh run watch "$$id" --exit-status

## Release the image CI built for HEAD, by hand (mini-ops key, dokku user).
release:
	@sha="$$(git rev-parse HEAD)"; \
	ssh -i ~/.ssh/mini-ops -o IdentitiesOnly=yes dokku@sandmill.org \
	  git:from-image dulybound-app ghcr.io/vthunder/dulybound-app/dulybound:$$sha \
	  || echo "(non-zero: a no-op on an unchanged digest is normal)"
	curl -sf https://app.dulybound.org/healthz && echo " app.dulybound.org answers"
