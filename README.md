# KungOS-LanARCHYX-HUB

Café counter hub. One Linux machine per café, kept out of the Windows iStation
repo so a hub build can never be offered to the game PCs.

- `lanarchyx-hub` is the background service (0.2.0, running on the first hub,
  Rebellion Madhapur, since 2026-12-10). It takes over from the Python wake helper: polls KungOS for Turn on commands and sends
  Wake-on-LAN, and every minute reports the hub's LAN address, SSH key, Newt
  and LAN cache health (cache size, disk free, hit rate from the lancache
  log). Its last state is in `/run/lanarchyx-hub/status.json`. It also guards
  the LAN cache: when the cache cannot serve, it stops the cache DNS so the
  café PCs download directly (see "Failsafe" below).
- `lanarchyx-panel` is the counter window (0.2.0, egui). It reads the
  status file every two seconds: hub address and SSH switch, Newt, the game
  cache (hit rate, size, disk free), the café's PCs with power and hub
  sign-in state, and the last Turn on signals. Its Turn on button sends
  Wake-on-LAN from the counter straight away; it needs no root and never
  talks to KungOS itself, so those Turn ons are not logged on the server.
  The button needs each PC's network card address, which KungOS sends with
  the hub report from KungOS-dj 2026-12-10 on.
- `lanarchyx-common` holds the status file format and Wake-on-LAN, shared by
  both programs.

Server endpoints and portal pages stay in KungOS-dj and KungOS-FE-Team.

## Install on the counter PC

Build with `cargo build --release -p lanarchyx-hub`, copy
`target/release/lanarchyx-hub` to the hub, then:

    sudo ./lanarchyx-hub install

- With the Python wake helper installed, it takes over that helper's server
  and token, stops and removes it, and keeps its hub key
  (`/etc/kungos-hub/id_ed25519`), so the PCs need no new key.
- Otherwise it asks for the wake helper token from the portal (PCs page >
  Hub and Turn on > Add helper, then Copy token in the window). The token is read from stdin, never from
  the command line. `--new-token` replaces a saved one; `--api-base URL`
  points at another server.
- Settings: `/etc/lanarchyx-hub/config.toml` (root only). Container names,
  cache folder and cache log can be changed there.

The counter window, as the counter user:

    sudo install -m 755 lanarchyx-panel /usr/local/bin/
    sudo install -m 644 packaging/lanarchyx-panel.desktop /usr/share/applications/
    cp packaging/lanarchyx-panel.desktop ~/.config/autostart/   # start at sign-in

`lanarchyx-panel --status PATH` reads another status file (for testing).
Screenshot tests render the window with wgpu (software Vulkan is enough);
`UPDATE_SNAPSHOTS=1 cargo test -p lanarchyx-panel` rewrites
`lanarchyx-panel/tests/snapshots`.

Other commands: `lanarchyx-hub status` (last state of the running service),
`sudo lanarchyx-hub report` (the report, not sent), `lanarchyx-hub wake <MAC>`,
`sudo lanarchyx-hub uninstall [--keep-key]`. Logs: `journalctl -u lanarchyx-hub`.

## LAN cache on the hub

`packaging/lancache/` holds the LanCache setup the hub expects: containers
`lancache` and `lancache-dns`, cache under `/srv/lancache/{cache,logs}`.
Copy both files to `/opt/lancache/` (`env.example` as `.env`, set
`LANCACHE_IP` to the hub and `UPSTREAM_DNS` to the café router), then
`sudo docker compose up -d`.

The box's own resolver must give up port 53 first:
`/etc/systemd/resolved.conf.d/no-stub.conf` with `DNSStubListener=no`, and
`/etc/resolv.conf` linked to `/run/systemd/resolve/resolv.conf`.

Storage on the first hub (Rebellion, rem-mad-2026): the HDD is the LVM
volume `vg_lancache/data`, with both SATA SSDs as a write-through
dm-cache in front, XFS, mounted with `nofail` so a dead drive never stops
the box booting. The empty mount point is `chattr +i`, so with the volume
missing nothing can write the cache onto the system disk.

### Failsafe (0.2.0)

Every 20 s the hub checks that the cache storage is mounted and writable
and that `lancache` runs. After two bad checks it stops `lancache-dns`;
the PCs' first DNS server goes silent and Windows moves to the second, the
router (set the router's DHCP to hand out the hub first, the router
second). Downloads then go straight to the internet. After three good
checks it starts the DNS again, but only if the hub stopped it
(`/var/lib/lanarchyx-hub/failsafe-dns-stopped`); a DNS stopped by hand
stays stopped. The state goes out as the cache error: portal Hub tab,
panel ("Problem"), `lanarchyx-hub status`. Settings: `cache_mount`,
`dns_container`, `cache_failsafe = false` to turn it off.

Design: `KungOS-iStation/docs/plans/cafe-hub-remote-access.md`.
