BINDIR ?= $(HOME)/bin
CONFIGDIR ?= $(HOME)/.config/cpit-hud

.PHONY: all build install install-config verify

all: install

build:
	cargo build --release

install: build install-config
	mkdir -p "$(BINDIR)"
	install -m 0755 target/release/cpit-hud "$(BINDIR)/cpit-hud"
	@echo "Installed cpit-hud to $(BINDIR)/cpit-hud"

install-config:
	mkdir -p "$(CONFIGDIR)/templates"
	@for f in examples/*.yaml; do \
		base="$$(basename "$$f")"; \
		dest="$(CONFIGDIR)/$$base"; \
		if [ ! -e "$$dest" ]; then \
			cp "$$f" "$$dest"; \
			echo "Copied sample config to $$dest"; \
		else \
			echo "Preserved existing $$dest"; \
		fi; \
	done

verify:
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cargo test
