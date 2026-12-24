"""Describes the plugin zip for KiCad's Plugin and Content Manager.

    python packaging/build_release.py <plugin zip> <output file>

The Worker in packaging/downloads makes the files KiCad reads from it and adds
the download address, which is secret. Only the newest version is listed: KiCad
keeps the entry of the installed one itself.
"""

import hashlib
import json
import sys
import time
import zipfile
from pathlib import Path


def describe(archive: Path) -> dict:
    with zipfile.ZipFile(archive) as z:
        package = json.loads(z.read("metadata.json"))
        install_size = sum(file.file_size for file in z.infolist())
    del package["$schema"]  # the schema of a single package's file
    data = archive.read_bytes()
    package["versions"][0] |= {
        "download_sha256": hashlib.sha256(data).hexdigest(),
        "download_size": len(data),
        "install_size": install_size,
    }
    return {"timestamp": int(time.time()), "package": package}


if __name__ == "__main__":
    Path(sys.argv[2]).write_text(json.dumps(describe(Path(sys.argv[1]))), encoding="utf-8")
