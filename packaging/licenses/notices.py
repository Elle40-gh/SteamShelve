"""Writes the notices for the crates and fonts in a cargo-about report."""

import json
import re
import sys
from pathlib import Path


PLACEHOLDER = re.compile(r"<year>|<copyright holders?>|<owner>", re.I)

# These crates omit the MIT notice from their published packages.
MIT_NOTICES = {
    # rust-bakery/cookie-factory at d36b805, LICENSES/MIT.txt
    ("cookie-factory", "0.3.3"): "Copyright (c) 2017-2023 Geoffroy Couprie",
    # CasualX/pelite at 432e769, license.txt
    ("pelite-macros", "0.1.1"): "Copyright (c) 2016-2018 Casper <CasualX@users.noreply.github.com>",
}

FILES = {
    ("curve25519-dalek", "BSD-3-Clause"): "LICENSE",
    ("dpi", "MIT"): "LICENSE-LIBM-MIT",
    ("libm", "MIT"): "LICENSE.txt",
    ("wayland-protocols-plasma", "MIT"): "LICENSE.txt",
}


def notice(crate, license_id, text):
    name, version = crate["name"], crate["version"]
    path = Path(crate["manifest_path"]).parent
    if file := FILES.get((name, license_id)):
        text = (path / file).read_text(encoding="utf-8")
    elif license_id == "MIT" and (name, version) in MIT_NOTICES:
        text = text.replace("Copyright (c) <year> <copyright holders>", MIT_NOTICES[name, version])

    if name == "granit-parser":
        for file in ("LICENSE", ".licenses/ChenYuheng-Apache", ".licenses/Ethiraric-Apache"):
            text += "\n\n" + (path / file).read_text(encoding="utf-8")
    if name == "uds_windows":
        text += "\n\n" + (path / "THIRDPARTYNOTICES").read_text(encoding="utf-8")
    if not text.strip() or PLACEHOLDER.search(text):
        sys.exit(f"Check the {license_id} notice for {name} {version}.")
    return "\n".join(line.rstrip() for line in text.splitlines()).strip()


def render(report):
    groups = {}
    fonts = []
    for item in report["licenses"]:
        for user in item["used_by"]:
            crate = user["crate"]
            name, version = crate["name"], crate["version"]
            url = crate["repository"] or f"https://crates.io/crates/{name}"
            text = notice(crate, item["id"], item["text"])
            groups.setdefault((item["name"], text), []).append(f"{name} {version} - {url}")
            if name == "epaint_default_fonts":
                fonts = sorted((Path(crate["manifest_path"]).parent / "fonts").glob("*.txt"))

    if not fonts:
        sys.exit("Missing bundled font licenses. Check epaint_default_fonts.")
    print("Third-party licenses")
    for (title, text), crates in sorted(groups.items()):
        print("\n" + "=" * 80, title, "", *sorted(crates), "", text, sep="\n")
    for file in fonts:
        print("\n" + "=" * 80, f"Bundled font license: {file.name}", "", sep="\n")
        print(file.read_text(encoding="utf-8").rstrip())


if __name__ == "__main__":
    render(json.loads(Path(sys.argv[1]).read_text(encoding="utf-8")))
