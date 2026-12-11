#!/usr/bin/env bash
# Builds dms-netd, installs it for the current user, imports the plugin's existing
# history once, and starts the service. Safe to run again to upgrade.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
bin_dir="${HOME}/.local/bin"
unit_dir="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
plugin_state="${XDG_STATE_HOME:-$HOME/.local/state}/dms/plugins/networkIndicator_state.json"   # state written by earlier versions
usage_file="${XDG_DATA_HOME:-$HOME/.local/share}/dms-netd/usage.json"

command -v cargo >/dev/null || { echo "cargo not found: install rustup or the rust package" >&2; exit 1; }

echo ">> building dms-netd"
cargo build --release --quiet --manifest-path "$here/netd/Cargo.toml"

echo ">> installing to $bin_dir"
install -Dm755 "$here/netd/target/release/dms-netd" "$bin_dir/dms-netd"
install -Dm644 "$here/netd/systemd/dms-netd.service" "$unit_dir/dms-netd.service"

if [[ -f "$plugin_state" && ! -f "$usage_file" ]]; then
    echo ">> importing existing history from $plugin_state"
    "$bin_dir/dms-netd" --import "$plugin_state"
fi

systemctl --user daemon-reload
systemctl --user enable dms-netd.service >/dev/null
systemctl --user restart dms-netd.service
sleep 1
systemctl --user --no-pager --lines=0 status dms-netd.service | head -3
echo ">> done. The plugin switches to dms-netd automatically."
