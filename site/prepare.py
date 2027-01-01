"""Verify tracked artwork and stage licensed webfonts from CI or local sources."""
import base64
import hashlib
import os
from pathlib import Path
from zipfile import ZipFile

root = Path(__file__).resolve().parent
gpd = Path(os.getenv("GPD_STATIC", root.parent.parent / "generalpurpose.design/static"))
kit = Path(os.getenv("CLAUX_KIT", Path.home() / "Downloads/Claux-Homepage-Assets.zip"))

for line in (root / "assets.sha256").read_text().splitlines():
    digest, source, destination = line.split()
    path = root / "static" / destination
    if destination.startswith("art/"):
        data = path.read_bytes()
    elif os.getenv("CLAUX_PAGES"):
        key = path.name.upper().replace("-", "_").replace(".", "_")
        data = base64.b64decode(os.environ[key], validate=True)
    elif source.startswith("Claux/"):
        with ZipFile(kit) as archive:
            data = archive.read(source)
    else:
        data = (gpd / source).read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise SystemExit(f"Unexpected asset version: {source}")
    if destination.startswith("fonts/"):
        path.parent.mkdir(exist_ok=True)
        path.write_bytes(data)
