# KungOS-LanARCHYX-HUB

Café counter hub. One Linux machine per café, kept out of the Windows iStation
repo so a hub build can never be offered to the game PCs.

- `lanarchyx-hub` is the background service. It will poll KungOS, send
  Wake-on-LAN, and report connector and cache health.
- `lanarchyx-panel` is the counter window. It will show hub status, the PCs
  on the LAN, and cache stats.

Neither program does that work yet. Server endpoints and portal pages stay in
KungOS-dj and KungOS-FE-Team.

Design: `KungOS-iStation/docs/plans/cafe-hub-remote-access.md`.
