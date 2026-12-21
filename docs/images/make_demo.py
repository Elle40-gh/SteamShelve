"""Builds the README images from made-up games. Needs Pillow.

Screenshots: write a Steam folder, game folders and config to <out dir>, then render:

    python3 -I docs/images/make_demo.py <out dir>
    XDG_CONFIG_HOME=<out dir>/config XDG_DATA_HOME=<out dir>/data \
    STEAMSHELVE_LAYOUT_OUT="$PWD/docs/images" cargo test -p steamshelve-gui -- --ignored layout_readme

Banner:

    python3 -I docs/images/make_demo.py header . docs/images/header.png
"""
import os
import struct
import sys
import zlib
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont, ImageFilter

USER = "12345678"
FONT = "/usr/share/fonts/TTF/DejaVuSans-Bold.ttf"
if not os.path.exists(FONT):
    FONT = "/usr/share/fonts/liberation/LiberationSans-Bold.ttf"

# name, folder, exe, colors, art slots, already a shortcut
GAMES = [
    ("Ember Hollow", "Ember Hollow", "EmberHollow.exe", ("#ff7a18", "#3a0d2e"), 5, True),
    ("Starlight Drift", "Starlight Drift", "StarlightDrift.x86_64", ("#4facfe", "#1b1464"), 5, True),
    ("Moss & Iron", "Moss and Iron", "MossIron.exe", ("#56ab2f", "#1e3c1a"), 5, True),
    ("Tidebreaker", "Tidebreaker", "Tidebreaker.exe", ("#00c6ff", "#003b5c"), 5, True),
    ("Neon Courier", "Neon Courier", "NeonCourier.exe", ("#f953c6", "#2b0a3d"), 5, True),
    ("Paper Lanterns", "Paper Lanterns", "PaperLanterns.exe", ("#f7c873", "#7a2e1d"), 4, True),
    ("Glacier Run", "GlacierRun", "GlacierRun.x86_64", ("#e0f7ff", "#3a6186"), 5, True),
    ("Hollow Crown", "Hollow Crown", "HollowCrown.exe", ("#c9a227", "#1a1a1a"), 5, True),
    ("Rust Garden", "Rust Garden", "RustGarden.exe", ("#d1913c", "#4b2c20"), 3, True),
    ("Lumen Deep", "Lumen Deep", "LumenDeep.exe", ("#43e97b", "#0b3d3a"), 5, True),
    ("Cinder Pact", "Cinder Pact", "CinderPact.exe", ("#ff512f", "#2b0f0f"), 5, True),
    ("Velvet Static", "Velvet Static", "VelvetStatic.exe", ("#b24592", "#1f1c2c"), 5, True),
    ("Harbor Lights", "Harbor Lights", "HarborLights.x86_64", ("#f6d365", "#16222a"), 5, True),
    ("Pebble Pilots", "Pebble Pilots", "PebblePilots.exe", ("#96e6a1", "#2f4858"), 5, True),
    ("Signal Lost", "Signal Lost", "SignalLost.exe", ("#8e9eab", "#0f2027"), 5, True),
    ("Bramble Keep", "Bramble Keep", "BrambleKeep.exe", ("#a8e063", "#33261d"), 5, True),
    ("Old Radio", "Old Radio", "OldRadio.exe", ("#e6dada", "#274046"), 5, True),
    ("Saltwind", "Saltwind", "Saltwind.exe", ("#2193b0", "#6dd5ed"), 5, True),
    ("Skyward Kites", "Skyward Kites", "SkywardKites.exe", ("#a1c4fd", "#6a4c93"), 0, False),
    ("Quiet Orbit", "Quiet Orbit", "QuietOrbit.x86_64", ("#cfd9df", "#2c3e50"), 0, False),
    ("Copper Fox", "CopperFox", "CopperFox.exe", ("#ff9a44", "#5c2a12"), 0, False),
    ("Ashen Choir", "AshenChoir", "AshenChoir.exe", ("#636363", "#a2ab58"), 0, False),
    ("Tiny Tunnels", "Tiny_Tunnels", "TinyTunnels.x86_64", ("#ffafbd", "#ffc3a0"), 0, False),
    ("Night Market", "Night Market", "NightMarket.exe", ("#fc466b", "#3f5efb"), 0, False),
]

OPTIONS = ["gamemoderun %command%", "", "mangohud %command% -skipintro", "", ""]


def hex_rgb(h):
    h = h.lstrip("#")
    return tuple(int(h[i : i + 2], 16) for i in (0, 2, 4))


def gradient(w, h, top, bottom):
    a, b = hex_rgb(top), hex_rgb(bottom)
    img = Image.new("RGB", (w, h))
    px = img.load()
    for y in range(h):
        t = y / max(h - 1, 1)
        c = tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))
        for x in range(w):
            px[x, y] = c
    return img


def decorate(img, seed):
    w, h = img.size
    layer = Image.new("RGBA", img.size, (0, 0, 0, 0))
    d = ImageDraw.Draw(layer)
    for i in range(6):
        r = int(min(w, h) * (0.15 + 0.1 * ((seed + i) % 4)))
        cx = int(w * (((seed * 37 + i * 53) % 100) / 100))
        cy = int(h * (((seed * 17 + i * 71) % 100) / 100))
        d.ellipse((cx - r, cy - r, cx + r, cy + r), fill=(255, 255, 255, 28 + 10 * (i % 3)))
    layer = layer.filter(ImageFilter.GaussianBlur(min(w, h) // 30))
    return Image.alpha_composite(img.convert("RGBA"), layer)


def title(img, text, size, pos="center"):
    d = ImageDraw.Draw(img)
    font = ImageFont.truetype(FONT, size)
    words = text.upper().split()
    lines, line = [], ""
    for word in words:
        trial = (line + " " + word).strip()
        if d.textlength(trial, font=font) > img.width * 0.85 and line:
            lines.append(line)
            line = word
        else:
            line = trial
    lines.append(line)
    lh = int(size * 1.15)
    y = (img.height - lh * len(lines)) // 2 if pos == "center" else int(img.height * 0.68)
    for ln in lines:
        x = (img.width - d.textlength(ln, font=font)) // 2
        d.text((x + 3, y + 3), ln, font=font, fill=(0, 0, 0, 140))
        d.text((x, y), ln, font=font, fill=(255, 255, 255, 255))
        y += lh
    return img


def art(name, colors, seed, grid, appid, slots):
    stems = [("p", (600, 900), 64, "low"), ("", (920, 430), 60, "center"),
             ("_hero", (1920, 620), 0, None), ("_logo", None, 0, None), ("_icon", (256, 256), 0, None)]
    for stem, size, fsize, pos in stems[:slots] if slots < 5 else stems:
        path = grid / f"{appid}{stem}.png"
        if stem == "_logo":
            img = Image.new("RGBA", (800, 300), (0, 0, 0, 0))
            title(img, name, 90)
        elif stem == "_icon":
            img = decorate(gradient(256, 256, *colors), seed)
            d = ImageDraw.Draw(img)
            font = ImageFont.truetype(FONT, 150)
            ch = name[0]
            d.text(((256 - d.textlength(ch, font=font)) // 2, 40), ch, font=font, fill="white")
        else:
            img = decorate(gradient(*size, *colors), seed)
            if fsize:
                title(img, name, fsize, pos)
        img.save(path)
    return grid / f"{appid}_icon.png" if slots >= 5 else None


def app_id(exe_quoted, name):
    return zlib.crc32((exe_quoted + name).encode()) | 0x80000000


def vdf_string(key, value):
    return b"\x01" + key.encode() + b"\0" + value.encode() + b"\0"


def vdf_int(key, value):
    return b"\x02" + key.encode() + b"\0" + struct.pack("<i", value)


def main():
    OUT = Path(sys.argv[1]).resolve()
    steam = OUT / "steam"
    games = OUT / "Games"
    cfg = OUT / "config" / "steamshelve"
    data = OUT / "data"
    userdir = steam / "userdata" / USER / "config"
    grid = userdir / "grid"
    for p in (grid, steam / "steamapps", steam / "config", games, cfg, data / "steamshelve"):
        p.mkdir(parents=True, exist_ok=True)

    (steam / "steamapps" / "libraryfolders.vdf").write_text(
        f'"libraryfolders"\n{{\n\t"0"\n\t{{\n\t\t"path"\t\t"{steam}"\n\t}}\n}}\n'
    )
    (steam / "config" / "loginusers.vdf").write_text(
        '"users"\n{\n\t"76561197972611406"\n\t{\n\t\t"AccountName"\t\t"player"\n'
        '\t\t"PersonaName"\t\t"Player"\n\t\t"MostRecent"\t\t"1"\n\t}\n}\n'
    )

    entries = b""
    index = 0
    for seed, (name, folder, exe, colors, slots, shortcut) in enumerate(GAMES):
        gdir = games / folder
        gdir.mkdir(exist_ok=True)
        exe_path = gdir / exe
        exe_path.write_bytes(b"\0" * (2_000_000 + seed * 1000))
        exe_path.chmod(0o755)
        if not shortcut:
            continue
        quoted = f'"{exe_path}"'
        aid = app_id(quoted, name)
        icon = art(name, colors, seed, grid, aid, slots)
        body = (
            vdf_int("appid", struct.unpack("<i", struct.pack("<I", aid))[0])
            + vdf_string("AppName", name)
            + vdf_string("Exe", quoted)
            + vdf_string("StartDir", f'"{gdir}"')
            + vdf_string("icon", str(icon) if icon else "")
            + vdf_string("LaunchOptions", OPTIONS[seed % len(OPTIONS)])
            + vdf_int("IsHidden", 0)
            + vdf_int("AllowOverlay", 1)
            + vdf_int("LastPlayTime", 1765000000 + seed * 86400 * 3 if seed % 3 else 0)
            + b"\x00tags\x00\x08"
        )
        entries += b"\x00" + str(index).encode() + b"\0" + body + b"\x08"
        index += 1
    (userdir / "shortcuts.vdf").write_bytes(b"\x00shortcuts\x00" + entries + b"\x08\x08")

    (cfg / "config.toml").write_text(
        f'steam_dir = "{steam}"\nscan_folders = ["{games}"]\nsgdb_api_key = "demo"\nappimage_install_dismissed = true\n'
    )
    print(OUT)



def header(repo, out):
    """Writes the README banner from the bundled hero and logo art."""
    hero = Image.open(repo / "assets/steamshelve-hero.png").convert("RGBA")
    logo = Image.open(repo / "assets/steamshelve-logo.png").convert("RGBA")
    banner = hero.crop((0, 70, 1920, 550))
    logo = logo.resize((int(logo.width * 1.35), int(logo.height * 1.35)), Image.LANCZOS)
    banner.alpha_composite(logo, (100, 85))
    d = ImageDraw.Draw(banner)
    font = ImageFont.truetype(FONT.replace("-Bold", ""), 44)
    for i, line in enumerate(["Your own games in Steam, with art", "and save sync between devices."]):
        d.text((150, 265 + i * 60), line, font=font, fill=(200, 208, 222, 255))
    banner.resize((1280, 320), Image.LANCZOS).save(out)


if len(sys.argv) > 2 and sys.argv[1] == "header":
    header(Path(sys.argv[2]), Path(sys.argv[3]))
else:
    main()
