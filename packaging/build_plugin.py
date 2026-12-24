"""Packs the wheels into the zip that KiCad's Plugin and Content Manager installs.

    python packaging/build_plugin.py <folder with wheels> <output folder>

KiCad makes a Python environment for the plugin and runs pip on the zip's
requirements.txt, which picks the wheel for the user's system from the zip and
the other dependencies from PyPI.
"""

import json
import sys
import zipfile
from pathlib import Path

TEMPLATE = Path(__file__).parent / "kicad"


def build(wheel_dir: Path, out_dir: Path) -> Path:
    wheels = sorted(wheel_dir.glob("kicad_mcp-*.whl"))
    versions = {w.name.split("-")[1] for w in wheels}
    if len(versions) != 1:
        raise SystemExit(f"Expected wheels of one version in {wheel_dir}, found {versions or 'none'}.")
    full = versions.pop()
    version, _, build_id = full.partition("+")
    if not build_id:
        # An unrelated project owns the name kicad-mcp on PyPI. PyPI refuses
        # versions with a "+" part, so pinning one means pip can only take ours.
        # It also makes pip replace an older build of the same version.
        raise SystemExit(f"The wheel version {full} needs a build id, such as {full}+g1234567.")

    metadata = json.loads((TEMPLATE / "metadata.json").read_text(encoding="utf-8"))
    # version_epoch in the template is 1 because the numbering started again at
    # 0.1.0 after 0.1.53: KiCad compares the epoch first, so it still updates.
    metadata["versions"][0]["version"] = version

    out_dir.mkdir(parents=True, exist_ok=True)
    out = out_dir / f"kicad-mcp-plugin-{version}.zip"
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr("metadata.json", json.dumps(metadata, indent=2))
        z.writestr("plugins/requirements.txt", f"--find-links wheels\nkicad-mcp=={full}\n")
        for folder in ("plugins", "resources"):
            for file in sorted((TEMPLATE / folder).iterdir()):
                if file.is_file():
                    z.write(file, f"{folder}/{file.name}")
        for wheel in wheels:
            z.write(wheel, f"plugins/wheels/{wheel.name}")
    return out


if __name__ == "__main__":
    print(build(Path(sys.argv[1]), Path(sys.argv[2])))
