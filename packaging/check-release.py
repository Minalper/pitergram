"""Check the exact requested payloads and their detached Ed25519 signature."""
import argparse
import hashlib
from pathlib import Path
import re
import subprocess
import tempfile

parser = argparse.ArgumentParser()
parser.add_argument("version")
parser.add_argument("--windows-only", action="store_true")
parser.add_argument("--sign", type=Path, help="Local private key; never pass this in CI")
args = parser.parse_args()
v = args.version
if not re.fullmatch(r"[0-9]+[.][0-9]+[.][0-9]+", v):
    parser.error("expected X.Y.Z")
manifest = Path("SHA256SUMS.txt")
sig = Path("SHA256SUMS.txt.sig")
names = [f"pitergram-windows-x64-{v}-setup.exe", "pitergram-windows-x64-portable.zip"]
if not args.windows_only:
    names.append(f"pitergram-macos-universal-{v}.dmg")
allowed = set(names) | {manifest.name, sig.name}
if any(p.name not in allowed or not p.is_file() or p.is_symlink() for p in Path.cwd().iterdir()):
    parser.error("unexpected file in release directory")
lines = []
for name in names:
    with open(name, "rb") as src:
        digest = hashlib.file_digest(src, "sha256").hexdigest()
    lines.append(f"{digest}  {name}\n")
if manifest.read_bytes() != "".join(lines).encode():
    parser.error("mismatched checksums, filenames or version")
key = bytes.fromhex((Path(__file__).resolve().parents[1] / "core/src/updates.pub").read_text().strip())
with tempfile.TemporaryDirectory() as tmp:
    pub = Path(tmp) / "key.der"
    pub.write_bytes(bytes.fromhex("302a300506032b6570032100") + key)
    cmd = ["openssl", "pkeyutl", "-rawin", "-in", str(manifest)]
    if args.sign:
        if sig.exists():
            parser.error("signature already exists")
        proof = subprocess.check_output(cmd + ["-sign", "-inkey", str(args.sign)])
        with sig.open("xb") as out:
            out.write(proof)
    subprocess.run(cmd + ["-verify", "-pubin", "-keyform", "DER", "-inkey", str(pub),
                          "-sigfile", str(sig)], check=True)
