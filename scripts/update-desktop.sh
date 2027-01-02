#!/usr/bin/env bash
# Refresh the shell and Settings without reinstalling the desktop session.
# Pass --ai-preview to show Ferron AI outside Ferron OS. It also installs ferron-ai
# and adds the Super+Alt, Super+Alt+C and Super+Alt+Space shortcuts to your Ferron config if missing.
# The choice is remembered in ~/.config/ferron/ai-preview. Delete that file to undo it.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
features=()
preview=false
case "${1:-}" in
    "") ;;
    --ai-preview) features=(--features ai-preview); preview=true ;;
    *) echo "Usage: $0 [--ai-preview]" >&2; exit 2 ;;
esac
marker="${XDG_CONFIG_HOME:-$HOME/.config}/ferron/ai-preview"
if [[ -e "$marker" ]]; then features=(--features ai-preview); preview=true; fi
cargo_cmd=(cargo)
if command -v rtk >/dev/null; then cargo_cmd=(rtk cargo); fi

# Settings has its own workspace. The root target may contain an obsolete copy.
build() {
    local project=$1 package=$2
    "${cargo_cmd[@]}" build --locked --release --manifest-path "$project/Cargo.toml" \
        --target-dir "$project/target" -p "$package" --bin "$package" "${features[@]}"
}

build . ferron-shell
build crates/ferron-settings ferron-settings
binaries=(target/release/ferron-shell crates/ferron-settings/target/release/ferron-settings)
if $preview; then
    features=()
    build . ferron-ai
    binaries+=(target/release/ferron-ai)
    # The helper that finds and opens apps for Ferron AI.
    "${cargo_cmd[@]}" build --locked --release -p ferron-services --bin ferron-apps
    binaries+=(target/release/ferron-apps)
fi

for binary in "${binaries[@]}"; do
    if [[ ! -x "$binary" ]]; then
        echo "Missing executable $binary. Installation stopped." >&2
        exit 1
    fi
done

bin="$HOME/.local/bin"
install -d "$bin"
install -m755 "${binaries[@]}" "$bin/"
if $preview; then install -d "$(dirname "$marker")"; touch "$marker"; fi
systemctl --user restart ferron-shell.service

# Add shortcuts last. Shells without --island would start a second desktop.
# Arguments: the shell option, a readable name and the line for the binds section.
add_shortcut() {
    local option=$1 name=$2 bind=$3
    local config="${XDG_CONFIG_HOME:-$HOME/.config}/ferron/config.kdl" new
    [[ -f "$config" ]] || return 0
    # Done already, or moved to another key by hand.
    if grep -- "\"$option\"" "$config" | grep -qv '^ *Ctrl+Alt '; then return 0; fi
    new=$(mktemp)
    awk -v option="$option" -v bind="    $bind" \
        'option == "--island" && /^ *Ctrl\+Alt .*"--island"/ { next } { print } /^binds[ \t]*\{[ \t]*$/ && !done { print bind; done = 1 }' "$config" >"$new"
    if grep -q -- "\"$option\"" "$new" && ferron validate -c "$new" >/dev/null 2>&1; then
        # Keep the oldest backup.
        [[ -e "$config.before-island" ]] || cp -p "$config" "$config.before-island"
        cat "$new" >"$config"
        echo "Added the $name shortcut. Backup: $config.before-island"
    else
        echo "Could not add the $name shortcut. Add it to $config yourself." >&2
    fi
    rm -f "$new"
}
if $preview; then
    add_shortcut --island Super+Alt \
        "Super+Alt hotkey-overlay-title=\"Ask Ferron AI\" { release { spawn \"$bin/ferron-shell\" \"--island\"; }; }"
    add_shortcut --island-code Super+Alt+C \
        "Super+Alt+C repeat=false hotkey-overlay-title=\"Claude Code Sessions\" { spawn \"$bin/ferron-shell\" \"--island-code\"; }"
    add_shortcut --island-speak Super+Alt+Space \
        "Super+Alt+Space repeat=false hotkey-overlay-title=\"Hear or Stop Ferron AI\" { spawn \"$bin/ferron-shell\" \"--island-speak\"; }"
fi
add_shortcut --emoji Super+Ctrl+Space \
    "Super+Ctrl+Space repeat=false hotkey-overlay-title=\"Pick Emoji\" { spawn \"$bin/ferron-shell\" \"--emoji\"; }"
echo "Updated Ferron Shell and Settings. Close and reopen Settings to load the new version."
