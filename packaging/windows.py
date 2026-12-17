"""Package a built Windows x64 executable from the repository root."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import tomllib
import zipfile

version = tomllib.loads(Path('native/Cargo.toml').read_text('utf-8'))['package']['version']
archive = Path(sys.argv[2])
if hashlib.sha256(archive.read_bytes()).hexdigest() != '6141e736ba7fa718917b411893209d9266f11b26d0fb6560d3720d25264b48d4':
    sys.exit('Unexpected NTgCalls archive')
out = Path('target/pitergram').resolve()
out.mkdir(parents=True, exist_ok=True)
setup = out / f'pitergram-windows-x64-{version}-setup.exe'
portable = out / 'pitergram-windows-x64-portable.zip'
with tempfile.TemporaryDirectory() as temp:
    stage = Path(temp).resolve()
    shutil.copyfile(sys.argv[1], stage / 'Pitergram.exe')
    for file in ['LICENSE', 'native/GPL-3.txt', 'packaging/opus-pure-LICENSE', 'native/fonts/OFL.txt', 'native/fonts/Reactions-OFL.txt', 'native/fonts/OxigramFlags-LICENSE.md', 'packaging/Calls.txt']:
        shutil.copy(file, stage)
    with zipfile.ZipFile(archive) as z:
        for src, dest in [('lib/ntgcalls.dll', 'ntgcalls.dll'), ('LICENSE', 'NTgCalls-LICENSE'), ('THIRD_PARTY_NOTICES.md', 'THIRD_PARTY_NOTICES.md')]:
            (stage / dest).write_bytes(z.read(src))
    flag = '/D' if os.name == 'nt' else '-D'
    subprocess.run(['makensis', f'{flag}OUTPUT={setup}', f'{flag}PAYLOAD={stage}', 'packaging/pitergram.nsi'], check=True)
    with zipfile.ZipFile(portable, 'w', zipfile.ZIP_DEFLATED) as z:
        for file in sorted(stage.iterdir()):
            z.write(file, file.name)
        z.writestr('portable', '')
with (out / 'SHA256SUMS.txt').open('w', encoding='ascii', newline='\n') as sums:
    for file in [setup, portable]:
        print(hashlib.sha256(file.read_bytes()).hexdigest(), file.name, sep='  ', file=sums)
