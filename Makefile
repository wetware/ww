# Wetware build system
#
# Builds std/ components and examples as native wasm32-wasip3 artifacts.
# Publish a built component image with: ww push std/status

# Refuse the historical entry point before parsing the FHS build prerequisites
# or starting any other goal in the same invocation.
ifneq (,$(filter publish,$(MAKECMDGOALS)))
$(error Official publication requires ww-release-publisher through the restricted infra worker. Production publication remains on hold.)
endif

P3_BUILD := scripts/build_wasip3_component.sh
P3_TARGET_DIR ?= $(CURDIR)/target/wasip3
FHS_DIR ?= target/fhs
FHS_INVENTORY ?= $(dir $(FHS_DIR))fhs-inventory.json
FHS_SOURCES ?= fhs-sources.json
FHS_DISCOVERY_SOURCES ?= std/discovery/fhs-sources.json

P3_CLI_ENV := --allow-import wasi:cli/environment@0.3.0 --allow-import wasi:cli/exit@0.3.0
P3_CLI_TYPES := --allow-import wasi:cli/types@0.3.0
P3_STDIN := --allow-import wasi:cli/stdin@0.3.0
P3_STDOUT := --allow-import wasi:cli/stdout@0.3.0
P3_STDERR := --allow-import wasi:cli/stderr@0.3.0
P3_TERMINAL_IN := --allow-import wasi:cli/terminal-input@0.3.0 --allow-import wasi:cli/terminal-stdin@0.3.0
P3_TERMINAL_OUT := --allow-import wasi:cli/terminal-output@0.3.0 --allow-import wasi:cli/terminal-stdout@0.3.0 --allow-import wasi:cli/terminal-stderr@0.3.0
P3_MONOTONIC_CLOCK := --allow-import wasi:clocks/types@0.3.0 --allow-import wasi:clocks/monotonic-clock@0.3.0
P3_SYSTEM_CLOCK := --allow-import wasi:clocks/types@0.3.0 --allow-import wasi:clocks/system-clock@0.3.0
P3_FILESYSTEM := --allow-import wasi:filesystem/types@0.3.0 --allow-import wasi:filesystem/preopens@0.3.0 $(P3_SYSTEM_CLOCK)
P3_RANDOM := --allow-import wasi:random/random@0.3.0 --allow-import wasi:random/insecure-seed@0.3.0
P3_INSECURE_SEED := --allow-import wasi:random/insecure-seed@0.3.0
P3_TRANSPORT := --allow-import wetware:transport/connection@0.2.0
P3_ROUTING := --allow-import wetware:routing/key@0.1.0

.PHONY: all host install-dev std kernel status discovery-cell fhs-discovery examples chess echo counter dictionary discovery oracle snap-hello-rs clean run-kernel
.PHONY: discovery-cell-reproducible
.PHONY: publish-std test-deps test
.PHONY: p3-chess p3-counter p3-dictionary p3-discovery p3-echo p3-oracle p3-snap-hello-rs
.PHONY: dictionary-demo dictionary-test
.PHONY: container-build container-run container-dev container-clean
.PHONY: agent-skills
.PHONY: fhs

all: examples fhs host

# --- Host --------------------------------------------------------------------

host:
	cargo build --release --locked --bin ww

install-dev: host
	"$(or $(CARGO_TARGET_DIR),target)/release/ww" install-dev

test-deps:
	git submodule update --init contracts/stem/lib/forge-std

# Run workspace tests with the available guest artifacts.
# Use the CI targets below to build and validate guest fixtures.
test: test-deps
	cargo test --workspace --locked

# --- Std components ----------------------------------------------------------

std: kernel status owner-policy discovery-cell

# Every consumer receives these exact validated bytes, not a home-directory copy.
FHS_COMPONENTS := $(shell python3 -c 'import json,sys; print(" ".join(dict.fromkeys(f["build"] for f in json.load(open(sys.argv[1]))["files"] if "build" in f)))' "$(FHS_SOURCES)")
fhs: $(FHS_COMPONENTS)
	cargo run --locked --example stage_fhs -- stage "$(FHS_SOURCES)" "$(FHS_INVENTORY)" "$(FHS_DIR)"

# Operator-selected staging alias for the same discovery inventory. The stock
# fhs-sources.json includes /boot/discovery.wasm; this target keeps a separate
# output directory and inventory for explicit staging checks.
.PHONY: fhs-discovery
fhs-discovery:
	$(MAKE) fhs FHS_SOURCES=$(FHS_DISCOVERY_SOURCES) FHS_DIR=target/fhs-discovery FHS_INVENTORY=target/fhs-discovery-inventory.json

# Build the bundled owner policy for FHS staging and development mounts.
.PHONY: owner-policy
owner-policy:
	$(P3_BUILD) \
		--name owner-policy \
		--manifest std/owner-policy/Cargo.toml \
		--package owner-policy \
		--artifact owner_policy \
		--target-dir $(P3_TARGET_DIR) \
		--output target/owner-policy.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) \
		$(P3_SYSTEM_CLOCK) $(P3_INSECURE_SEED) $(P3_TRANSPORT)

# Pair only this opt-in owner policy with the source issuer.
.PHONY: glia-source-policy
glia-source-policy:
	$(P3_BUILD) \
		--name glia-source-policy \
		--manifest std/owner-policy/Cargo.toml \
		--package owner-policy --features glia-source \
		--artifact owner_policy \
		--target-dir $(P3_TARGET_DIR) \
		--output target/glia/source-policy.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) \
		$(P3_SYSTEM_CLOCK) $(P3_INSECURE_SEED) $(P3_TRANSPORT)

kernel:
	$(P3_BUILD) \
		--name kernel \
		--manifest std/kernel/Cargo.toml \
		--artifact kernel \
		--target-dir $(P3_TARGET_DIR) \
		--output std/kernel/bin/main.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_FILESYSTEM) \
		$(P3_MONOTONIC_CLOCK) $(P3_INSECURE_SEED) $(P3_TRANSPORT)

status:
	$(P3_BUILD) \
		--name status \
		--manifest std/status/Cargo.toml \
		--artifact status \
		--target-dir $(P3_TARGET_DIR) \
		--output std/status/bin/status.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) \
		$(P3_SYSTEM_CLOCK) $(P3_INSECURE_SEED) $(P3_TRANSPORT)

discovery-cell:
	$(P3_BUILD) \
		--name discovery-cell \
		--manifest std/discovery/Cargo.toml \
		--artifact discovery_cell \
		--target-dir $(P3_TARGET_DIR) \
		--output std/discovery/bin/discovery.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) \
		$(P3_SYSTEM_CLOCK) $(P3_RANDOM) $(P3_TRANSPORT)

# --- Examples ----------------------------------------------------------------

examples: chess echo counter dictionary discovery oracle snap-hello-rs

chess: p3-chess

echo: p3-echo

counter: p3-counter

dictionary: p3-dictionary

discovery: p3-discovery

oracle: p3-oracle

snap-hello-rs: p3-snap-hello-rs

p3-chess:
	$(P3_BUILD) \
		--name chess \
		--manifest examples/chess/Cargo.toml \
		--artifact chess \
		--package chess \
		--target-dir $(P3_TARGET_DIR) \
		--output examples/chess/bin/chess-demo.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
		$(P3_RANDOM) $(P3_TRANSPORT) $(P3_ROUTING)

p3-counter:
	$(P3_BUILD) \
		--name counter \
		--manifest examples/counter/Cargo.toml \
		--artifact counter \
		--target-dir $(P3_TARGET_DIR) \
		--output examples/counter/bin/counter.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK)

p3-dictionary:
	$(P3_BUILD) \
		--name dictionary \
		--manifest examples/dictionary/Cargo.toml \
		--artifact dictionary \
		--package dictionary \
		--target-dir $(P3_TARGET_DIR) \
		--output examples/dictionary/bin/dictionary.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) \
		$(P3_SYSTEM_CLOCK) $(P3_INSECURE_SEED) $(P3_TRANSPORT)

dictionary-demo:
	@$(MAKE) --no-print-directory p3-dictionary >/dev/null
	@cargo run --locked -q -p dictionary --example untrusted_dictionary

dictionary-test: dictionary
	cargo test --locked -p dictionary --test untrusted_dictionary

.PHONY: p3-welcome
p3-welcome:
	$(P3_BUILD) \
		--name welcome \
		--manifest examples/welcome/Cargo.toml \
		--artifact welcome \
		--target-dir $(P3_TARGET_DIR) \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
		$(P3_INSECURE_SEED) $(P3_TRANSPORT)
	@mkdir -p examples/welcome/bin
	"$${WASM_TOOLS:-wasm-tools}" strip --all "$(P3_TARGET_DIR)/wasm32-wasip3/release/welcome.wasm" -o examples/welcome/bin/welcome.wasm
	"$${WASM_TOOLS:-wasm-tools}" validate --features all examples/welcome/bin/welcome.wasm

p3-discovery:
	$(P3_BUILD) \
		--name discovery \
		--manifest examples/discovery/Cargo.toml \
		--artifact discovery \
		--package discovery \
		--target-dir $(P3_TARGET_DIR) \
		--output examples/discovery/bin/discovery.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
		$(P3_RANDOM) $(P3_TRANSPORT) $(P3_ROUTING)

p3-echo:
	$(P3_BUILD) \
		--name echo \
		--manifest examples/echo/Cargo.toml \
		--artifact echo \
		--target-dir $(P3_TARGET_DIR) \
		--output examples/echo/bin/echo.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK)

p3-oracle:
	$(P3_BUILD) \
		--name oracle \
		--manifest examples/oracle/Cargo.toml \
		--artifact oracle \
		--target-dir $(P3_TARGET_DIR) \
		--output examples/oracle/bin/oracle.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) \
		$(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) $(P3_RANDOM) \
		$(P3_TRANSPORT) $(P3_ROUTING)

p3-snap-hello-rs:
	$(P3_BUILD) \
		--name snap-hello-rs \
		--manifest examples/snap-hello-rs/Cargo.toml \
		--artifact snap_hello_rs \
		--target-dir $(P3_TARGET_DIR) \
		--output examples/snap-hello-rs/bin/snap-hello-rs.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK)

# --- Publish std namespace to IPFS ------------------------------------------
# Explicit developer target to import the namespace tree and write its CID.
#
# Usage:
#   make publish-std                    # publish and write CID, without pinning
#   make publish-std IPNS_KEY=wetware   # pin durably and publish to IPNS name
#
# Local durable publishes do not prune old pins; remove obsolete local pins
# manually when they are no longer needed.

IPNS_KEY ?=

publish-std: fhs
	@echo "Assembling std namespace tree..."
	$(eval STD_TREE := $(shell mktemp -d))
	@mkdir -p $(STD_TREE)/kernel/bin
	@cp std/kernel/bin/main.wasm $(STD_TREE)/kernel/bin/main.wasm
	@echo "Publishing to IPFS..."
	@CID=$$(ipfs add --pin=false -r --cid-version=1 -Q $(STD_TREE)) && \
		echo "$$CID" > target/std-namespace.cid && \
		echo "  CID: $$CID" && \
		if [ -n "$(IPNS_KEY)" ]; then \
			echo "Pinning and publishing to IPNS key $(IPNS_KEY)..." && \
			ipfs pin add "$$CID" && \
			ipfs name publish --key=$(IPNS_KEY) /ipfs/$$CID; \
		fi
	@rm -rf $(STD_TREE)
	@echo "CID written to target/std-namespace.cid"

# --- Run ---------------------------------------------------------------------

run-kernel: fhs
	cargo run --locked -- boot --fhs-root "$(abspath $(FHS_DIR))"

# --- Clean -------------------------------------------------------------------

clean:
	cargo clean
	rm -f std/kernel/bin/main.wasm
	rm -f std/status/bin/status.wasm
	rm -f std/discovery/bin/discovery.wasm
	rm -f target/owner-policy.wasm
	rm -f examples/welcome/bin/welcome.wasm
	$(MAKE) -C examples/chess clean
	$(MAKE) -C examples/dictionary clean
	$(MAKE) -C examples/echo clean
	$(MAKE) -C examples/counter clean
	$(MAKE) -C examples/discovery clean
	$(MAKE) -C examples/oracle clean
	$(MAKE) -C examples/snap-hello-rs clean

# --- Agent skills ------------------------------------------------------------
# Generate .claude/skills/ from .agents/skills/ (vendor-neutral source of truth).

agent-skills:
	bash .agents/generate.sh

# --- Container ---------------------------------------------------------------

CONTAINER_ENGINE ?= podman
CONTAINER_TAG    ?= wetware:latest

container-build: fhs
	$(CONTAINER_ENGINE) build \
		--build-arg WW_BUILD_GIT_SHA=$$(git rev-parse HEAD) \
		-t $(CONTAINER_TAG) .

container-run:
	$(CONTAINER_ENGINE) run --rm -it -p 8080:8080 $(CONTAINER_TAG)

container-dev: container-build
	$(CONTAINER_ENGINE) run --rm -it \
		-v $(PWD)/config:/app/config:ro \
		-p 8080:8080 $(CONTAINER_TAG)

container-clean:
	$(CONTAINER_ENGINE) rmi $(CONTAINER_TAG) || true

# --- CI checks and fixtures --------------------------------------------------
# Fast CI runs the focused fixture checks. Full CI also runs test-wasm and
# package-check. These targets can be run locally with the same toolchain.

.PHONY: test-p3-fixture test-guest-session-cancel guest-session-cancel-probe
.PHONY: authority-probe gate2b-root-probe routing-key-probe stream-lifecycle-probe
.PHONY: test-wasm verify-fhs package-check

test-p3-fixture:
	bash scripts/check_native_p3_fixture.sh

target/run-command.wasm: tests/fixtures/run-command.c
	mkdir -p target
	"$(WASI_SDK_PATH)/bin/wasm32-wasip3-clang" -O2 -Wall -Werror $< -o $@

guest-session-cancel-probe:
	bash scripts/check_guest_session_cancel.sh --build-only

test-guest-session-cancel:
	bash scripts/check_guest_session_cancel.sh

# Build the disposable real-WASM adversarial guest used by the T1 confinement
# harness. The integration test also builds it on demand in a separate target
# directory so clean CI runs do not depend on a checked-in binary.
authority-probe:
	$(P3_BUILD) \
		--name authority-probe \
		--manifest tests/fixtures/authority-probe/Cargo.toml \
		--artifact authority_probe \
		--target-dir $(CURDIR)/target/authority-probe \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_FILESYSTEM) \
		$(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) $(P3_RANDOM) $(P3_TRANSPORT)

.PHONY: glia-stage-fixtures test-glia-stage
GLIA_P3_IMPORTS = $(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
	$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
	$(P3_INSECURE_SEED)
GLIA_FIXTURE = $(P3_BUILD) --manifest tests/glia/stage/Cargo.toml \
	--artifact glia_stage_fixture --target-dir $(P3_TARGET_DIR) $(GLIA_P3_IMPORTS) $(P3_TRANSPORT)

GLIA_LIBRARY_IMPORTS = $(GLIA_P3_IMPORTS) --allow-import wasi:filesystem/types@0.3.0 --allow-import wasi:filesystem/preopens@0.3.0
.PHONY: glia-stdlib-probe
glia-stdlib-probe:
	$(P3_BUILD) --manifest tests/fixtures/stdlib-probe/Cargo.toml --artifact stdlib_probe \
		--target-dir $(P3_TARGET_DIR) $(GLIA_LIBRARY_IMPORTS) \
		--name stdlib-probe --output target/glia/stdlib-probe.wasm

GLIA_FRONTEND = $(P3_BUILD) --manifest glia/frontend-cell/Cargo.toml --artifact glia_frontend_cell \
	--target-dir $(P3_TARGET_DIR) $(GLIA_LIBRARY_IMPORTS)

GLIA_COMMAND_DRIVER = $(P3_BUILD) --manifest glia/driver-cell/Cargo.toml --artifact glia_driver_cell \
	--target-dir $(P3_TARGET_DIR) $(GLIA_P3_IMPORTS) $(P3_TRANSPORT)
GLIA_ASSEMBLER = $(P3_BUILD) --manifest glia/assembler/Cargo.toml --artifact glia_assembler \
	--target-dir $(P3_TARGET_DIR) $(GLIA_P3_IMPORTS)

.PHONY: glia-shell glia-fhs-tools glia-stage-fixtures
glia-shell:
	$(P3_BUILD) --manifest glia/shell-cell/Cargo.toml --artifact glia_shell_cell \
		--target-dir $(P3_TARGET_DIR) $(GLIA_LIBRARY_IMPORTS) $(P3_TRANSPORT) \
		--name shell --output target/glia/shell.wasm

# Keep guest output serial and shared by stock FHS staging and Glia fixtures.
glia-fhs-tools: glia-shell
	$(GLIA_COMMAND_DRIVER) --name command-driver --output target/glia/command-driver.wasm
	$(GLIA_FRONTEND) --name frontend --output target/glia/frontend.wasm
	$(GLIA_ASSEMBLER) --name assembler --output target/glia/assembler.wasm

glia-stage-fixtures: glia-fhs-tools
	$(GLIA_COMMAND_DRIVER) --features measure --name command-driver-meter --output target/glia/command-driver-meter.wasm
	$(GLIA_FRONTEND) --features measure --name frontend-meter --output target/glia/frontend-meter.wasm
	$(GLIA_ASSEMBLER) --features measure --name assembler-meter --output target/glia/assembler-meter.wasm
	$(GLIA_FIXTURE) --name driver --output target/glia/driver.wasm
	$(GLIA_FIXTURE) --name tool --features tool --output target/glia/tool.wasm

# Both tests build the same Host. Changing sha2 between them also rebuilds
# Cranelift and Wasmtime. Optimize Host hashing and cold component compilation.
GLIA_TEST_PROFILE := --config 'profile.test.package."sha2:0.10".opt-level=3' \
                     --config 'profile.test.package.blake3.opt-level=3' \
                     --config 'profile.test.package.cranelift-codegen.opt-level=1'

# CI builds both harnesses beside the serial guest build. Once both are
# ready, only the stage test and the independent FHS build can overlap.
.PHONY: glia-test-binaries glia-ci-stage glia-ci-fhs glia-fhs-fixtures test-glia-ci
glia-test-binaries:
	cargo test --locked $(GLIA_TEST_PROFILE) -p ww --test glia_stage --test cli_image_update --no-run

glia-ci-stage glia-ci-fhs: glia-stage-fixtures glia-test-binaries

# Keep a single writer to P3_TARGET_DIR and guest output out of libtest's log.
glia-ci-fhs:
	@$(MAKE) -j1 glia-fhs-fixtures >&2

glia-fhs-fixtures: $(filter-out glia-fhs-tools,$(FHS_COMPONENTS))

test-glia-stage: glia-stage-fixtures
test-glia-stage glia-ci-stage:
	cargo test --locked $(GLIA_TEST_PROFILE) -p ww --test glia_stage -- --include-ignored

.PHONY: test-glia-installation
# The test stages its own signed inventories from these component outputs.
test-glia-installation: $(FHS_COMPONENTS) glia-stage-fixtures
test-glia-ci: glia-ci-stage glia-ci-fhs
test-glia-installation test-glia-ci:
	WW_TEST_REQUIRE_KUBO=1 cargo test --locked $(GLIA_TEST_PROFILE) \
		-p ww --test cli_image_update -- \
		--ignored --exact glia_installation::signed_tools_follow_the_running_host_root \
		--test-threads=1 --format pretty --color never

# Disposable local qualification only. Build the ordinary Host separately from
# the test executable so its dependency features match the native Host recipe.
.PHONY: glia-dev-package glia-personal-package glia-production-package
glia-dev-package glia-personal-package:
	@test "$$(uname -sm)" = "Darwin arm64" || { echo "requires macOS ARM64" >&2; exit 1; }
	@set -e; revision=$$(git rev-parse --verify HEAD); \
		test -z "$$(git status --porcelain)" || { echo "requires a clean checkout" >&2; exit 1; }; \
		export WW_BUILD_GIT_SHA="$$revision"; \
		$(MAKE) -j1 host $(FHS_COMPONENTS) glia-stage-fixtures $(if $(filter glia-personal-package,$@),owner-policy policy-cell-only); \
		test "$$(git rev-parse HEAD)" = "$$revision" && test -z "$$(git status --porcelain)" || exit 1; \
		WW_GLIA_DEV_HOST="$(abspath $(or $(CARGO_TARGET_DIR),target))/release/ww" WW_TEST_REQUIRE_KUBO=1 \
		cargo test --locked -p ww --test cli_image_update -- \
		--ignored --exact glia_development::$(if $(filter glia-personal-package,$@),personal::owner_package,disposable_package) --show-output

# Disposable production-path rehearsal: the stock manifest carries the real
# compiler, shell and library sources; the paired Host build pins match its
# signed opt-in source policy and shell artifacts.
glia-production-package:
	@test "$$(uname -sm)" = "Darwin arm64" || { echo "requires macOS ARM64" >&2; exit 1; }
	@set -e; revision=$$(git rev-parse --verify HEAD); \
		test -z "$$(git status --porcelain)" || { echo "requires a clean checkout" >&2; exit 1; }; \
		export WW_BUILD_GIT_SHA="$$revision"; \
		$(MAKE) -j1 $(FHS_COMPONENTS) glia-stage-fixtures glia-source-policy; \
		test "$$(git rev-parse HEAD)" = "$$revision" && test -z "$$(git status --porcelain)" || exit 1; \
		export WW_GLIA_SOURCE_POLICY_SHA256=$$(shasum -a 256 target/glia/source-policy.wasm | cut -d' ' -f1); \
		export WW_GLIA_SHELL_SHA256=$$(shasum -a 256 target/glia/shell.wasm | cut -d' ' -f1); \
		export WW_GLIA_RUN_ACCEPTED=1; \
		unset WW_GLIA_PROGRAM_CID; \
		$(MAKE) -j1 host; \
		test "$$(git rev-parse HEAD)" = "$$revision" && test -z "$$(git status --porcelain)" || exit 1; \
		export WW_GLIA_DEV_HOST="$(abspath $(or $(CARGO_TARGET_DIR),target))/release/ww" WW_TEST_REQUIRE_KUBO=1; \
		for name in \
			glia_development::disposable_package \
			glia_development::source_only_update \
			glia_development::personal::installed_shell::interactive \
			glia_development::personal::installed_shell::host_profile \
			glia_cli::production_stock_package \
			glia_cli::production_missing_frontend \
			glia_cli::owner_without_source_grant; do \
			log="$$(mktemp "$${TMPDIR:-/tmp}/glia-production.XXXXXXXX")"; \
			if ! cargo test --locked $(GLIA_TEST_PROFILE) -p ww --test cli_image_update -- \
				--ignored --exact "$$name" --show-output --test-threads=1 >"$$log" 2>&1; then \
				cat "$$log"; rm -f "$$log"; exit 1; \
			fi; \
			cat "$$log"; \
			if test "$$(grep -Fc "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured;" "$$log")" -ne 1; then \
				rm -f "$$log"; exit 1; \
			fi; \
			rm -f "$$log"; \
		done

.PHONY: test-glia-parser
test-glia-parser:
	$(P3_BUILD) --manifest tests/glia/parser/Cargo.toml --artifact glia-parser-probe \
		--target-dir $(P3_TARGET_DIR) --name glia-parser-probe --output target/glia/parser.wasm \
		$(GLIA_P3_IMPORTS)
	cargo test --locked -p ww --test glia_parser -- --ignored --nocapture

gate2b-root-probe:
	bash tests/fixtures/gate2b-root/build.sh

stream-lifecycle-probe:
	$(P3_BUILD) \
		--name stream-lifecycle-probe \
		--manifest tests/fixtures/stream-lifecycle-probe/Cargo.toml \
		--artifact stream_lifecycle_probe \
		--target-dir $(CURDIR)/target/stream-lifecycle-probe \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
		$(P3_INSECURE_SEED) $(P3_TRANSPORT)

routing-key-probe:
	$(P3_BUILD) \
		--name routing-key-probe \
		--manifest tests/fixtures/routing-key-probe/Cargo.toml \
		--artifact routing_key_probe \
		--target-dir $(CURDIR)/target/routing-key-probe \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
		$(P3_ROUTING)

# Build and validate the first-party guest artifacts used by CI.
discovery-cell-reproducible:
	bash scripts/check_discovery_reproducibility.sh

test-wasm: std examples p3-welcome authority-probe gate2b-root-probe routing-key-probe stream-lifecycle-probe
	bash scripts/check_first_party_wasip3.sh
	bash scripts/check_discovery_reproducibility.sh

verify-fhs:
	cargo run --locked --example stage_fhs -- verify "$(FHS_INVENTORY)" "$(FHS_DIR)"

package-check: fhs discovery-cell
	cargo test --locked --test canonical_package -- --include-ignored

# --- Authenticated remote Executor checkpoint fixtures ----------------------

.PHONY: remote-executor-probes
remote-executor-probes: echo
	$(P3_BUILD) \
		--name remote-executor-cell \
		--manifest tests/fixtures/remote-executor/Cargo.toml \
		--artifact remote_executor_probe \
		--target-dir $(P3_TARGET_DIR) \
		--output target/remote-executor/probe.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_FILESYSTEM) \
		$(P3_INSECURE_SEED) $(P3_TRANSPORT)
	$(P3_BUILD) \
		--name remote-executor-pid0 \
		--manifest tests/fixtures/remote-executor/Cargo.toml \
		--features pid0 \
		--artifact remote_executor_probe \
		--target-dir $(P3_TARGET_DIR) \
		--output target/remote-executor/kernel.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_FILESYSTEM) \
		$(P3_MONOTONIC_CLOCK) $(P3_INSECURE_SEED) $(P3_TRANSPORT)
	$(P3_BUILD) \
		--name remote-executor-worker \
		--manifest tests/fixtures/remote-executor/Cargo.toml \
		--features worker \
		--artifact remote_executor_probe \
		--target-dir $(P3_TARGET_DIR) \
		--output target/remote-executor/worker.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK)
	$(P3_BUILD) \
		--name remote-executor-callback-worker \
		--manifest tests/fixtures/remote-executor/Cargo.toml \
		--features callback-worker \
		--artifact remote_executor_probe \
		--target-dir $(P3_TARGET_DIR) \
		--output target/remote-executor/callback-worker.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
		$(P3_INSECURE_SEED) $(P3_TRANSPORT)
	$(P3_BUILD) \
		--name remote-executor-lifetime-worker \
		--manifest tests/fixtures/remote-executor/Cargo.toml \
		--features lifetime-worker \
		--artifact remote_executor_probe \
		--target-dir $(P3_TARGET_DIR) \
		--output target/remote-executor/lifetime-worker.wasm \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK)

# Isolated PID0 and ordinary policy and delegate Cells for the opt-in proof.
POLICY_PROBE := $(P3_BUILD) --artifact policy_cell_probe \
	--manifest tests/fixtures/policy-cell/Cargo.toml --target-dir $(P3_TARGET_DIR) \
	$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
	$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) \
	$(P3_INSECURE_SEED) $(P3_TRANSPORT)

.PHONY: policy-cell-only policy-cell-probes
policy-cell-only:
	$(POLICY_PROBE) --name policy-cell --output target/policy-cell/policy.wasm $(P3_FILESYSTEM)

policy-cell-probes: policy-cell-only
	$(POLICY_PROBE) --name policy-cell-pid0 --features pid0 --output target/policy-cell/kernel.wasm $(P3_FILESYSTEM)
	$(POLICY_PROBE) --name policy-cell-delegate --features delegate --output target/policy-cell/delegate.wasm $(P3_SYSTEM_CLOCK)

# Installed Tidepool HTTP handler qualification through an operator test PID0
# overlay. The overlay and compositor are test-only composition; production
# PID0 and the installed FHS baseline remain unchanged.
.PHONY: tidepool-http-probes tidepool-http-qualify
TIDEPOOL_HTTP_PROBE := $(P3_BUILD) --artifact tidepool_http_probe \
	--manifest tests/fixtures/tidepool/http/Cargo.toml --target-dir $(P3_TARGET_DIR) \
	$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
	$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
	$(P3_INSECURE_SEED) $(P3_TRANSPORT)

tidepool-http-probes:
	$(TIDEPOOL_HTTP_PROBE) --name tidepool-http-handler --features handler --output target/tidepool-http/handler.wasm
	$(TIDEPOOL_HTTP_PROBE) --name tidepool-http-compositor --features compositor --output target/tidepool-http/compositor.wasm
	$(TIDEPOOL_HTTP_PROBE) --name tidepool-http-pid0 --features pid0 --output target/tidepool-http/kernel.wasm $(P3_FILESYSTEM)

tidepool-http-qualify: fhs tidepool-http-probes
	cargo build --locked --bin ww
	python3 tests/test_tidepool_http.py --binary target/debug/ww --fhs target/fhs --fixture-dir target/tidepool-http
