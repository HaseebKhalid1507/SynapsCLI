"""Fail closed before hosting Synaps' immutable GitHub release (Ubuntu 22.04)."""
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys


# Independent of the generated plan: a dropped target must not shrink this gate.
ARCHIVES = {
    'source.tar.gz',
    'synaps-aarch64-apple-darwin.tar.gz',
    'synaps-aarch64-unknown-linux-gnu.tar.gz',
    'synaps-x86_64-apple-darwin.tar.gz',
    'synaps-x86_64-unknown-linux-gnu.tar.gz',
    'synaps-x86_64-unknown-linux-musl.tar.gz',
    'synaps-x86_64-pc-windows-msvc.zip',
}
INSTALLERS = {'synaps-installer.sh', 'synaps-installer.ps1'}


def require(condition, reason):
    if not condition:
        raise SystemExit(f'Release blocked: {reason}')


def verify(root, tag, kind):
    manifest = json.loads((root / 'dist-manifest.json').read_text())
    require(manifest['announcement_tag'] == tag, 'manifest tag mismatch')
    require(kind in ('true', 'false'), 'missing prerelease flag')
    prerelease = kind == 'true'
    require(manifest['announcement_is_prerelease'] is prerelease, 'prerelease flag mismatch')
    version = tag.removeprefix('v')
    require(('-' in version.split('+')[0]) == prerelease, 'tag and prerelease flag disagree')
    release, = manifest['releases']
    require(release['app_name'] == 'synaps' and release['app_version'] == version, 'wrong release')
    expected = ARCHIVES | {name + '.sha256' for name in ARCHIVES} | INSTALLERS | {'sha256.sum'}
    require(set(manifest['artifacts']) == expected, 'unexpected cargo-dist artifact list')
    expected.add('dist-manifest.json')
    if not prerelease:
        require(re.fullmatch(r'v\d+\.\d+\.\d+', tag), 'invalid stable tag')
        deb = f'synaps_{version}-1_amd64.deb'
        expected.add(deb)
    actual = {p.name for p in root.iterdir()}
    require(actual == expected, f'missing {sorted(expected - actual)}, extra {sorted(actual - expected)}')
    for p in root.iterdir():
        require(not p.is_symlink() and p.is_file() and p.stat().st_size, f'bad or empty asset {p.name}')
    for name in INSTALLERS:
        require(f'/SynapsCLI/releases/download/{tag}' in (root / name).read_text(), f'wrong installer: {name}')
    sums = []
    for name in sorted(ARCHIVES):
        digest = hashlib.sha256((root / name).read_bytes()).hexdigest()
        require(manifest['artifacts'][name]['checksums']['sha256'] == digest, f'bad digest for {name}')
        line = f'{digest} *{name}'
        require((root / (name + '.sha256')).read_text().strip() == line, f'bad checksum file for {name}')
        sums.append(line)
    require(sorted((root / 'sha256.sum').read_text().strip().splitlines()) == sorted(sums), 'bad sha256.sum')
    if not prerelease:
        for field, value in [('Package', 'synaps'), ('Version', version + '-1'), ('Architecture', 'amd64')]:
            got = subprocess.check_output(['dpkg-deb', '-f', root / deb, field], text=True).strip()
            require(got == value, f'wrong Debian {field}: {got}')
    print(f'Validated {len(expected)} assets for {tag}')


if __name__ == '__main__':
    verify(Path(sys.argv[1]), sys.argv[2], sys.argv[3])
