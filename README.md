# KungOS-LanARCHYX-HUB

Café counter hub. One Linux machine per café, kept out of the Windows iStation
repo so a hub build can never be offered to the game PCs.

- `lanarchyx-hub` is the background service. It takes over from the Python wake helper: polls KungOS for Turn on commands and sends
  Wake-on-LAN, and every minute reports the hub's LAN address, SSH key, Newt
  and LAN cache health (cache size, disk free, hit rate from the lancache
  log). Its last state is in `/run/lanarchyx-hub/status.json`. It also guards
  the LAN cache: when the cache cannot serve, it stops the cache DNS so the
  café PCs download directly (see "Failsafe" below).
- `lanarchyx-panel` is the counter window (egui). It reads the
  status file every two seconds: hub address and SSH switch, Newt, the game
  cache (hit rate, size, disk free), the café's PCs, what is wrong with the
  network, and the last Power on signals. Its Power on button sends
  Wake-on-LAN from the counter straight away; it needs no root and never
  talks to KungOS itself, so those are not logged on the server.
  Advanced settings (off at every start) shows SSH and a network test per PC.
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

## Updates (0.6.0)

A hub installs new versions itself (0.6.1 was the first); 0.5.0 and older need `install` by hand once more.

1. Raise the version in `Cargo.toml`, commit, push to `main`.
2. On the dev VM: `packaging/release.py`. It tests, builds, signs one package and uploads it to KungOS as a test build.
   `--no-upload` stops before the upload.
3. An admin promotes it on the portal: Apps > Releases > KungOS Cafe Hub.
4. Each hub installs it between 06:00 and 09:00, or at once with Install now (PCs page > Hub and Turn on).

The hub checks the signature against the key in `package.rs`, keeps the old programs in
`/var/lib/lanarchyx-hub/update/previous`, and goes back to them when KungOS does not answer the new version within
5 minutes (`update.rs`). The portal and `lanarchyx-hub status` say how it went. A version that failed is tried once
more the next day, then only when asked. Going back to an older version on the portal does nothing on a hub that has
the newer one: release a higher version instead.

The signing key is `~/.config/kuro/cafe-hub-signing.pem` and the upload key `~/.config/kuro/cafe-hub-publish.key`, both
on the dev VM only. Without the signing key, hubs need a version with a new key installed by hand.
Log on the hub: `journalctl -u lanarchyx-hub -u lanarchyx-hub-update`.

## Network checks, tests and SSH to one PC (0.4.0)

- **Checks**, every 30 s (`netwatch.rs`): the hub's cable, router, internet, DNS; a cable loop
  (one broadcast frame that comes back); a second router handing out addresses (every 5 min); two
  machines on one address; a PC that is on the network but not reaching KungOS (after 5 min). From
  KungOS: a PC with two cables on the café network. They only look, and change nothing. Shown in the
  window, on the portal's Hub tab and in the journal; `sudo lanarchyx-hub network` runs them once.
- **Internet lines** (0.5.0): packet loss on ACT, Airtel and Excitel, as KungOS reads it from the firewall, comes
  with the answer to the minute report and is listed with the checks. The hub cannot measure this: its own traffic
  goes out on one line only. Limits and email addresses: portal, PCs page > Hub and Turn on.
- **Speed test**: `lanarchyx-hub speedtest`, or the window. About 15 s, uses the whole line.
- **PC test**: the PC (iStation 0.2.78) measures its way to port 7780 on the hub and the internet.
  `install` opens that port in ufw for the café's /24 only; the service refuses other networks too.
- **SSH to one PC**: an admin (cafe.stations 3) picks their name and enters their staff PIN; KungOS
  checks it. While the café's own SSH switch is on, single PCs cannot be switched.
- The window asks the service over `/run/lanarchyx-hub/panel.sock`. The token stays with the service.

## LAN cache on the hub

New café: format the cache drive, mount it at `/srv/lancache` (in `/etc/fstab`
with `nofail`), then

    sudo ./lanarchyx-hub install --cache     # hub and cache in one go
    sudo lanarchyx-hub cache setup           # or the cache later
    sudo lanarchyx-hub cache check           # test it, any time

`cache setup` installs Docker if missing (Ubuntu/Debian), frees port 53 from
systemd-resolved, works out the hub's address, the router and the cache size,
writes `/opt/lancache/{docker-compose.yml,.env}`, starts the containers
`lancache` and `lancache-dns` and tests them. It never formats or mounts a
drive; `--on-system-disk` keeps the cache on the system disk instead. Run again
on a hub that has the cache, it keeps the settings and corrects the addresses.

Then on the café router, which the hub cannot change: reserve the hub's
address, and hand out DNS 1 = the hub, DNS 2 = the router. `cache check` says
whether that is done.

### Addresses (0.3.0)

Every 20 s the hub compares the running containers' `LANCACHE_IP` with its own
address and asks `UPSTREAM_DNS` for a name. A wrong hub address, or an upstream
that does not answer while the router (or a DNS server the router's DHCP gave)
does, is corrected in `.env` after three equal checks and the containers are
made again. While the hub address is wrong, the failsafe keeps the cache DNS
stopped. An upstream that works is left alone, also when it is not the router.
`cache_auto_address = false` turns this off; `cache_setup_dir` is the folder.

Storage on the first hub (Rebellion, rem-mad-2026): the HDD is the LVM
volume `vg_lancache/data`, with both SATA SSDs as a write-through
dm-cache in front, XFS, mounted with `nofail` so a dead drive never stops
the box booting. The empty mount point is `chattr +i`, so with the volume
missing nothing can write the cache onto the system disk.

### Failsafe (0.2.0)

Every 20 s the hub checks that the cache storage is mounted and writable,
that `lancache` runs and that the cache is set up for this hub's address. After two bad checks it stops `lancache-dns`;
the PCs' first DNS server goes silent and Windows moves to the second, the
router (set the router's DHCP to hand out the hub first, the router
second). Downloads then go straight to the internet. After three good
checks it starts the DNS again, but only if the hub stopped it
(`/var/lib/lanarchyx-hub/failsafe-dns-stopped`); a DNS stopped by hand
stays stopped. The state goes out as the cache error: portal Hub tab,
panel ("Problem"), `lanarchyx-hub status`. Settings: `cache_mount`,
`dns_container`, `cache_failsafe = false` to turn it off.

Design: `KungOS-iStation/docs/plans/cafe-hub-remote-access.md`.
