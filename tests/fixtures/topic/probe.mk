# Load after the repository Makefile to reuse its P3 build and import checks.
.PHONY: topic-probe
topic-probe:
	$(P3_BUILD) \
		--name topic-probe \
		--manifest tests/fixtures/topic/Cargo.toml \
		--artifact topic_probe \
		--target-dir $(P3_TARGET_DIR) \
		$(P3_CLI_ENV) $(P3_CLI_TYPES) $(P3_STDIN) $(P3_STDOUT) $(P3_STDERR) \
		$(P3_TERMINAL_IN) $(P3_TERMINAL_OUT) $(P3_MONOTONIC_CLOCK) $(P3_SYSTEM_CLOCK) \
		$(P3_INSECURE_SEED) $(P3_TRANSPORT)

.PHONY: topic-fanout
topic-fanout: topic-probe discovery-cell
	TOPIC_WASM="$(abspath $(P3_TARGET_DIR))/wasm32-wasip3/release/topic_probe.wasm" \
	DISCOVERY_WASM="$(abspath std/discovery/bin/discovery.wasm)" \
		cargo test --locked --manifest-path tests/fixtures/topic/host/Cargo.toml --test fanout -- --format pretty --color never --test-threads=1

.PHONY: topic-pressure
topic-pressure: topic-probe
	TOPIC_WASM="$(abspath $(P3_TARGET_DIR))/wasm32-wasip3/release/topic_probe.wasm" \
		cargo test --locked --manifest-path tests/fixtures/topic/host/Cargo.toml --test fanout pressure:: -- --nocapture --test-threads=1
