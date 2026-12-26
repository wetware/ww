# Untrusted dictionary client — least-authority demonstration
#
# Usage: make -C examples/dictionary

ROOT := ../..

.PHONY: all demo test clean

all:
	$(MAKE) -C $(ROOT) p3-dictionary

demo:
	$(MAKE) -C $(ROOT) dictionary-demo

test:
	$(MAKE) -C $(ROOT) dictionary-test

clean:
	rm -f bin/dictionary.wasm
