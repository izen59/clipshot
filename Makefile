SHELL := /bin/bash

.PHONY: help core-check core-test core-clippy build clippy fmt fmt-check doctor models llama install

help:
	@echo "core-check    cargo check without GTK (works before apt deps)"
	@echo "core-test     cargo test the core library (works before apt deps)"
	@echo "core-clippy   clippy the core library"
	@echo "build         release build with the GTK UI"
	@echo "clippy        clippy all targets including the GUI"
	@echo "fmt           format all Rust code"
	@echo "fmt-check     check formatting"
	@echo "doctor        print detected versions and model/runtime status"
	@echo "models        download OCR + embedder models (~855 MiB)"
	@echo "llama         download the pinned llama.cpp prebuilt binary"
	@echo "install       install binary, extension, service and default config"

core-check:
	cargo check --lib --no-default-features

core-test:
	cargo test --lib --no-default-features

core-clippy:
	cargo clippy --lib --no-default-features -- -D warnings

build:
	cargo build --release --features gui

clippy:
	cargo clippy --all-targets --features gui -- -D warnings

fmt:
	cargo fmt --all

fmt-check:
	cargo fmt --all -- --check

doctor:
	cargo run --features gui -- --doctor

models:
	./scripts/fetch-models.sh

llama:
	./scripts/fetch-llama.sh

install:
	./scripts/install.sh
