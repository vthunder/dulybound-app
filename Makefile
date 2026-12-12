# Dulybound service — standard targets (same vocabulary as mingo, browserid-ng):
#
#   make build    compile the deployed binary locally
#   make test     run the workspace test suite
#   make run      run the server in dev mode on http://localhost:7895
#
# There is no deploy yet: stage 0 ends with the image building in CI
# (.github/workflows/release-candidate.yml). Staging and promote targets come
# with the deploy workflows, on mingo's pattern.
#
# On the dev box, run these through ssh (macOS Gatekeeper stalls test
# binaries otherwise):  ssh localtest 'cd ~/src/dulybound-app && make test'
# The cargo target directory is shared with other projects: never `cargo clean`.

BIND ?= 127.0.0.1:7895
DB   ?= $(CURDIR)/dulybound-dev.sqlite
KEY  ?= $(CURDIR)/dulybound-dev-idp-key.json

.PHONY: build test run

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
