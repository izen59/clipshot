# Icons

Source logo supplied by the owner: `clipshot.png` (3042×3600) and `clipshot.svg`
(white line art).

The installed app icon is a square variant derived from those files:

- `org.clipshot.App.svg` — scalable 512×512, white line art on a dark rounded square
- `org.clipshot.App.png` — 256×256 raster fallback with the same composition

GNOME looks both up under the icon name `org.clipshot.App`; the SVG is used at scalable
sizes and the PNG at fixed sizes. `scripts/install.sh` installs them into the user's
`hicolor` icon theme and writes `org.clipshot.App.desktop`, which uses `clipshot --show`
so clicking the app icon opens the history window. The source files are kept here rather
than installed directly.
