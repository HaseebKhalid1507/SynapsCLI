"""Offline regression checks for the tag-only steps, run on PRs too."""
import hashlib
import json
import os
from pathlib import Path
import runpy
import subprocess
from tempfile import TemporaryDirectory
import unittest


HERE = Path(__file__).resolve().parent
assets = runpy.run_path(str(HERE / 'release-assets.py'))


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_source(self):
        # Stub only the download; check real git archive metadata and bytes.
        archive = self.root / 'tag.tar.gz'
        subprocess.run(['git', 'archive', '--format=tar.gz', '--prefix=SynapsCLI-1.2.3/',
                        '-o', archive, 'HEAD', 'Cargo.toml'], check=True)
        script = '''
        curl() {
            [[ " $* " == *" --fail "* ]] || exit 90
            while [[ $1 != --output ]]; do shift; done
            cp "$FIXTURE" "$2"
            return "$RESULT"
        }
        source "$1" v1.2.3
        '''

        def check(result=0):
            return subprocess.run(['bash', '-c', script, 'bash', HERE / 'release-source.sh'],
                                  env=dict(os.environ, FIXTURE=str(archive), RESULT=str(result)),
                                  text=True, capture_output=True, timeout=15)

        ok = check()
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertEqual(ok.stdout.strip(), hashlib.sha256(archive.read_bytes()).hexdigest())
        self.assertEqual(check(22).returncode, 22)  # curl --fail, even with a file on disk
        archive.write_bytes(archive.read_bytes()[:-8])
        self.assertNotEqual(check().returncode, 0)
        archive.write_text('<html>unavailable</html>')
        self.assertNotEqual(check().returncode, 0)

    def test_assets(self):
        # Make a small Debian package with real metadata, no network or Rust.
        pkg = self.root / 'pkg'
        (pkg / 'DEBIAN').mkdir(parents=True)
        (pkg / 'DEBIAN/control').write_text('Package: synaps\nVersion: 1.2.3-1\nArchitecture: amd64\n'
                                           'Maintainer: Test <test@example.org>\nDescription: Test\n')
        root = self.root / 'files'
        root.mkdir()
        deb = root / 'synaps_1.2.3-1_amd64.deb'
        subprocess.run(['dpkg-deb', '--build', pkg, deb], check=True)
        archive = root / 'source.tar.gz'
        for name in assets['ARCHIVES']:
            (root / name).write_text(name)
        for name in assets['INSTALLERS']:
            (root / name).write_text('/SynapsCLI/releases/download/v1.2.3')
        artifacts = {p.name: {} for p in root.iterdir() if p != deb}
        sums = []
        for name in assets['ARCHIVES']:
            digest = hashlib.sha256((root / name).read_bytes()).hexdigest()
            artifacts[name]['checksums'] = {'sha256': digest}
            line = f'{digest} *{name}\n'
            (root / (name + '.sha256')).write_text(line)
            artifacts[name + '.sha256'] = {}
            sums.append(line)
        (root / 'sha256.sum').write_text(''.join(sums))
        artifacts['sha256.sum'] = {}

        def verify(version='1.2.3', prerelease=False):
            (root / 'dist-manifest.json').write_text(json.dumps({
                'announcement_tag': 'v' + version, 'announcement_is_prerelease': prerelease,
                'releases': [{'app_name': 'synaps', 'app_version': version}], 'artifacts': artifacts,
            }))
            assets['verify'](root, 'v' + version, str(prerelease).lower())

        verify()
        self.assertEqual(len(list(root.iterdir())), 19)
        archive.write_text('corrupt')
        with self.assertRaisesRegex(SystemExit, 'bad digest'):
            verify()
        archive.write_text(archive.name)
        deb.unlink()
        with self.assertRaisesRegex(SystemExit, 'missing'):
            verify()
        with self.assertRaisesRegex(SystemExit, 'disagree'):
            verify(prerelease=True)
        for name in assets['INSTALLERS']:
            (root / name).write_text('/SynapsCLI/releases/download/v1.2.3-rc.1')
        verify('1.2.3-rc.1', True)
        archive.unlink()
        del artifacts[archive.name]
        with self.assertRaisesRegex(SystemExit, 'artifact list'):
            verify('1.2.3-rc.1', True)


if __name__ == '__main__':
    unittest.main()
