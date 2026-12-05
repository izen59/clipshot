# Icons

The runtime icon set is checked in here. These are the files `scripts/install.sh` installs:

- `org.clipshot.App.png` (256×256) and `org.clipshot.App-512.png` (512×512) — the full-color
  app/dock icon. The clipboard fills the icon height and the outside stays transparent, with no
  tile or extra border.
- `org.clipshot.App-symbolic.svg` — the symbolic 16×16 clipboard outline used by the GNOME
  Shell panel button; it inherits the panel foreground color.

A full-color scalable `org.clipshot.App.svg` is deliberately **not** installed: GNOME prefers
it at app-grid sizes, and the previous version produced the small clipboard inside a dark
tile. The full-color icon is raster-only so the app grid uses the big transparent composition.
`scripts/install.sh` removes any old full-color SVG and installs the PNGs plus the symbolic
panel glyph into the user's `hicolor` theme. It also writes `org.clipshot.App.desktop`, which
uses `clipshot --show` so clicking the app icon opens the history window.

The source art used to derive these files is not required at runtime and is not kept in this
directory.
