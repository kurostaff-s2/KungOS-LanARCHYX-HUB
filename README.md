# KungOS-LanARCHYX-HUB

Café counter hub. One Linux machine per café, kept out of the Windows iStation
repo so a hub build can never be offered to the game PCs.

- `lanarchyx-hub` is the background service (built, 0.1.0). It takes over from
  the Python wake helper: polls KungOS for Turn on commands and sends
  Wake-on-LAN, and every minute reports the hub's LAN address, SSH key, Newt
  and LAN cache health (cache size, disk free, hit rate from the lancache
  log). Its last state is in `/run/lanarchyx-hub/status.json`.
- `lanarchyx-panel` is the counter window. Not built yet: it will show hub
  status, the PCs on the LAN, and cache stats, reading the status file.

Server endpoints and portal pages stay in KungOS-dj and KungOS-FE-Team.

## Install on the counter PC

Build with `cargo build --release -p lanarchyx-hub`, copy
`target/release/lanarchyx-hub` to the hub, then:

    sudo ./lanarchyx-hub install

- With the Python wake helper installed, it takes over that helper's server
  and token, stops and removes it, and keeps its hub key
  (`/etc/kungos-hub/id_ed25519`), so the PCs need no new key.
- Otherwise it asks for the wake helper token from the portal (PCs page >
  Hub and Turn on > Add helper). The token is read from stdin, never from
  the command line. `--new-token` replaces a saved one; `--api-base URL`
  points at another server.
- Settings: `/etc/lanarchyx-hub/config.toml` (root only). Container names,
  cache folder and cache log can be changed there.

Other commands: `lanarchyx-hub status` (last state of the running service),
`sudo lanarchyx-hub report` (the report, not sent), `lanarchyx-hub wake <MAC>`,
`sudo lanarchyx-hub uninstall [--keep-key]`. Logs: `journalctl -u lanarchyx-hub`.

Design: `KungOS-iStation/docs/plans/cafe-hub-remote-access.md`.
