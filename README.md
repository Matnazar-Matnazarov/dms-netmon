# dms-netmon — network speed and data usage for DankBar

> A network speed and data-usage widget for [DankMaterialShell](https://danklinux.com/docs/dankmaterialshell/overview), with **dms-netd**, a small Rust daemon that does the accounting. The widget started from the MIT-licensed [gemb0-0/Network-Indicator](https://github.com/gemb0-0/Network-Indicator) and has since been reworked here as an independent project.

A real time network speed and data usage monitor plugin for [DankMaterialShell](https://danklinux.com/docs/dankmaterialshell/overview). It internet speed directly in your DankBar, and automatically tracks your daily data usage!

![Popout with 30-day history](docs/popout-history.png)

## ✨ Features

- 📊 **Live speeds:** Monitor upload & download speeds right in your DankBar.
- 📅 **30-day data usage history:** Persistent tracking of your network data over the past month.
- 🔌 **Smart offline detection:** Differentiates between being disconnected locally versus connected to a router with no outbound internet access.
- ↕️ **Responsive design:** Works flawlessly in both horizontal and vertical DankBars.
- 📈 **Live speed graph:** the last 60 samples of download and upload, with the peak, in the popout.
- 🔎 **Per-day split:** hover a day in the history to see download and upload separately.
- 🔔 **Daily data limit:** desktop notifications at 80% and 100% of a daily budget you set.
- 🧱 **Steady bar:** speeds use tabular digits and a fixed width, so the bar does not shift as numbers change.
- 🦀 **dms-netd service (optional):** accounting in a tiny Rust daemon (≈2.5 MB RAM): keeps counting while the shell restarts, and survives daemon restarts within a boot.
- ⚙️ **Highly configurable:** Pin specific network interfaces, combine or separate speed readouts, and adjust units & polling rates.

## 📦 Installation

### Install

```bash
git clone https://github.com/Matnazar-Matnazarov/dms-netmon.git ~/.config/DankMaterialShell/plugins/dms-netmon
cd ~/.config/DankMaterialShell/plugins/dms-netmon && ./install.sh   # optional: builds and starts dms-netd
dms restart
```

Then open **DMS Settings → Plugins → Scan for Plugins**, enable **Network Indicator**, and add it to your DankBar.

The plugin id is `dmsNetmon`. Earlier builds used `networkIndicator`, which clashes with another plugin in the registry; see the migration note below.

## 🦀 dms-netd (optional, recommended)

`dms-netd` samples `/proc/net/dev` every second and keeps the per-day, per-network history. The plugin reads its state file and falls back to its own sampling when the service is not running, so nothing breaks without it.

```bash
./install.sh   # builds with cargo, installs ~/.local/bin/dms-netd, enables the user service
```

The installer imports the plugin's existing history once. Files:

| Path | What |
|------|------|
| `$XDG_RUNTIME_DIR/dms-netd/state.json` | live state, rewritten every second (tmpfs) |
| `~/.local/share/dms-netd/usage.json` | history, saved every minute and on stop |

It also counts **TCP traffic per application** without root (kernel `sock_diag` + `/proc/<pid>/fd`), shown in the popout as *Apps today*. UDP traffic (QUIC/HTTP3, calls, games) is not attributed to apps; the popout shows it as *Not attributed*.

**Hooks (data saver):** executables in `~/.config/dms-netd/hooks/` run on events: `limit-80`, `limit-100` (the plugin's Daily Data Limit) and `new-day`, with `DMS_NETD_*` variables. See `netd/hooks-examples/` for a data-saver that pauses background sync at the limit and resumes it the next day.

Cost: about 3 MB of RAM and under 0.5% of one CPU core.

Options: `dms-netd --help` (`--interval-ms`, `--iface`, `--keep-days`, `--import`, `--print`).
Stop it any time: `systemctl --user disable --now dms-netd`.

## 🎛️ Settings

You can configure the plugin directly via the DMS Plugin Settings UI:

| Setting | Description | Default |
|---------|-------------|---------|
| **Update Interval** | How often to poll network statistics (1 to 10 seconds). | 2 sec |
| **Interface** | Select a specific network interface to track, or allow the plugin to automatically detect the active connection. | Auto-detect |
| **Display Unit** | Choose how speeds are displayed: Auto, KB/s, or MB/s. | Auto |
| **Display Mode** | **Separate** (show ↑ and ↓ individually) or **Combined** (single total speed). | Separate |
| **Daily Data Limit** | Notify at 80% and 100% of this many GB per day (0 = off). | Off |
| **Use dms-netd Service** | Read speeds and history from dms-netd when it runs. | Enabled |
| **Check Internet Connectivity** | Periodically checks outbound reachability (via NetworkManager or curl probe). Can be toggled off for full privacy. | Enabled |

## 🛠️ How It Works

The plugin intelligently combines Linux's built-in system files with standard networking tools to provide an accurate representation of your network state:

| Component | Source / Tool | Purpose |
|------|--------|---------|
| **Byte Counters** | `/proc/net/dev` | Calculates pure upload/download speed deltas every polling cycle. |
| **Link State** | `/sys/class/net/*/operstate` | Detects physical/local network connections instantly. |
| **Network Name** | `iwgetid` / `iw` / `nmcli` | Fetches the SSID of the currently connected Wi-Fi network. |
| **Internet Check** | `nmcli` / Route Gate / `curl` | Verifies actual internet availability using a layered system: NetworkManager connectivity check, instant default route gate, and a hardened dual-endpoint curl probe (with captive portal detection). |
| **Persistence** | DMS Plugin State API | Saves daily usage per network across reboots within a 30-day rolling window. |

It automatically finds your active network interface by reading the kernel routing table (`/proc/net/route`), ignoring loopback and virtual interfaces (docker, veth, etc.), unless you explicitly pin an interface in the settings.

## 📄 License

MIT

## Migrating from `networkIndicator`

Earlier versions of this widget used the id `networkIndicator`. To move over, rename the entries in your DMS config:

```sh
sed -i 's/"networkIndicator"/"dmsNetmon"/' ~/.config/dms/settings.json ~/.config/dms/plugin_settings.json
ln -sfn "$PWD" ~/.config/dms/plugins/dmsNetmon && rm -f ~/.config/dms/plugins/networkIndicator
dms restart
```
