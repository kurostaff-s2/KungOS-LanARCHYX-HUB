#!/usr/bin/env python3
"""Make a hub release on the dev VM: test, build, sign one package, upload it to KungOS as a test build.

  packaging/release.py                 the version in Cargo.toml, from a clean checkout that is on origin/main
  packaging/release.py --no-upload     stop after making target/release/KungOS-Cafe-Hub-<version>.hubpkg
  packaging/release.py --pack DIR VERSION OUT     only sign two programs that are already built (for tests)

The package: lanarchyx-hub/src/package.rs. Nothing reaches a hub until an admin promotes it on the portal's Apps page.
"""
import hashlib
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.request
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
KEYS = Path.home() / '.config/kuro'
SIGNING_KEY = Path(os.environ.get('HUB_SIGNING_KEY', KEYS / 'cafe-hub-signing.pem'))
PUBLISH_KEY = KEYS / 'cafe-hub-publish.key'
UPLOAD = 'https://os.kurocadence.com/api/v1/shared/apps/releases/upload'
FILES = ('lanarchyx-hub', 'lanarchyx-panel')


def run(*cmd, **kw):
    print('+', *cmd, flush=True)
    return subprocess.run(cmd, cwd=ROOT, check=True, **kw)


def git(*args):
    return subprocess.run(('git', *args), cwd=ROOT, check=True, capture_output=True, text=True).stdout.strip()


def pack(folder: Path, version: str, out: Path):
    files = [(name, (folder / name).read_bytes()) for name in FILES]
    manifest = json.dumps({'app': 'cafe-hub', 'version': version, 'files': [
        {'name': n, 'size': len(b), 'sha256': hashlib.sha256(b).hexdigest()} for n, b in files]}).encode()
    payload = len(manifest).to_bytes(4, 'big') + manifest + b''.join(b for _, b in files)
    # openssl signs Ed25519 from a file only
    signed = out.with_suffix('.tosign')
    try:
        signed.write_bytes(b'KungOS cafe hub package v1\0' + payload)
        signature = subprocess.run(
            ['openssl', 'pkeyutl', '-sign', '-rawin', '-inkey', str(SIGNING_KEY), '-in', str(signed)],
            check=True, capture_output=True).stdout
    finally:
        signed.unlink(missing_ok=True)
    assert len(signature) == 64
    out.write_bytes(b'LHUBPKG1' + signature + payload)


def upload(package: Path, version: str, commit: str, notes: str):
    data = package.read_bytes()
    edge = uuid.uuid4().hex
    fields = {'app': 'cafe-hub', 'version': version, 'sha256': hashlib.sha256(data).hexdigest(),
              'commit': commit, 'notes': notes}
    body = b''.join(f'--{edge}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode()
                    for k, v in fields.items())
    body += (f'--{edge}\r\nContent-Disposition: form-data; name="file"; filename="{package.name}"\r\n'
             'Content-Type: application/octet-stream\r\n\r\n').encode() + data + f'\r\n--{edge}--\r\n'.encode()
    req = urllib.request.Request(UPLOAD, data=body, headers={
        'Authorization': f'Bearer {PUBLISH_KEY.read_text().strip()}', 'User-Agent': 'lanarchyx-hub-release',
        'Content-Type': f'multipart/form-data; boundary={edge}'})
    try:
        with urllib.request.urlopen(req, timeout=300) as r:
            json.load(r)
    except urllib.error.HTTPError as e:
        sys.exit(f'Not uploaded: HTTP {e.code} {e.read().decode(errors="replace")[:500]}')
    print(f'Uploaded {version}. Promote it on the portal: Apps > Releases > KungOS Cafe Hub.')


def main():
    args = sys.argv[1:]
    if args[:1] == ['--pack']:
        return pack(Path(args[1]), args[2], Path(args[3]))
    if args not in ([], ['--no-upload']):
        sys.exit(__doc__)
    sending = not args
    if os.uname().nodename == 'kungos-server':
        sys.exit('Not on production: build on the dev VM (kungos-dev).')
    version = re.search(r'^version = "([^"]+)"', (ROOT / 'Cargo.toml').read_text(), re.M).group(1)
    commit = git('rev-parse', 'HEAD')
    if sending:
        git('fetch', '-q', 'origin')
        if git('status', '--porcelain'):
            sys.exit('There are changes that are not committed: a release is a commit.')
        if subprocess.run(['git', 'merge-base', '--is-ancestor', commit, 'origin/main'], cwd=ROOT).returncode:
            sys.exit('This commit is not on origin/main yet: push it first.')
        if not PUBLISH_KEY.exists():
            sys.exit(f'{PUBLISH_KEY} is missing: make a key on the portal (Apps > Publish keys, KungOS Cafe Hub).')
    cargo = str(Path.home() / '.cargo/bin/cargo')
    capped = ('systemd-run', '--user', '--scope', '-q', '-p', 'MemoryMax=5G', cargo)
    run(*capped, 'test', '-q', '-j4', '-p', 'lanarchyx-common', '-p', 'lanarchyx-hub')
    run(*capped, 'build', '-q', '--release', '--locked', '-j4', '-p', 'lanarchyx-hub', '-p', 'lanarchyx-panel')
    built = ROOT / 'target/release'
    out = built / f'KungOS-Cafe-Hub-{version}.hubpkg'
    pack(built, version, out)
    run(str(built / 'lanarchyx-hub'), 'check-package', str(out))
    print(f'{out} ({out.stat().st_size / 1e6:.1f} MB)')
    if sending:
        upload(out, version, commit, git('log', '-1', '--format=%B'))


main()
