# Icons

Source assets supplied by the owner:

- `clipshot.png` — black clipboard silhouette with white details, transparent background
- `clipshot.svg` — white line-art clipboard on a dark rounded square

The installed icon set deliberately uses different files for different surfaces:

- `org.clipshot.App.png` (256×256) and `org.clipshot.App-512.png` (512×512) — the black
  app icon for the app grid and large surfaces, derived from `clipshot.png`
- `org.clipshot.App.svg` — the scalable taskbar/dock icon, derived from `clipshot.svg`
- `org.clipshot.App-symbolic.svg` — the symbolic 16×16 clipboard outline used by the GNOME
  Shell panel button; it inherits the panel foreground color

GNOME looks all of them up under `org.clipshot.App`; on this machine the icon theme picks the
SVG for small sizes (16–128 px) and the PNG for 256/512. `scripts/install.sh` installs them
into the user's `hicolor` theme and writes `org.clipshot.App.desktop`, which uses
`clipshot --show` so clicking the app icon opens the history window. The panel button uses
`org.clipshot.App-symbolic`; the dock/app-grid use the full-color icons.

The PNGs are square transparent canvases with the source content centred; the source files
are kept here rather than installed directly.
