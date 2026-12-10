#!/usr/bin/env python3
"""Collect Tauri bundles and the CLI into unambiguous, versioned release assets."""
import argparse
import pathlib
import shutil
import tarfile
import zipfile

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('version')
parser.add_argument('target', choices=[
    'aarch64-apple-darwin', 'x86_64-apple-darwin',
    'x86_64-unknown-linux-gnu', 'aarch64-unknown-linux-gnu',
    'x86_64-pc-windows-msvc',
])
args = parser.parse_args()
root = pathlib.Path(__file__).resolve().parent.parent
build = root / 'target' / args.target / 'release'
out = root / 'release-files'
out.mkdir(exist_ok=True)
windows = args.target.endswith('windows-msvc')
files = [build / ('marco.exe' if windows else 'marco'),
         root / 'LICENSE-MIT', root / 'LICENSE-APACHE', root / 'README.md']
for file in files:
    if not file.is_file():
        raise FileNotFoundError(file)
archive = out / f'marco-{args.version}-{args.target}'
if windows:
    with zipfile.ZipFile(f'{archive}.zip', 'w', zipfile.ZIP_DEFLATED) as bundle:
        for file in files:
            bundle.write(file, file.name)
else:
    with tarfile.open(f'{archive}.tar.gz', 'w:gz') as bundle:
        for file in files:
            bundle.add(file, arcname=file.name)


def only(pattern):
    matches = list((build / 'bundle').glob(pattern))
    if len(matches) != 1:
        raise RuntimeError(f'Expected one {pattern}, found {matches}')
    return matches[0]


prefix = f'marco-desktop-{args.version}-{args.target}'
if args.target.endswith('apple-darwin'):
    shutil.copy2(only('dmg/*.dmg'), out / f'{prefix}.dmg')
    app = only('macos/*.app')
    with tarfile.open(out / f'{prefix}.app.tar.gz', 'w:gz') as bundle:
        bundle.add(app, arcname=app.name)
elif windows:
    shutil.copy2(only('nsis/*.exe'), out / f'{prefix}-setup.exe')
elif args.target == 'x86_64-unknown-linux-gnu':
    shutil.copy2(only('appimage/*.AppImage'), out / f'{prefix}.AppImage')
    shutil.copy2(only('deb/*.deb'), out / f'{prefix}.deb')
print('\n'.join(str(file.relative_to(root)) for file in sorted(out.iterdir())))
