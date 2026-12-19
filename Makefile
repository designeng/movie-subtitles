.PHONY: dev release install install-local open clean-branches

# make dev                   — run the app in development mode (tauri dev)
# make install               — install the latest GitHub release into /Applications (macOS)
# make install VERSION=0.1.7 — install a specific release
# make open                 — open the installed app (installs the latest release first if missing)
# make install-local         — build the app from source and install it into /Applications (macOS)
# make release               — bump patch (0.1.0 → 0.1.1), commit, tag and push
# make release VERSION=0.2.0 — same, with an explicit version
# Lazy (=) so these are only evaluated when needed. No node required.
CURRENT = $(shell sed -n -E 's/^[[:space:]]*"version": "([^"]+)".*/\1/p' src-tauri/tauri.conf.json | head -1)
VERSION ?= $(shell echo '$(CURRENT)' | awk -F. 'NF == 3 { printf "%d.%d.%d", $$1, $$2, $$3 + 1 }')
TAG = v$(VERSION)

dev:
	pnpm tauri dev

release:
	@test -n "$(strip $(VERSION))" || { echo "VERSION is empty: could not read the current version from src-tauri/tauri.conf.json"; exit 1; }
	@test -z "$$(git status --porcelain)" || { echo "Working tree is not clean"; exit 1; }
	@! git rev-parse -q --verify "refs/tags/$(TAG)" >/dev/null || { echo "Tag $(TAG) already exists"; exit 1; }
	sed -i '' -E '1,10s/"version": "[^"]*"/"version": "$(VERSION)"/' package.json src-tauri/tauri.conf.json
	sed -i '' '1,/^version = /s/^version = ".*"/version = "$(VERSION)"/' src-tauri/Cargo.toml
	cargo update -p movie-subtitles --offline --manifest-path src-tauri/Cargo.toml
	git commit -am "Release $(TAG)"
	git tag $(TAG)
	git push origin HEAD $(TAG)

REPO := designeng/movie-subtitles
APP := /Applications/Movie Subtitles.app
ASSET := Movie.Subtitles_universal.app.tar.gz
ifeq ($(origin VERSION),command line)
DOWNLOAD_URL := https://github.com/$(REPO)/releases/download/v$(VERSION)/$(ASSET)
else
DOWNLOAD_URL := https://github.com/$(REPO)/releases/latest/download/$(ASSET)
endif

install:
	@test "$$(uname)" = Darwin || { echo "make install supports macOS only"; exit 1; }
	@tmp=$$(mktemp -d) && trap 'rm -rf "$$tmp"' EXIT && \
		echo "Downloading $(DOWNLOAD_URL)" && \
		curl -fL "$(DOWNLOAD_URL)" | tar -xz -C "$$tmp" && \
		rm -rf "$(APP)" && \
		mv "$$tmp/Movie Subtitles.app" /Applications/ && \
		xattr -dr com.apple.quarantine "$(APP)" && \
		echo "Installed $(APP) version $$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$(APP)/Contents/Info.plist")"

open:
	@test -d "$(APP)" || $(MAKE) install
	open "$(APP)"

BUNDLE_DIR := src-tauri/target/release/bundle/macos

install-local:
	@test "$$(uname)" = Darwin || { echo "make install-local supports macOS only"; exit 1; }
	pnpm install
	pnpm tauri build --bundles app
	rm -rf "$(APP)"
	cp -R "$(BUNDLE_DIR)/Movie Subtitles.app" /Applications/
	@xattr -dr com.apple.quarantine "$(APP)" 2>/dev/null || true
	@echo "Installed $(APP)"

# Deletes local branches already merged into $(BASE). Only branches whose tip
# is reachable from $(BASE) are selected, so no work is lost; `-D` is used
# because `-d` also compares against the branch's own upstream and refuses
# when the remote copy is stale. Skips main/master, the current branch and
# branches checked out in other worktrees. Squash-merged branches are not
# detected by git; delete those by hand.
# make clean-branches BASE=origin/main
BASE ?= origin/main

clean-branches:
	@set -e; \
	git fetch --prune origin; \
	current=$$(git rev-parse --abbrev-ref HEAD); \
	branches=$$(git for-each-ref --merged "$(BASE)" --format='%(refname:short)' refs/heads \
		| grep -v -x -e main -e master -e "$$current" || true); \
	worktrees=$$(git worktree list --porcelain | sed -n 's|^branch refs/heads/||p'); \
	found=0; \
	for b in $$branches; do \
		if echo "$$worktrees" | grep -q -x -F "$$b"; then \
			echo "Skipping $$b (checked out in a worktree)"; continue; \
		fi; \
		git branch -D "$$b" || echo "Failed to delete $$b"; found=1; \
	done; \
	if [ "$$found" = 0 ]; then echo "No merged local branches to delete."; fi
